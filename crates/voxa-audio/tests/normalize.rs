//! PCM normalization, channel downmix, sample-format conversion, resampling
//! and duration/clipping/continuity fixtures.

use std::f64::consts::PI;
use std::time::Duration;
use voxa_audio::{
    CANONICAL_SAMPLE_RATE_HZ, CaptureError, MAX_FRAME_SAMPLES, NormalizeReport, PcmFormat,
    PcmNormalizer, SampleFormat,
};
use voxa_core::Frame;

fn samples(frames: &[Frame]) -> Vec<i16> {
    let mut out = Vec::new();
    for frame in frames {
        assert!(frame.len <= MAX_FRAME_SAMPLES);
        out.extend_from_slice(&frame.data[..frame.len]);
    }
    out
}

fn encode_i16(interleaved: &[i16]) -> Vec<u8> {
    interleaved
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

fn normalize_all(
    format: PcmFormat,
    bytes: &[u8],
    chunk_size: usize,
) -> (Vec<Frame>, NormalizeReport) {
    let mut normalizer = PcmNormalizer::new(format).unwrap();
    let mut frames = Vec::new();
    for chunk in bytes.chunks(chunk_size.max(1)) {
        frames.extend(normalizer.push_bytes(chunk));
    }
    frames.extend(normalizer.finish());
    (frames, normalizer.report())
}

fn sine_fixture(
    sample_rate_hz: u32,
    channels: u16,
    frequency_hz: f64,
    duration_seconds: f64,
    amplitude: f64,
) -> Vec<u8> {
    let frames = (sample_rate_hz as f64 * duration_seconds).round() as usize;
    let mut interleaved = Vec::with_capacity(frames * usize::from(channels));
    for index in 0..frames {
        let value = (2.0 * PI * frequency_hz * index as f64 / f64::from(sample_rate_hz)).sin()
            * amplitude
            * 32767.0;
        for _ in 0..channels {
            interleaved.push(value.round() as i16);
        }
    }
    encode_i16(&interleaved)
}

fn zero_crossings(samples: &[i16]) -> usize {
    samples
        .windows(2)
        .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
        .count()
}

#[test]
fn validates_supported_rates_channels_and_formats() {
    for (rate, channels) in [(0, 1), (7_999, 1), (192_001, 1), (44_100, 0), (44_100, 9)] {
        assert_eq!(
            PcmNormalizer::new(PcmFormat::new(rate, channels, SampleFormat::Signed16)).err(),
            Some(CaptureError::InvalidConfiguration)
        );
    }
    for (rate, channels, format) in [
        (8_000, 1, SampleFormat::Signed16),
        (16_000, 1, SampleFormat::Signed16),
        (44_100, 2, SampleFormat::Signed24),
        (48_000, 2, SampleFormat::Signed32),
        (192_000, 8, SampleFormat::Float32),
    ] {
        let input = PcmFormat::new(rate, channels, format);
        let normalizer = PcmNormalizer::new(input).unwrap();
        assert_eq!(normalizer.format(), input);
        let report = normalizer.report();
        assert_eq!(report.input_format, input);
        assert_eq!(report.input_sample_frames, 0);
        assert_eq!(report.output_samples, 0);
        assert_eq!(report.clipped_samples, 0);
        assert_eq!(report.input_duration(), Duration::ZERO);
        assert_eq!(report.output_duration(), Duration::ZERO);
    }
    assert_eq!(
        PcmFormat::CANONICAL.sample_rate_hz,
        CANONICAL_SAMPLE_RATE_HZ
    );
    assert_eq!(PcmFormat::CANONICAL.channels, 1);
    assert_eq!(PcmFormat::CANONICAL.sample_format, SampleFormat::Signed16);
    assert!(PcmFormat::CANONICAL.is_canonical());
    assert!(!PcmFormat::new(44_100, 1, SampleFormat::Signed16).is_canonical());
    assert!(!PcmFormat::new(16_000, 2, SampleFormat::Signed16).is_canonical());
    assert!(!PcmFormat::new(16_000, 1, SampleFormat::Signed24).is_canonical());
    assert_eq!(
        PcmFormat::new(44_100, 2, SampleFormat::Signed24).bytes_per_frame(),
        6
    );
    assert_eq!(
        PcmFormat::new(48_000, 8, SampleFormat::Float32).bytes_per_frame(),
        32
    );
    assert_eq!(SampleFormat::Signed16.bytes_per_sample(), 2);
    assert_eq!(SampleFormat::Signed24.bytes_per_sample(), 3);
    assert_eq!(SampleFormat::Signed32.bytes_per_sample(), 4);
    assert_eq!(SampleFormat::Float32.bytes_per_sample(), 4);
}

#[test]
fn canonical_mono_i16_is_bit_exact_across_arbitrary_byte_splits() {
    let input: Vec<i16> = (0..700)
        .map(|index| match index % 5 {
            0 => i16::MIN,
            1 => -1,
            2 => 0,
            3 => 1,
            _ => i16::MAX,
        })
        .collect();
    let bytes = encode_i16(&input);
    let (frames, report) = normalize_all(PcmFormat::CANONICAL, &bytes, 1);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].len, MAX_FRAME_SAMPLES);
    assert_eq!(frames[1].len, 60);
    assert_eq!(samples(&frames), input);
    assert_eq!(report.input_sample_frames, 700);
    assert_eq!(report.output_samples, 700);
    assert_eq!(report.clipped_samples, 0);
    assert_eq!(report.input_duration(), report.output_duration());

    let (single, _) = normalize_all(PcmFormat::CANONICAL, &bytes, bytes.len());
    assert_eq!(single, frames);
}

