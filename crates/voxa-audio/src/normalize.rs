//! Portable PCM normalization and streaming sample-rate conversion.
//!
//! Microphone adapters may receive mono, stereo or multi-channel audio in
//! several integer and floating-point sample formats at common device rates
//! such as 44.1 kHz or 48 kHz. The speech worker always negotiates canonical
//! mono 16 kHz signed 16-bit little-endian PCM (`pcm_s16le`). [`PcmNormalizer`]
//! downmixes supported input channels, converts supported sample formats,
//! resamples to 16 kHz and emits bounded [`Frame`] chunks matching the worker
//! format.
//!
//! Resampling is a streaming linear interpolator with exact rational sample
//! positioning. Splitting input bytes at arbitrary boundaries produces the
//! same output as feeding the same stream at once, and [`PcmNormalizer::finish`]
//! flushes the remaining partial output frame so duration is preserved.
//! Out-of-range or non-finite input samples are clamped to the signed 16-bit
//! range and counted in [`NormalizeReport::clipped_samples`].

use crate::{CANONICAL_SAMPLE_RATE_HZ, CaptureError, Frame, MAX_FRAME_SAMPLES};
use std::{fmt, time::Duration};

/// Smallest supported input sample rate in Hz.
pub const MIN_INPUT_SAMPLE_RATE_HZ: u32 = 8_000;
/// Largest supported input sample rate in Hz.
pub const MAX_INPUT_SAMPLE_RATE_HZ: u32 = 192_000;
/// Maximum number of interleaved input channels mixed to mono.
pub const MAX_INPUT_CHANNELS: u16 = 8;

/// Encoding of one interleaved input PCM sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    /// Signed 16-bit little-endian PCM (`i16`).
    Signed16,
    /// Signed 24-bit little-endian packed PCM in three bytes.
    Signed24,
    /// Signed 32-bit little-endian PCM (`i32`).
    Signed32,
    /// IEEE 754 32-bit little-endian floating point in `[-1.0, 1.0]`.
    Float32,
}

impl SampleFormat {
    /// Byte width of one sample in this encoding.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::Signed16 => 2,
            Self::Signed24 => 3,
            Self::Signed32 | Self::Float32 => 4,
        }
    }
}

/// Description of the interleaved input PCM coming from a capture adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PcmFormat {
    /// Input sample rate in Hz. Supported range is
    /// [`MIN_INPUT_SAMPLE_RATE_HZ`]..=[`MAX_INPUT_SAMPLE_RATE_HZ`].
    pub sample_rate_hz: u32,
    /// Number of interleaved channels. Supported range is 1..=[`MAX_INPUT_CHANNELS`].
    pub channels: u16,
    /// Encoding of each channel sample.
    pub sample_format: SampleFormat,
}

impl PcmFormat {
    /// Canonical worker format: mono, 16 kHz, signed 16-bit little-endian PCM.
    pub const CANONICAL: Self = Self {
        sample_rate_hz: CANONICAL_SAMPLE_RATE_HZ,
        channels: 1,
        sample_format: SampleFormat::Signed16,
    };

    pub const fn new(sample_rate_hz: u32, channels: u16, sample_format: SampleFormat) -> Self {
        Self {
            sample_rate_hz,
            channels,
            sample_format,
        }
    }

    /// Validate that this adapter format is supported for normalization.
    pub fn validate(&self) -> Result<(), CaptureError> {
        if !(MIN_INPUT_SAMPLE_RATE_HZ..=MAX_INPUT_SAMPLE_RATE_HZ).contains(&self.sample_rate_hz) {
            return Err(CaptureError::InvalidConfiguration);
        }
        if self.channels == 0 || self.channels > MAX_INPUT_CHANNELS {
            return Err(CaptureError::InvalidConfiguration);
        }
        Ok(())
    }

    /// True when the input already matches the canonical worker format.
    pub const fn is_canonical(&self) -> bool {
        self.sample_rate_hz == CANONICAL_SAMPLE_RATE_HZ
            && self.channels == 1
            && matches!(self.sample_format, SampleFormat::Signed16)
    }

    /// Bytes in one interleaved PCM sample frame across all channels.
    pub const fn bytes_per_frame(&self) -> usize {
        self.sample_format.bytes_per_sample() * self.channels as usize
    }
}

