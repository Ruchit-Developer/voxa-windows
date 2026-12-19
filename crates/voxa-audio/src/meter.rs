//! Bounded-rate live input metering and waveform publication.
//!
//! [`InputMeter`] analyzes canonical PCM on the capture side and emits one
//! [`MeterReading`] per configured audio interval (never per UI frame or
//! transcription request). Readings contain a normalized peak, RMS, clipping
//! state and a fixed-width waveform summary. [`MeterPublisher`] keeps only the
//! latest reading for each [`MeterSource`] subscriber, so a slow UI consumer
//! skips intermediate updates instead of building a backlog or delaying the
//! audio callback.

use crate::{
    CANONICAL_SAMPLE_RATE_HZ, CaptureError, CaptureFrame, MAX_INPUT_SAMPLE_RATE_HZ,
    MIN_INPUT_SAMPLE_RATE_HZ,
};
use std::{
    future::poll_fn,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
    time::Duration,
};

/// Default metering publication interval (20 readings per second).
pub const DEFAULT_METER_INTERVAL: Duration = Duration::from_millis(50);
/// Fastest allowed publication interval.
pub const MIN_METER_INTERVAL: Duration = Duration::from_millis(10);
/// Slowest allowed publication interval.
pub const MAX_METER_INTERVAL: Duration = Duration::from_millis(1000);
/// Default number of waveform bins in one reading.
pub const DEFAULT_WAVEFORM_BINS: usize = 32;
/// Upper bound for waveform summary width.
pub const MAX_WAVEFORM_BINS: usize = 256;
/// Absolute sample magnitude counted as clipping (`i16::MIN` is 32768).
pub const CLIPPING_SAMPLE_THRESHOLD: u16 = 32760;

/// Input metering configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MeterConfig {
    pub sample_rate_hz: u32,
    pub update_interval: Duration,
    pub waveform_bins: usize,
}

impl Default for MeterConfig {
    fn default() -> Self {
        Self {
            sample_rate_hz: CANONICAL_SAMPLE_RATE_HZ,
            update_interval: DEFAULT_METER_INTERVAL,
            waveform_bins: DEFAULT_WAVEFORM_BINS,
        }
    }
}

impl MeterConfig {
    pub const fn canonical() -> Self {
        Self {
            sample_rate_hz: CANONICAL_SAMPLE_RATE_HZ,
            update_interval: DEFAULT_METER_INTERVAL,
            waveform_bins: DEFAULT_WAVEFORM_BINS,
        }
    }

    pub fn validate(&self) -> Result<(), CaptureError> {
        if !(MIN_INPUT_SAMPLE_RATE_HZ..=MAX_INPUT_SAMPLE_RATE_HZ).contains(&self.sample_rate_hz) {
            return Err(CaptureError::InvalidConfiguration);
        }
        if self.update_interval < MIN_METER_INTERVAL || self.update_interval > MAX_METER_INTERVAL {
            return Err(CaptureError::InvalidConfiguration);
        }
        if !(1..=MAX_WAVEFORM_BINS).contains(&self.waveform_bins) {
            return Err(CaptureError::InvalidConfiguration);
        }
        Ok(())
    }

    /// Number of samples in one publication interval, rounded up.
    pub fn window_samples(&self) -> u64 {
        let scaled = self
            .update_interval
            .as_nanos()
            .saturating_mul(u128::from(self.sample_rate_hz));
        let rounded = scaled.saturating_add(999_999_999) / 1_000_000_000;
        rounded.clamp(1, u128::from(u64::MAX)) as u64
    }
}

/// One bounded-rate input metering reading.
///
/// `peak`, `rms` and each `waveform` bin are normalized to `0.0..=1.0`.
/// `timestamp` is the sample-clock time at the end of the metering window.
#[derive(Clone, Debug, PartialEq)]
pub struct MeterReading {
    /// Strictly increasing publication sequence starting at one.
    pub sequence: u64,
    pub timestamp: Duration,
    pub peak: f32,
    pub rms: f32,
    pub clipping: bool,
    pub clipped_samples: u32,
    pub sample_count: usize,
    pub waveform: Vec<f32>,
}