#[test]
fn downmixes_supported_channel_layouts_to_mono() {
    for (channels, channel_sample, expected) in [
        (1, 16_384i16, 16_384i16),
        (2, 16_384, 16_384),
        (4, 8_192, 8_192),
        (8, 4_096, 4_096),
    ] {
        let mut interleaved = vec![channel_sample; usize::from(channels) * 4];
        // Keep four constant sample frames for every layout.
        let format = PcmFormat::new(16_000, channels, SampleFormat::Signed16);
        let (frames, report) = normalize_all(format, &encode_i16(&interleaved), 2);
        assert_eq!(report.input_sample_frames, 4);
        assert_eq!(samples(&frames), vec![expected; 4]);

        // Opposite full-scale channels cancel instead of overflowing.
        if channels == 2 {
            interleaved = vec![i16::MAX, i16::MIN, i16::MAX, i16::MIN];
            let (frames, report) = normalize_all(format, &encode_i16(&interleaved), 3);
            assert_eq!(report.clipped_samples, 0);
            let values = samples(&frames);
            assert!(values.iter().all(|value| value.abs() <= 1));
        }
    }
}

#[test]
fn converts_signed_and_float_sample_formats_then_clips_to_i16() {
    let cases = [
        (
            SampleFormat::Signed16,
            vec![16_384i32, -8_192],
            vec![16_384i16, -8_192],
        ),
        (
            SampleFormat::Signed24,
            vec![4_194_304, -2_097_152],
            vec![16_384, -8_192],
        ),
        (
            SampleFormat::Signed32,
            vec![1_073_741_824, -536_870_912],
            vec![16_384, -8_192],
        ),
    ];
    for (format, values, expected) in cases {
        let mut bytes = Vec::new();
        for value in values {
            match format {
                SampleFormat::Signed16 => {
                    bytes.extend_from_slice(&(value as i16).to_le_bytes());
                }
                SampleFormat::Signed24 => {
                    let raw = value.to_le_bytes();
                    bytes.extend_from_slice(&raw[..3]);
                }
                SampleFormat::Signed32 => {
                    bytes.extend_from_slice(&value.to_le_bytes());
                }
                SampleFormat::Float32 => unreachable!(),
            }
        }
        let (frames, report) =
            normalize_all(PcmFormat::new(16_000, 1, format), &bytes, bytes.len());
        assert_eq!(samples(&frames), expected, "format {format:?}");
        assert_eq!(report.input_sample_frames, 2);
        assert_eq!(report.output_samples, 2);
        assert_eq!(report.clipped_samples, 0);
    }

    // Signed 24-bit sign extension reaches both full-scale endpoints.
    let min_24 = [0x00u8, 0x00, 0x80];
    let max_24 = [0xFFu8, 0xFF, 0x7F];
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&min_24);
    bytes.extend_from_slice(&max_24);
    let (frames, report) =
        normalize_all(PcmFormat::new(16_000, 1, SampleFormat::Signed24), &bytes, 2);
    assert_eq!(samples(&frames), vec![i16::MIN, i16::MAX]);
    assert_eq!(report.clipped_samples, 0);

    // Signed 32-bit endpoints map to the full signed 16-bit range.
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&i32::MIN.to_le_bytes());
    bytes.extend_from_slice(&i32::MAX.to_le_bytes());
    let (frames, report) =
        normalize_all(PcmFormat::new(16_000, 1, SampleFormat::Signed32), &bytes, 3);
    assert_eq!(samples(&frames), vec![i16::MIN, i16::MAX]);
    assert_eq!(report.clipped_samples, 0);

    // Float samples at and beyond full scale are clamped and reported.
    let float_samples = [
        2.0f32,
        -2.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.5,
    ];
    let mut bytes = Vec::new();
    for value in float_samples {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let (frames, report) =
        normalize_all(PcmFormat::new(16_000, 1, SampleFormat::Float32), &bytes, 5);
    assert_eq!(
        samples(&frames),
        vec![32_767, -32_768, 0, 32_767, -32_768, 16_384]
    );
    assert_eq!(report.clipped_samples, 5);

    // Stereo clipping counts each offending channel independently.
    let mut bytes = Vec::new();
    for value in [2.0f32, 2.0, -0.25, 0.25] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let (frames, report) =
        normalize_all(PcmFormat::new(16_000, 2, SampleFormat::Float32), &bytes, 3);
    assert_eq!(samples(&frames), vec![32_767, 0]);
    assert_eq!(report.clipped_samples, 2);
}

