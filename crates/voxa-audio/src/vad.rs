//! Voice activity detection and silence boundary handling.
//!
//! [`VoiceActivityDetector`] consumes canonical timestamped [`CaptureFrame`]s
//! and emits speech boundaries without waiting for a speech worker. A
//! configurable pre-roll ring is returned with [`SpeechStart`] so the onset of
//! a word is not clipped when speech is detected. Once speech is active, short
//! pauses do not end the utterance; [`SpeechEnd`] is emitted only after the
//! configured end-of-speech silence has elapsed (or when the caller flushes an
//! active stream at stop). Boundaries are driven by the sample clock and frame
//! duration, not wall-clock time or transcription progress.

use crate::{
    CANONICAL_SAMPLE_RATE_HZ, CaptureFrame, MAX_INPUT_SAMPLE_RATE_HZ, MIN_INPUT_SAMPLE_RATE_HZ,
};
use std::{fmt, time::Duration};

/// Default normalized RMS threshold (about -38 dBFS) for speech onset.
pub const DEFAULT_VAD_THRESHOLD: f32 = 0.012;
/// Default audio retained before the detected onset so word starts are intact.
pub const DEFAULT_VAD_PRE_ROLL: Duration = Duration::from_millis(200);
/// Default trailing silence required before ending an utterance.
pub const DEFAULT_VAD_END_OF_SPEECH: Duration = Duration::from_millis(700);
/// Upper bound for configurable pre-roll retention.
pub const MAX_VAD_PRE_ROLL: Duration = Duration::from_secs(5);
/// Upper bound for configurable end-of-speech silence.
pub const MAX_VAD_END_OF_SPEECH: Duration = Duration::from_secs(30);

/// Voice activity detection configuration.
///
/// `speech_threshold` is a normalized linear RMS level in `(0, 1]`, where a
/// full-scale sine wave is about `0.707`. `pre_roll` is the amount of audio
/// retained immediately before an onset frame, rounded up to whole captured
/// frames. `end_of_speech` is the trailing silence required before an active
/// utterance ends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadConfig {
    pub sample_rate_hz: u32,
    pub speech_threshold: f32,
    pub pre_roll: Duration,
    pub end_of_speech: Duration,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sample_rate_hz: CANONICAL_SAMPLE_RATE_HZ,
            speech_threshold: DEFAULT_VAD_THRESHOLD,
            pre_roll: DEFAULT_VAD_PRE_ROLL,
            end_of_speech: DEFAULT_VAD_END_OF_SPEECH,
        }
    }
}

impl VadConfig {
    pub const fn canonical() -> Self {
        Self {
            sample_rate_hz: CANONICAL_SAMPLE_RATE_HZ,
            speech_threshold: DEFAULT_VAD_THRESHOLD,
            pre_roll: DEFAULT_VAD_PRE_ROLL,
            end_of_speech: DEFAULT_VAD_END_OF_SPEECH,
        }
    }

    /// Reject rates, thresholds and durations that cannot be analyzed safely.
    pub fn validate(&self) -> Result<(), VadError> {
        if !(MIN_INPUT_SAMPLE_RATE_HZ..=MAX_INPUT_SAMPLE_RATE_HZ).contains(&self.sample_rate_hz) {
            return Err(VadError::InvalidConfiguration);
        }
        if !self.speech_threshold.is_finite()
            || self.speech_threshold <= 0.0
            || self.speech_threshold > 1.0
        {
            return Err(VadError::InvalidConfiguration);
        }
        if self.pre_roll > MAX_VAD_PRE_ROLL {
            return Err(VadError::InvalidConfiguration);
        }
        if self.end_of_speech.is_zero() || self.end_of_speech > MAX_VAD_END_OF_SPEECH {
            return Err(VadError::InvalidConfiguration);
        }
        Ok(())
    }
}

/// Why a voice activity detector could not be created.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadError {
    InvalidConfiguration,
}

impl fmt::Display for VadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfiguration => f.write_str("invalid voice activity configuration"),
        }
    }
}

impl std::error::Error for VadError {}

/// Speech onset boundary with the retained pre-roll audio.
///
/// `pre_roll` contains frames captured immediately before the triggering
/// `onset` frame, oldest first. The triggering frame itself is supplied by the
/// caller to [`VoiceActivityDetector::push`]; concatenating `pre_roll` with
/// that frame and any continuation frames yields the complete beginning of the
/// phrase. `boundary_start` is the pre-roll's first timestamp, or `onset` when
/// no pre-roll audio is available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechStart {
    pub boundary_start: Duration,
    pub onset: Duration,
    pub pre_roll: Vec<CaptureFrame>,
}

/// Why an utterance ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechEndReason {
    /// The configured trailing silence elapsed.
    EndOfSpeech,
    /// The caller flushed an active utterance, for example when stopping.
    Flushed,
}

/// End boundary for one utterance.
///
/// `start` matches the [`SpeechStart::boundary_start`] (including pre-roll) and
/// `end` is the end of the last voiced frame, excluding the trailing silence
/// that triggered the boundary. `trailing_silence` reports how much silence
/// was observed before ending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechEnd {
    pub start: Duration,
    pub end: Duration,
    pub trailing_silence: Duration,
    pub reason: SpeechEndReason,
}

/// One boundary transition published by the detector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VadEvent {
    SpeechStarted(SpeechStart),
    SpeechEnded(SpeechEnd),
}