impl MeterReading {
    pub fn is_silent(&self) -> bool {
        self.peak == 0.0
    }
}

/// Streaming PCM analyzer that produces readings at a bounded audio-time rate.
pub struct InputMeter {
    config: MeterConfig,
    window_samples: u64,
    position: u64,
    peak_abs: u32,
    sum_squares: u64,
    clipped_samples: u32,
    waveform: Vec<u32>,
    next_sequence: u64,
}

impl InputMeter {
    pub fn new(config: MeterConfig) -> Result<Self, CaptureError> {
        config.validate()?;
        Ok(Self {
            config,
            window_samples: config.window_samples(),
            position: 0,
            peak_abs: 0,
            sum_squares: 0,
            clipped_samples: 0,
            waveform: vec![0; config.waveform_bins],
            next_sequence: 0,
        })
    }

    pub const fn config(&self) -> MeterConfig {
        self.config
    }

    /// Analyze one captured frame. Returns a reading for each metering window
    /// completed by the frame. Callers must not call this more often than
    /// audio arrives; publication is bounded by audio-sample time.
    pub fn push_frame(&mut self, frame: &CaptureFrame) -> Vec<MeterReading> {
        self.push_samples(frame.samples(), frame.timestamp)
    }

    /// Analyze a PCM slice whose first sample is at `timestamp`.
    pub fn push_samples(&mut self, samples: &[i16], timestamp: Duration) -> Vec<MeterReading> {
        let mut readings = Vec::new();
        if samples.is_empty() {
            return readings;
        }
        let bins = self.config.waveform_bins as u64;
        for (index, &sample) in samples.iter().enumerate() {
            let abs = u32::from(sample.unsigned_abs());
            self.peak_abs = self.peak_abs.max(abs);
            let value = i64::from(sample);
            self.sum_squares = self.sum_squares.saturating_add((value * value) as u64);
            if abs >= u32::from(CLIPPING_SAMPLE_THRESHOLD) {
                self.clipped_samples = self.clipped_samples.saturating_add(1);
            }
            let bin = ((self.position * bins) / self.window_samples).min(bins - 1) as usize;
            if abs > self.waveform[bin] {
                self.waveform[bin] = abs;
            }
            self.position += 1;
            if self.position >= self.window_samples {
                let window_end = timestamp.saturating_add(samples_duration(
                    index as u64 + 1,
                    self.config.sample_rate_hz,
                ));
                readings.push(self.finish(window_end));
            }
        }
        readings
    }

    /// Finalize a partially filled window, for example when capture stops.
    /// Returns `None` when no samples are pending.
    pub fn flush(&mut self, timestamp: Duration) -> Option<MeterReading> {
        if self.position == 0 {
            None
        } else {
            Some(self.finish(timestamp))
        }
    }

    fn finish(&mut self, timestamp: Duration) -> MeterReading {
        self.next_sequence += 1;
        let count = self.position;
        let peak = self.peak_abs as f32 / 32768.0;
        let rms = if count == 0 {
            0.0
        } else {
            ((self.sum_squares as f64 / count as f64).sqrt() / 32768.0) as f32
        };
        let waveform = self
            .waveform
            .iter()
            .map(|&value| value as f32 / 32768.0)
            .collect();
        let reading = MeterReading {
            sequence: self.next_sequence,
            timestamp,
            peak,
            rms,
            clipping: self.clipped_samples > 0,
            clipped_samples: self.clipped_samples,
            sample_count: count as usize,
            waveform,
        };
        self.position = 0;
        self.peak_abs = 0;
        self.sum_squares = 0;
        self.clipped_samples = 0;
        self.waveform.fill(0);
        reading
    }
}

fn samples_duration(samples: u64, sample_rate_hz: u32) -> Duration {
    let nanos =
        u128::from(samples).saturating_mul(1_000_000_000) / u128::from(sample_rate_hz.max(1));
    Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)
}