#[test]
fn resamples_44_1_khz_stereo_fixture_with_duration_and_continuity() {
    let format = PcmFormat::new(44_100, 2, SampleFormat::Signed16);
    let bytes = sine_fixture(44_100, 2, 440.0, 1.0, 0.35);
    let (frames, report) = normalize_all(format, &bytes, bytes.len());
    assert_eq!(frames.len(), 25);
    assert!(frames.iter().all(|frame| frame.len == MAX_FRAME_SAMPLES));
    let output = samples(&frames);
    assert_eq!(output.len(), CANONICAL_SAMPLE_RATE_HZ as usize);
    assert_eq!(report.input_sample_frames, 44_100);
    assert_eq!(report.output_samples, 16_000);
    assert_eq!(report.clipped_samples, 0);
    assert_eq!(report.input_duration(), Duration::from_secs(1));
    assert_eq!(report.output_duration(), Duration::from_secs(1));

    // 440 Hz over one second has about 880 zero crossings; adjacent samples
    // stay continuous rather than jumping at chunk or frame boundaries.
    let crossings = zero_crossings(&output);
    assert!((870..=890).contains(&crossings), "crossings {crossings}");
    let max_delta = output
        .windows(2)
        .map(|pair| (i32::from(pair[1]) - i32::from(pair[0])).unsigned_abs())
        .max()
        .unwrap();
    assert!(max_delta < 3_000, "max delta {max_delta}");

    // Byte chunks that split samples and sample frames give identical output.
    let mut chunked = PcmNormalizer::new(format).unwrap();
    let mut chunked_frames = Vec::new();
    let sizes = [1usize, 3, 7, 13, 257, 1_001];
    let mut offset = 0;
    let mut index = 0;
    while offset < bytes.len() {
        let size = sizes[index % sizes.len()];
        let end = (offset + size).min(bytes.len());
        chunked_frames.extend(chunked.push_bytes(&bytes[offset..end]));
        offset = end;
        index += 1;
    }
    chunked_frames.extend(chunked.finish());
    assert_eq!(chunked_frames, frames);
    assert_eq!(chunked.report(), report);
}

