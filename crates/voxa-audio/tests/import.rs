//! Audio file decoding fixtures for WAV, AIFF and AIFF-C, normalized through
//! the canonical mono 16 kHz signed 16-bit path without any microphone.

use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use voxa_audio::{NormalizedAudioFile, PcmFormat, SampleFormat};
use voxa_core::import::{ImportAudioSource, ImportError};

static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

struct TempFile(PathBuf);

impl TempFile {
    fn new(extension: &str, bytes: &[u8]) -> Self {
        let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "voxa-audio-import-{}-{id}.{extension}",
            std::process::id()
        ));
        fs::write(&path, bytes).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + body.len() + 1);
    bytes.extend_from_slice(id);
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(body);
    if body.len() % 2 == 1 {
        bytes.push(0);
    }
    bytes
}

fn little_chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + body.len() + 1);
    bytes.extend_from_slice(id);
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(body);
    if body.len() % 2 == 1 {
        bytes.push(0);
    }
    bytes
}

struct WavSpec<'a> {
    format_tag: u16,
    bits: u16,
    channels: u16,
    rate: u32,
    data: &'a [u8],
    extensible: bool,
    extra_before_fmt: bool,
}

fn build_wav(spec: WavSpec<'_>) -> Vec<u8> {
    let block_align = spec.channels * (spec.bits / 8);
    let byte_rate = spec.rate * u32::from(block_align);
    let mut format = Vec::new();
    format.extend_from_slice(&spec.format_tag.to_le_bytes());
    format.extend_from_slice(&spec.channels.to_le_bytes());
    format.extend_from_slice(&spec.rate.to_le_bytes());
    format.extend_from_slice(&byte_rate.to_le_bytes());
    format.extend_from_slice(&block_align.to_le_bytes());
    format.extend_from_slice(&spec.bits.to_le_bytes());
    if spec.extensible {
        format.extend_from_slice(&22u16.to_le_bytes());
        format.extend_from_slice(&spec.bits.to_le_bytes());
        format.extend_from_slice(&0u32.to_le_bytes());
        let mut guid = [0u8; 16];
        guid[0..2].copy_from_slice(&spec.format_tag.to_le_bytes());
        guid[2..].copy_from_slice(&[
            0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
        ]);
        format.extend_from_slice(&guid);
    }
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    if spec.extra_before_fmt {
        body.extend_from_slice(&little_chunk(b"LIST", b"INFOsynthetic"));
    }
    body.extend_from_slice(&little_chunk(b"fmt ", &format));
    body.extend_from_slice(&little_chunk(b"data", spec.data));
    let mut bytes = Vec::with_capacity(8 + body.len());
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

fn extended80(value: f64) -> [u8; 10] {
    assert!(value > 0.0 && value.is_finite());
    let exp = value.log2().floor() as i32;
    let mantissa = (value / 2f64.powi(exp) * 2f64.powi(63)) as u64;
    let biased = (exp + 16_383) as u16;
    let mut bytes = [0u8; 10];
    bytes[0..2].copy_from_slice(&biased.to_be_bytes());
    bytes[2..10].copy_from_slice(&mantissa.to_be_bytes());
    bytes
}

fn build_aiff(
    aifc: bool,
    compression: &[u8; 4],
    channels: u16,
    rate: f64,
    bits: u16,
    frames: u32,
    data: &[u8],
) -> Vec<u8> {
    let mut comm = Vec::new();
    comm.extend_from_slice(&channels.to_be_bytes());
    comm.extend_from_slice(&frames.to_be_bytes());
    comm.extend_from_slice(&bits.to_be_bytes());
    comm.extend_from_slice(&extended80(rate));
    if aifc {
        comm.extend_from_slice(compression);
        comm.push(0); // empty Pascal compression name
    }
    let mut ssnd = vec![0u8; 8];
    ssnd.extend_from_slice(data);
    let mut chunks = chunk(b"COMM", &comm);
    chunks.extend_from_slice(&chunk(b"SSND", &ssnd));
    let mut body = Vec::new();
    body.extend_from_slice(if aifc { b"AIFC" } else { b"AIFF" });
    body.extend_from_slice(&chunks);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"FORM");
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

fn collect_samples(
    path: &Path,
) -> (
    NormalizedAudioFile,
    Vec<i16>,
    Vec<voxa_core::ImportProgress>,
) {
    let mut file = NormalizedAudioFile::open(path).unwrap();
    let mut samples = Vec::new();
    let mut progress = Vec::new();
    while let Some(chunk) = file.next_chunk(&|| false).unwrap() {
        for frame in &chunk.frames {
            samples.extend_from_slice(&frame.data[..frame.len]);
        }
        progress.push(file.progress());
        assert_eq!(
            chunk.input_frames_processed,
            progress.last().unwrap().input_frames_processed
        );
    }
    (file, samples, progress)
}

fn i16_le(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

#[test]
fn decodes_canonical_wav_with_exact_samples_and_progress() {
    let input: Vec<i16> = (0..1_000)
        .map(|index| match index % 4 {
            0 => i16::MIN,
            1 => -1,
            2 => 0,
            _ => i16::MAX,
        })
        .collect();
    let wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 16,
        channels: 1,
        rate: 16_000,
        data: &i16_le(&input),
        extensible: false,
        extra_before_fmt: true,
    });
    let file = TempFile::new("wav", &wav);
    let (mut normalized, samples, progress) = collect_samples(file.path());
    assert_eq!(normalized.input_format(), PcmFormat::CANONICAL);
    assert_eq!(normalized.info().total_input_frames, 1_000);
    assert_eq!(normalized.info().total_input_bytes, 2_000);
    assert_eq!(normalized.info().duration, Duration::new(0, 62_500_000));
    assert_eq!(samples, input);
    assert_eq!(progress.len(), 1);
    assert!(progress[0].audio_complete);
    assert_eq!(progress[0].fraction(), 1.0);
    assert_eq!(progress[0].output_samples, 1_000);
    assert_eq!(progress[0].clipped_samples, 0);
    assert!(normalized.next_chunk(&|| false).unwrap().is_none());
}