/// Counters for one normalization stream. No audio samples are retained here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalizeReport {
    pub input_format: PcmFormat,
    /// Interleaved input sample frames consumed across all channels.
    pub input_sample_frames: u64,
    /// Mono canonical output samples produced. Includes samples waiting in a
    /// partial output frame until [`PcmNormalizer::finish`] flushes it.
    pub output_samples: u64,
    /// Individual input channel samples clamped from outside the supported
    /// normalized range.
    pub clipped_samples: u64,
}

impl NormalizeReport {
    /// Input duration derived from the input sample rate.
    pub fn input_duration(&self) -> Duration {
        duration_from_samples(self.input_sample_frames, self.input_format.sample_rate_hz)
    }

    /// Output duration in canonical 16 kHz samples.
    pub fn output_duration(&self) -> Duration {
        duration_from_samples(self.output_samples, CANONICAL_SAMPLE_RATE_HZ)
    }
}

/// Streaming PCM normalizer for one recording stream.
///
/// Feed interleaved little-endian bytes with [`Self::push_bytes`] in any chunk
/// size. Complete canonical 640-sample [`Frame`] chunks are returned as soon as
/// they are ready. Call [`Self::finish`] at the end of capture to flush the last
/// partial frame. Create a fresh normalizer for each recording session.
pub struct PcmNormalizer {
    format: PcmFormat,
    pending_bytes: Vec<u8>,
    pending_out: [i16; MAX_FRAME_SAMPLES],
    pending_out_len: usize,
    previous: f64,
    /// Exact numerator of the next output position in input-sample units,
    /// scaled by the canonical output rate.
    next_output_num: u128,
    input_sample_frames: u64,
    output_samples: u64,
    clipped_samples: u64,
}

impl fmt::Debug for PcmNormalizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcmNormalizer")
            .field("format", &self.format)
            .field("pending_bytes", &self.pending_bytes.len())
            .field("pending_output_samples", &self.pending_out_len)
            .field("input_sample_frames", &self.input_sample_frames)
            .field("output_samples", &self.output_samples)
            .field("clipped_samples", &self.clipped_samples)
            .finish_non_exhaustive()
    }
}

impl PcmNormalizer {
    /// Create a normalizer for `format`. Invalid rates, channel counts or
    /// sample formats fail without allocating capture resources.
    pub fn new(format: PcmFormat) -> Result<Self, CaptureError> {
        format.validate()?;
        Ok(Self {
            format,
            pending_bytes: Vec::new(),
            pending_out: [0; MAX_FRAME_SAMPLES],
            pending_out_len: 0,
            previous: 0.0,
            next_output_num: 0,
            input_sample_frames: 0,
            output_samples: 0,
            clipped_samples: 0,
        })
    }

    /// Input format being normalized.
    pub const fn format(&self) -> PcmFormat {
        self.format
    }

    /// Counters for all input pushed so far.
    pub const fn report(&self) -> NormalizeReport {
        NormalizeReport {
            input_format: self.format,
            input_sample_frames: self.input_sample_frames,
            output_samples: self.output_samples,
            clipped_samples: self.clipped_samples,
        }
    }