#[test]
fn resamples_48_khz_stereo_fixture_and_flushes_partial_frame() {
    let format = PcmFormat::new(48_000, 2, SampleFormat::Signed16);
    let bytes = sine_fixture(48_000, 2, 1_000.0, 1.0, 0.25);
    let (frames, report) = normalize_all(format, &bytes, bytes.len());
    assert_eq!(frames.len(), 25);
    assert!(frames.iter().all(|frame| frame.len == MAX_FRAME_SAMPLES));
    let output = samples(&frames);
    assert_eq!(output.len(), CANONICAL_SAMPLE_RATE_HZ as usize);
    assert_eq!(report.input_sample_frames, 48_000);
    assert_eq!(report.output_samples, 16_000);
    assert_eq!(report.clipped_samples, 0);
    assert_eq!(report.input_duration(), Duration::from_secs(1));
    assert_eq!(report.output_duration(), Duration::from_secs(1));
    let crossings = zero_crossings(&output);
    assert!(
        (1_980..=2_020).contains(&crossings),
        "crossings {crossings}"
    );

    // A shorter 48 kHz fixture ends with a partial output frame flushed by
    // finish while preserving duration exactly.
    let short = sine_fixture(48_000, 2, 1_000.0, 0.1, 0.25);
    let mut normalizer = PcmNormalizer::new(format).unwrap();
    let mut frames = normalizer.push_bytes(&short);
    assert_eq!(frames.len(), 2);
    assert!(frames.iter().all(|frame| frame.len == MAX_FRAME_SAMPLES));
    frames.extend(normalizer.finish());
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[2].len, 320);
    let report = normalizer.report();
    assert_eq!(report.input_sample_frames, 4_800);
    assert_eq!(report.output_samples, 1_600);
    assert_eq!(report.input_duration(), Duration::from_millis(100));
    assert_eq!(report.output_duration(), Duration::from_millis(100));
    assert!(normalizer.finish().is_empty());
}

#[test]
fn clips_out_of_range_44_1_and_48_khz_fixtures_without_wrapping() {
    for (rate, frames) in [(44_100u32, 4_410usize), (48_000, 4_800)] {
        let format = PcmFormat::new(rate, 2, SampleFormat::Float32);
        let mut bytes = Vec::new();
        for index in 0..frames {
            let value = if index < frames / 2 { 2.0f32 } else { -2.0 };
            bytes.extend_from_slice(&value.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let (normalized, report) = normalize_all(format, &bytes, 997);
        let output = samples(&normalized);
        assert_eq!(report.input_sample_frames, frames as u64);
        assert_eq!(report.output_samples, 1_600);
        assert_eq!(report.clipped_samples, (frames * 2) as u64);
        assert_eq!(report.input_duration(), Duration::from_millis(100));
        assert_eq!(report.output_duration(), Duration::from_millis(100));
        assert_eq!(output.len(), 1_600);
        assert_eq!(output[0], i16::MAX);
        assert_eq!(output[output.len() - 1], i16::MIN);
        assert!(output[..output.len() / 2].iter().all(|sample| *sample >= 0));
        assert!(output[output.len() / 2..].iter().all(|sample| *sample <= 0));

        let (chunked, report_chunked) = normalize_all(format, &bytes, 13);
        assert_eq!(chunked, normalized);
        assert_eq!(report_chunked, report);
    }
}

#[test]
fn upsamples_lower_rates_and_supports_multi_channel_float_input() {
    let bytes = encode_i16(&vec![8_192i16; 8_000]);
    let (frames, report) = normalize_all(
        PcmFormat::new(8_000, 1, SampleFormat::Signed16),
        &bytes,
        113,
    );
    assert_eq!(report.input_sample_frames, 8_000);
    assert_eq!(report.output_samples, 16_000);
    assert_eq!(report.input_duration(), Duration::from_secs(1));
    assert_eq!(report.output_duration(), Duration::from_secs(1));
    assert_eq!(frames.len(), 25);
    assert!(samples(&frames).iter().all(|sample| *sample == 8_192));

    let mut bytes = Vec::new();
    for _ in 0..480 {
        for _ in 0..8 {
            bytes.extend_from_slice(&0.25f32.to_le_bytes());
        }
    }
    let (frames, report) =
        normalize_all(PcmFormat::new(48_000, 8, SampleFormat::Float32), &bytes, 17);
    assert_eq!(report.input_sample_frames, 480);
    assert_eq!(report.output_samples, 160);
    assert_eq!(report.clipped_samples, 0);
    assert_eq!(samples(&frames), vec![8_192; 160]);
}

#[test]
fn discards_only_incomplete_trailing_input_bytes_on_finish() {
    let format = PcmFormat::new(16_000, 2, SampleFormat::Signed16);
    let mut normalizer = PcmNormalizer::new(format).unwrap();
    let mut bytes = encode_i16(&[1_000, 1_000, 2_000, 2_000]);
    bytes.push(0x7F); // Half of a trailing sample, not a full frame.
    let mut frames = normalizer.push_bytes(&bytes);
    frames.extend(normalizer.finish());
    assert_eq!(samples(&frames), vec![1_000, 2_000]);
    let report = normalizer.report();
    assert_eq!(report.input_sample_frames, 2);
    assert_eq!(report.output_samples, 2);
    assert_eq!(report.clipped_samples, 0);
}