struct MeterShared {
    latest: Option<MeterReading>,
    closed: bool,
    waiters: Vec<(Arc<()>, Waker)>,
}

/// Latest-value publisher for metering readings.
///
/// `publish` replaces the latest reading and wakes waiting subscribers without
/// waiting for them. Slow consumers only observe the newest reading; they
/// never build a queue or block the audio callback.
pub struct MeterPublisher {
    shared: Arc<Mutex<MeterShared>>,
}

impl Default for MeterPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl MeterPublisher {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(MeterShared {
                latest: None,
                closed: false,
                waiters: Vec::new(),
            })),
        }
    }

    /// Replace the latest reading and wake subscribers outside the lock.
    pub fn publish(&self, reading: MeterReading) {
        let waiters = {
            let mut shared = self.shared.lock().unwrap();
            shared.latest = Some(reading);
            std::mem::take(&mut shared.waiters)
        };
        for (_, waker) in waiters {
            waker.wake();
        }
    }

    /// Clone a subscriber handle. It remains readable after capture stops and
    /// reports `None` from [`MeterSubscription::changed`] after the last reading.
    pub fn source(&self) -> MeterSource {
        MeterSource {
            shared: self.shared.clone(),
        }
    }

    pub fn latest(&self) -> Option<MeterReading> {
        self.shared.lock().unwrap().latest.clone()
    }
}

impl Drop for MeterPublisher {
    fn drop(&mut self) {
        let waiters = {
            let mut shared = self.shared.lock().unwrap();
            shared.closed = true;
            std::mem::take(&mut shared.waiters)
        };
        for (_, waker) in waiters {
            waker.wake();
        }
    }
}

/// Cloneable handle for reading live metering values from any thread.
#[derive(Clone)]
pub struct MeterSource {
    shared: Arc<Mutex<MeterShared>>,
}

impl MeterSource {
    pub fn latest(&self) -> Option<MeterReading> {
        self.shared.lock().unwrap().latest.clone()
    }

    pub fn subscribe(&self) -> MeterSubscription {
        MeterSubscription {
            shared: self.shared.clone(),
            seen: None,
            key: Arc::new(()),
        }
    }
}

/// Coalescing subscription to metering readings. Awaiting `changed` returns
/// the latest unread reading; intermediate readings are skipped.
pub struct MeterSubscription {
    shared: Arc<Mutex<MeterShared>>,
    seen: Option<MeterReading>,
    key: Arc<()>,
}

impl MeterSubscription {
    /// Wait for a reading different from the last observed one, or `None` when
    /// the publisher has closed and the final reading was already observed.
    pub async fn changed(&mut self) -> Option<MeterReading> {
        let wait = MeterWait {
            shared: &self.shared,
            key: &self.key,
        };
        poll_fn(|cx| {
            let mut shared = wait.shared.lock().unwrap();
            if let Some(latest) = &shared.latest
                && self.seen.as_ref() != Some(latest)
            {
                let next = latest.clone();
                self.seen = Some(next.clone());
                return Poll::Ready(Some(next));
            }
            if shared.closed {
                return Poll::Ready(None);
            }
            let waker = cx.waker().clone();
            let old = wait.remove(&mut shared);
            shared.waiters.push((wait.key.clone(), waker));
            drop(shared);
            drop(old);
            Poll::Pending
        })
        .await
    }
}

struct MeterWait<'a> {
    shared: &'a Mutex<MeterShared>,
    key: &'a Arc<()>,
}

impl MeterWait<'_> {
    fn remove(&self, shared: &mut MeterShared) -> Option<Waker> {
        let index = shared
            .waiters
            .iter()
            .position(|(key, _)| Arc::ptr_eq(key, self.key))?;
        Some(shared.waiters.swap_remove(index).1)
    }
}

impl Drop for MeterWait<'_> {
    fn drop(&mut self) {
        let removed = self.remove(&mut self.shared.lock().unwrap());
        drop(removed);
    }
}