#[test]
fn normalizes_44_1k_and_48k_stereo_fixtures_with_duration_and_continuity() {
    for (rate, frames) in [(44_100u32, 4_410usize), (48_000, 4_800)] {
        let mut bytes = Vec::new();
        for _ in 0..frames {
            bytes.extend_from_slice(&16_384i16.to_le_bytes());
            bytes.extend_from_slice(&16_384i16.to_le_bytes());
        }
        let wav = build_wav(WavSpec {
            format_tag: 1,
            bits: 16,
            channels: 2,
            rate,
            data: &bytes,
            extensible: false,
            extra_before_fmt: false,
        });
        let file = TempFile::new("wav", &wav);
        let (normalized, samples, progress) = collect_samples(file.path());
        assert_eq!(normalized.input_format().channels, 2);
        assert_eq!(normalized.info().total_input_frames, frames as u64);
        assert_eq!(normalized.info().duration, Duration::from_millis(100));
        assert!(
            (samples.len() as i64 - 1_600).abs() <= 1,
            "rate {rate} produced {} samples",
            samples.len()
        );
        assert!(samples.iter().all(|sample| *sample == 16_384));
        assert!(progress.len() > 1);
        assert!(
            progress
                .windows(2)
                .all(|pair| pair[1].fraction() >= pair[0].fraction())
        );
        let last = progress.last().unwrap();
        assert!(last.audio_complete);
        assert_eq!(last.fraction(), 1.0);
        assert_eq!(last.input_bytes_read, normalized.info().total_input_bytes);
    }
}