    /// Consume interleaved little-endian bytes and return completed worker
    /// frames. Bytes may split a sample or sample frame across calls; partial
    /// input is buffered until the rest arrives. Trailing incomplete input at
    /// [`Self::finish`] is discarded.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<Frame> {
        let mut frames = Vec::new();
        if bytes.is_empty() {
            return frames;
        }
        let frame_bytes = self.format.bytes_per_frame();
        let mut buffer = std::mem::take(&mut self.pending_bytes);
        buffer.extend_from_slice(bytes);
        let mut offset = 0usize;
        while offset + frame_bytes <= buffer.len() {
            let frame = &buffer[offset..offset + frame_bytes];
            let (mono, clipped) = decode_mono(self.format, frame);
            self.clipped_samples = self.clipped_samples.saturating_add(clipped);
            self.push_mono(mono, &mut frames);
            offset += frame_bytes;
        }
        if offset == buffer.len() {
            buffer.clear();
        } else {
            buffer.drain(..offset);
        }
        self.pending_bytes = buffer;
        frames
    }

    /// Flush the remaining partial output frame after capture ends.
    /// Incomplete trailing input bytes are discarded and no input is invented
    /// beyond the held last sample. Calling `finish` again returns no frames.
    pub fn finish(&mut self) -> Vec<Frame> {
        let mut frames = Vec::new();
        let end_num =
            (self.input_sample_frames as u128).saturating_mul(CANONICAL_SAMPLE_RATE_HZ as u128);
        let input_rate = self.format.sample_rate_hz as u128;
        while self.next_output_num < end_num {
            let held = self.previous;
            self.emit_sample(held, &mut frames);
            self.next_output_num = self.next_output_num.saturating_add(input_rate);
        }
        self.flush_pending_output(&mut frames);
        self.pending_bytes.clear();
        frames
    }

    fn push_mono(&mut self, sample: f64, frames: &mut Vec<Frame>) {
        let index = self.input_sample_frames;
        self.input_sample_frames = index.saturating_add(1);
        let input_rate = self.format.sample_rate_hz as u128;
        let output_rate = CANONICAL_SAMPLE_RATE_HZ as u128;
        if index == 0 {
            self.previous = sample;
            while self.next_output_num == 0 {
                self.emit_sample(sample, frames);
                self.next_output_num = self.next_output_num.saturating_add(input_rate);
            }
            return;
        }
        let limit = (index as u128).saturating_mul(output_rate);
        let previous_num = ((index - 1) as u128).saturating_mul(output_rate);
        while self.next_output_num <= limit {
            let offset = self.next_output_num.saturating_sub(previous_num);
            let fraction = (offset.min(output_rate) as f64) / (output_rate as f64);
            let value = self.previous + (sample - self.previous) * fraction;
            self.emit_sample(value, frames);
            self.next_output_num = self.next_output_num.saturating_add(input_rate);
        }
        self.previous = sample;
    }

    fn emit_sample(&mut self, sample: f64, frames: &mut Vec<Frame>) {
        let scaled = (sample * 32768.0).round().clamp(-32768.0, 32767.0);
        self.pending_out[self.pending_out_len] = scaled as i16;
        self.pending_out_len += 1;
        self.output_samples = self.output_samples.saturating_add(1);
        if self.pending_out_len == MAX_FRAME_SAMPLES {
            self.flush_pending_output(frames);
        }
    }

    fn flush_pending_output(&mut self, frames: &mut Vec<Frame>) {
        if self.pending_out_len == 0 {
            return;
        }
        let mut data = [0i16; MAX_FRAME_SAMPLES];
        data[..self.pending_out_len].copy_from_slice(&self.pending_out[..self.pending_out_len]);
        frames.push(Frame {
            data,
            len: self.pending_out_len,
        });
        self.pending_out_len = 0;
    }
}

fn decode_mono(format: PcmFormat, frame: &[u8]) -> (f64, u64) {
    let width = format.sample_format.bytes_per_sample();
    let channels = format.channels as usize;
    let mut sum = 0.0;
    let mut clipped = 0u64;
    for channel in 0..channels {
        let start = channel * width;
        let (value, was_clipped) =
            decode_channel(format.sample_format, &frame[start..start + width]);
        sum += value;
        clipped += u64::from(was_clipped);
    }
    (sum / channels as f64, clipped)
}

fn decode_channel(format: SampleFormat, bytes: &[u8]) -> (f64, bool) {
    let raw = match format {
        SampleFormat::Signed16 => f64::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32768.0,
        SampleFormat::Signed24 => {
            let sign_extended = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8;
            f64::from(sign_extended) / 8_388_608.0
        }
        SampleFormat::Signed32 => {
            f64::from(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
                / 2_147_483_648.0
        }
        SampleFormat::Float32 => {
            f64::from(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
    };
    if raw.is_nan() {
        (0.0, true)
    } else if raw > 1.0 {
        (1.0, true)
    } else if raw < -1.0 {
        (-1.0, true)
    } else {
        (raw, false)
    }
}

fn duration_from_samples(samples: u64, sample_rate_hz: u32) -> Duration {
    if sample_rate_hz == 0 {
        return Duration::ZERO;
    }
    let rate = u64::from(sample_rate_hz);
    let seconds = samples / rate;
    let remainder = samples % rate;
    let nanos = (u128::from(remainder) * 1_000_000_000 / u128::from(rate)) as u32;
    Duration::new(seconds, nanos)
}