/// Stateful voice activity detector with bounded pre-roll retention.
pub struct VoiceActivityDetector {
    config: VadConfig,
    max_pre_roll_samples: u64,
    end_of_speech_samples: u64,
    pre_roll: std::collections::VecDeque<CaptureFrame>,
    pre_roll_samples: u64,
    speaking: bool,
    active_start: Duration,
    last_voiced_end: Duration,
    silence_samples: u64,
}

impl VoiceActivityDetector {
    /// Create a detector after validating the configuration.
    pub fn new(config: VadConfig) -> Result<Self, VadError> {
        config.validate()?;
        let max_pre_roll_samples = if config.pre_roll.is_zero() {
            0
        } else {
            duration_samples_ceil(config.pre_roll, config.sample_rate_hz)
        };
        let end_of_speech_samples =
            duration_samples_ceil(config.end_of_speech, config.sample_rate_hz);
        Ok(Self {
            config,
            max_pre_roll_samples,
            end_of_speech_samples,
            pre_roll: std::collections::VecDeque::new(),
            pre_roll_samples: 0,
            speaking: false,
            active_start: Duration::ZERO,
            last_voiced_end: Duration::ZERO,
            silence_samples: 0,
        })
    }

    pub const fn config(&self) -> VadConfig {
        self.config
    }

    /// True between an accepted onset and its end boundary or flush.
    pub const fn is_speaking(&self) -> bool {
        self.speaking
    }

    /// Process one captured frame and return any boundary transitions.
    ///
    /// Empty frames are ignored. Silence while idle produces no events. A
    /// voiced frame starts an utterance once with its bounded pre-roll. While
    /// speaking, voiced frames refresh the end position and reset the trailing
    /// silence counter, so pauses shorter than `end_of_speech` never emit a
    /// false stop.
    pub fn push(&mut self, frame: CaptureFrame) -> Vec<VadEvent> {
        if frame.is_empty() {
            return Vec::new();
        }
        let frame_duration = samples_duration(frame.len() as u64, self.config.sample_rate_hz);
        let frame_end = frame.timestamp.saturating_add(frame_duration);
        let voiced = normalized_rms(frame.samples()) >= self.config.speech_threshold;
        let mut events = Vec::new();

        if !self.speaking {
            if voiced {
                let pre_roll: Vec<CaptureFrame> = self.pre_roll.iter().copied().collect();
                let boundary_start = pre_roll
                    .first()
                    .map_or(frame.timestamp, |first| first.timestamp);
                self.speaking = true;
                self.active_start = boundary_start;
                self.last_voiced_end = frame_end;
                self.silence_samples = 0;
                events.push(VadEvent::SpeechStarted(SpeechStart {
                    boundary_start,
                    onset: frame.timestamp,
                    pre_roll,
                }));
            }
        } else if voiced {
            self.last_voiced_end = frame_end;
            self.silence_samples = 0;
        } else {
            self.silence_samples = self.silence_samples.saturating_add(frame.len() as u64);
            if self.silence_samples >= self.end_of_speech_samples {
                self.speaking = false;
                events.push(VadEvent::SpeechEnded(SpeechEnd {
                    start: self.active_start,
                    end: self.last_voiced_end,
                    trailing_silence: samples_duration(
                        self.silence_samples,
                        self.config.sample_rate_hz,
                    ),
                    reason: SpeechEndReason::EndOfSpeech,
                }));
                self.silence_samples = 0;
            }
        }

        self.remember(frame);
        events
    }

    /// End an active utterance at stop without waiting for trailing silence.
    /// Returns `None` when no utterance is active.
    pub fn flush(&mut self) -> Option<VadEvent> {
        if !self.speaking {
            return None;
        }
        self.speaking = false;
        let trailing_silence = samples_duration(self.silence_samples, self.config.sample_rate_hz);
        self.silence_samples = 0;
        Some(VadEvent::SpeechEnded(SpeechEnd {
            start: self.active_start,
            end: self.last_voiced_end,
            trailing_silence,
            reason: SpeechEndReason::Flushed,
        }))
    }

    fn remember(&mut self, frame: CaptureFrame) {
        if self.max_pre_roll_samples == 0 || frame.is_empty() {
            return;
        }
        self.pre_roll.push_back(frame);
        self.pre_roll_samples = self.pre_roll_samples.saturating_add(frame.len() as u64);
        // Keep at least the configured pre-roll, rounded up to whole frames.
        // That guarantees the start of a word is never clipped while keeping
        // memory bounded to one frame beyond the configured duration.
        while self.pre_roll.len() > 1 && self.pre_roll_samples > self.max_pre_roll_samples {
            let front_len = self.pre_roll.front().map_or(0, |front| front.len() as u64);
            if self.pre_roll_samples.saturating_sub(front_len) >= self.max_pre_roll_samples {
                self.pre_roll.pop_front();
                self.pre_roll_samples -= front_len;
            } else {
                break;
            }
        }
    }
}

fn duration_samples_ceil(duration: Duration, sample_rate_hz: u32) -> u64 {
    let scaled = duration
        .as_nanos()
        .saturating_mul(u128::from(sample_rate_hz));
    let rounded = scaled.saturating_add(999_999_999) / 1_000_000_000;
    rounded.min(u128::from(u64::MAX)) as u64
}

fn samples_duration(samples: u64, sample_rate_hz: u32) -> Duration {
    let nanos =
        u128::from(samples).saturating_mul(1_000_000_000) / u128::from(sample_rate_hz.max(1));
    Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)
}

fn normalized_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let energy: u64 = samples
        .iter()
        .map(|&sample| {
            let value = i64::from(sample);
            (value * value) as u64
        })
        .sum();
    let mean_square = energy as f64 / samples.len() as f64;
    (mean_square.sqrt() / 32768.0) as f32
}