#[test]
fn decodes_wav_integer_float_u8_and_extensible_encodings() {
    // 8-bit unsigned expands to signed 16-bit.
    let wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 8,
        channels: 1,
        rate: 16_000,
        data: &[128, 255, 0],
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, [0, 32_512, -32_768]);

    // 24-bit little-endian signed.
    let samples24 = [4_194_304i32, -2_097_152];
    let mut bytes = Vec::new();
    for value in samples24 {
        let raw = value.to_le_bytes();
        bytes.extend_from_slice(&raw[..3]);
    }
    let wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 24,
        channels: 1,
        rate: 16_000,
        data: &bytes,
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let (normalized, samples, _) = collect_samples(file.path());
    assert_eq!(
        normalized.input_format().sample_format,
        SampleFormat::Signed24
    );
    assert_eq!(samples, [16_384, -8_192]);

    // 32-bit little-endian signed.
    let bytes: Vec<u8> = [1_073_741_824i32, -536_870_912]
        .into_iter()
        .flat_map(i32::to_le_bytes)
        .collect();
    let wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 32,
        channels: 1,
        rate: 16_000,
        data: &bytes,
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, [16_384, -8_192]);

    // 32-bit IEEE float with clipping counted.
    let bytes: Vec<u8> = [0.5f32, -0.25, 2.0]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    let wav = build_wav(WavSpec {
        format_tag: 3,
        bits: 32,
        channels: 1,
        rate: 16_000,
        data: &bytes,
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let (_, samples, progress) = collect_samples(file.path());
    assert_eq!(samples, [16_384, -8_192, 32_767]);
    assert_eq!(progress.last().unwrap().clipped_samples, 1);

    // 64-bit IEEE float converts to f32 and then canonical i16.
    let bytes: Vec<u8> = [0.25f64].into_iter().flat_map(f64::to_le_bytes).collect();
    let wav = build_wav(WavSpec {
        format_tag: 3,
        bits: 64,
        channels: 1,
        rate: 16_000,
        data: &bytes,
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, [8_192]);

    // WAVE_FORMAT_EXTENSIBLE with stereo 24-bit PCM.
    let mut bytes = Vec::new();
    for value in [4_194_304i32, -4_194_304] {
        let raw = value.to_le_bytes();
        bytes.extend_from_slice(&raw[..3]);
        bytes.extend_from_slice(&raw[..3]);
    }
    let wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 24,
        channels: 2,
        rate: 16_000,
        data: &bytes,
        extensible: true,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let (normalized, samples, _) = collect_samples(file.path());
    assert_eq!(normalized.input_format().channels, 2);
    assert_eq!(
        normalized.input_format().sample_format,
        SampleFormat::Signed24
    );
    assert_eq!(samples, [16_384, -16_384]);
}

#[test]
fn decodes_aiff_and_aifc_uncompressed_and_float_fixtures() {
    // AIFF big-endian 16-bit.
    let input = [i16::MIN, -8_192, 0, 8_192, i16::MAX];
    let data: Vec<u8> = input
        .iter()
        .flat_map(|sample| sample.to_be_bytes())
        .collect();
    let bytes = build_aiff(false, b"NONE", 1, 16_000.0, 16, input.len() as u32, &data);
    let file = TempFile::new("aiff", &bytes);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, input);

    // AIFF 8-bit signed expands to signed 16-bit.
    let bytes = build_aiff(false, b"NONE", 1, 16_000.0, 8, 3, &[0x80, 0x00, 0x7f]);
    let file = TempFile::new("aif", &bytes);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, [-32_768, 0, 32_512]);

    // AIFF 24-bit big-endian.
    let mut data = Vec::new();
    for value in [4_194_304i32, -2_097_152] {
        let raw = value.to_be_bytes();
        data.extend_from_slice(&raw[1..]);
    }
    let bytes = build_aiff(false, b"NONE", 1, 16_000.0, 24, 2, &data);
    let file = TempFile::new("aiff", &bytes);
    let (normalized, samples, _) = collect_samples(file.path());
    assert_eq!(
        normalized.input_format().sample_format,
        SampleFormat::Signed24
    );
    assert_eq!(samples, [16_384, -8_192]);

    // AIFF 32-bit big-endian at 44.1 kHz constant signal preserves duration.
    let mut data = Vec::new();
    for _ in 0..4_410 {
        data.extend_from_slice(&1_073_741_824i32.to_be_bytes());
    }
    let bytes = build_aiff(false, b"NONE", 1, 44_100.0, 32, 4_410, &data);
    let file = TempFile::new("aiff", &bytes);
    let (normalized, samples, _) = collect_samples(file.path());
    assert_eq!(normalized.info().duration, Duration::from_millis(100));
    assert!((samples.len() as i64 - 1_600).abs() <= 1);
    assert!(samples.iter().all(|sample| *sample == 16_384));

    // AIFC little-endian `sowt` PCM.
    let input = [16_384i16, -8_192];
    let data = i16_le(&input);
    let bytes = build_aiff(true, b"sowt", 1, 16_000.0, 16, 2, &data);
    let file = TempFile::new("aifc", &bytes);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, input);

    // AIFC big-endian `fl32` float.
    let mut data = Vec::new();
    for value in [0.5f32, -0.25] {
        data.extend_from_slice(&value.to_be_bytes());
    }
    let bytes = build_aiff(true, b"fl32", 1, 16_000.0, 32, 2, &data);
    let file = TempFile::new("aifc", &bytes);
    let (_, samples, _) = collect_samples(file.path());
    assert_eq!(samples, [16_384, -8_192]);
}

#[test]
fn rejects_malformed_truncated_and_unsupported_inputs() {
    let cases: Vec<(&str, Vec<u8>, ImportError)> = vec![
        (
            "wav",
            b"not an audio file".to_vec(),
            ImportError::MalformedInput,
        ),
        ("wav", Vec::new(), ImportError::MalformedInput),
        (
            "wav",
            b"RIFF\x10\x00\x00\x00WAVEfmt ".to_vec(),
            ImportError::MalformedInput,
        ),
        (
            "wav",
            b"RIFF\x04\x00\x00\x00WAVEjunk".to_vec(),
            ImportError::MalformedInput,
        ),
        (
            "mp3",
            b"ID3 synthetic unsupported".to_vec(),
            ImportError::UnsupportedFormat,
        ),
        (
            "aiff",
            b"FORM\x10\x00\x00\x00AIFFCOMM".to_vec(),
            ImportError::MalformedInput,
        ),
    ];
    for (index, (extension, bytes, expected)) in cases.into_iter().enumerate() {
        let file = TempFile::new(extension, &bytes);
        assert_eq!(
            NormalizedAudioFile::open(file.path()).err(),
            Some(expected),
            "case {index} ({extension})"
        );
    }

    // Supported container but unsupported codec tag.
    let wav = build_wav(WavSpec {
        format_tag: 6, // A-law
        bits: 8,
        channels: 1,
        rate: 16_000,
        data: &[1, 2, 3],
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    assert_eq!(
        NormalizedAudioFile::open(file.path()).err(),
        Some(ImportError::UnsupportedFormat)
    );

    // Unsupported sample rate and too many channels.
    for (rate, channels) in [(1_000, 1), (16_000, 9)] {
        let wav = build_wav(WavSpec {
            format_tag: 1,
            bits: 16,
            channels,
            rate,
            data: &i16_le(&[1, 2]),
            extensible: false,
            extra_before_fmt: false,
        });
        let file = TempFile::new("wav", &wav);
        assert_eq!(
            NormalizedAudioFile::open(file.path()).err(),
            Some(ImportError::UnsupportedFormat)
        );
    }

    // Empty data and partial frame data are malformed.
    for data in [vec![], vec![1u8, 2, 3]] {
        let wav = build_wav(WavSpec {
            format_tag: 1,
            bits: 16,
            channels: 1,
            rate: 16_000,
            data: &data,
            extensible: false,
            extra_before_fmt: false,
        });
        let file = TempFile::new("wav", &wav);
        assert_eq!(
            NormalizedAudioFile::open(file.path()).err(),
            Some(ImportError::MalformedInput)
        );
    }

    // Data chunk declared longer than the file.
    let mut wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 16,
        channels: 1,
        rate: 16_000,
        data: &i16_le(&[1, 2, 3]),
        extensible: false,
        extra_before_fmt: false,
    });
    wav.pop();
    let file = TempFile::new("wav", &wav);
    assert_eq!(
        NormalizedAudioFile::open(file.path()).err(),
        Some(ImportError::MalformedInput)
    );

    // AIFF with unsupported compression.
    let bytes = build_aiff(true, b"ima4", 1, 16_000.0, 16, 2, &[0; 4]);
    let file = TempFile::new("aifc", &bytes);
    assert_eq!(
        NormalizedAudioFile::open(file.path()).err(),
        Some(ImportError::UnsupportedFormat)
    );

    // AIFF declares more sample frames than SSND provides.
    let bytes = build_aiff(false, b"NONE", 1, 16_000.0, 16, 5, &[0; 4]);
    let file = TempFile::new("aiff", &bytes);
    assert_eq!(
        NormalizedAudioFile::open(file.path()).err(),
        Some(ImportError::MalformedInput)
    );

    // Missing file is an I/O failure without path text.
    let missing = std::env::temp_dir().join(format!(
        "voxa-audio-import-missing-{}.wav",
        std::process::id()
    ));
    let error = NormalizedAudioFile::open(&missing).err().unwrap();
    assert_eq!(error, ImportError::Io);
    assert!(!error.to_string().contains("voxa-audio-import-missing"));
}

#[test]
fn cancellation_checks_before_each_bounded_read() {
    let frames = 16_000usize;
    let mut data = Vec::with_capacity(frames * 2);
    for _ in 0..frames {
        data.extend_from_slice(&1_000i16.to_le_bytes());
    }
    let wav = build_wav(WavSpec {
        format_tag: 1,
        bits: 16,
        channels: 1,
        rate: 16_000,
        data: &data,
        extensible: false,
        extra_before_fmt: false,
    });
    let file = TempFile::new("wav", &wav);
    let mut normalized = NormalizedAudioFile::open(file.path()).unwrap();
    assert_eq!(
        normalized.next_chunk(&|| true).err(),
        Some(ImportError::Cancelled)
    );
    assert_eq!(normalized.progress().input_frames_processed, 0);
    assert_eq!(normalized.progress().fraction(), 0.0);

    let cancelled = Cell::new(false);
    let first = normalized.next_chunk(&|| cancelled.get()).unwrap().unwrap();
    assert!(!first.audio_complete);
    assert_eq!(
        normalized.next_chunk(&|| true).err(),
        Some(ImportError::Cancelled)
    );
    let mut samples: usize = first.frames.iter().map(|frame| frame.len).sum();
    let mut chunks = 1;
    while let Some(chunk) = normalized.next_chunk(&|| cancelled.get()).unwrap() {
        samples += chunk.frames.iter().map(|frame| frame.len).sum::<usize>();
        chunks += 1;
        if chunk.audio_complete {
            break;
        }
    }
    assert!(chunks > 1);
    assert_eq!(samples, 16_000);
    assert_eq!(normalized.info().total_input_frames, 16_000);
    // Trait implementation reports the same totals.
    let source: &dyn ImportAudioSource = &normalized;
    assert_eq!(source.info().total_input_frames, 16_000);
}
