//! Local audio-file decoding and normalization for import.
//!
//! [`NormalizedAudioFile`] decodes uncompressed PCM WAV/AIFF/AIFC files in
//! bounded blocks, normalizes them through [`PcmNormalizer`] into canonical
//! mono 16 kHz signed 16-bit PCM and exposes the result as an
//! [`ImportAudioSource`] for the portable import workflow. No microphone is
//! opened and files are never fully buffered in memory.
//!
//! Supported containers and encodings:
//!
//! - RIFF/WAVE PCM 8-bit unsigned, 16/24/32-bit signed little-endian, IEEE
//!   float 32-bit and 64-bit, including `WAVE_FORMAT_EXTENSIBLE`.
//! - AIFF and AIFF-C uncompressed PCM (`NONE`/`twos` big-endian, `sowt`
//!   little-endian, 8/16/24/32-bit signed) and `fl32`/`FL32` 32-bit float.
//!
//! Malformed headers, truncated data, inconsistent block alignment and
//! unsupported encodings fail with typed [`ImportError`] values that contain no
//! paths or audio. Compressed formats such as M4A, MP3 and FLAC are reported
//! as [`ImportError::UnsupportedFormat`] until a native decoder adapter is
//! wired in.

use crate::{PcmFormat, PcmNormalizer, SampleFormat};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};
use voxa_core::import::{
    ImportAudioChunk, ImportAudioInfo, ImportAudioSource, ImportError, ImportProgress,
};

/// Input frames decoded per bounded source chunk.
const READ_FRAMES: usize = 4096;
const MAX_CHUNK_PREFIX: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    LittleEndian,
    BigEndian,
    WavUnsigned8,
    AiffSigned8,
    Float64LittleEndian,
}

#[derive(Clone, Copy, Debug)]
struct SampleLayout {
    encoding: Encoding,
    input_sample_width: usize,
    output_format: PcmFormat,
}

impl SampleLayout {
    fn input_frame_bytes(self, channels: u16) -> usize {
        self.input_sample_width * usize::from(channels)
    }
}

struct AudioFileReader {
    file: BufReader<File>,
    layout: SampleLayout,
    input_frame_bytes: usize,
    total_frames: u64,
    frames_read: u64,
    scratch: Vec<u8>,
}

impl AudioFileReader {
    fn open(path: &Path) -> Result<Self, ImportError> {
        let file = File::open(path).map_err(|_| ImportError::Io)?;
        let file_len = file.metadata().map_err(|_| ImportError::Io)?.len();
        let mut reader = BufReader::new(file);
        let mut header = [0u8; 12];
        if reader.read_exact(&mut header).is_err() {
            return Err(ImportError::MalformedInput);
        }
        match (&header[0..4], &header[8..12]) {
            (b"RIFF", b"WAVE") => Self::parse_wav(reader, file_len),
            (b"RIFF", _) => Err(ImportError::UnsupportedFormat),
            (b"FORM", b"AIFF" | b"AIFC") => Self::parse_aiff(reader, file_len, &header[8..12]),
            (b"FORM", _) => Err(ImportError::UnsupportedFormat),
            _ => {
                if has_audio_extension(path) {
                    Err(ImportError::MalformedInput)
                } else {
                    Err(ImportError::UnsupportedFormat)
                }
            }
        }
    }

    fn parse_wav(mut reader: BufReader<File>, file_len: u64) -> Result<Self, ImportError> {
        let mut format: Option<PcmFormat> = None;
        let mut encoding: Option<Encoding> = None;
        let mut input_sample_width: Option<usize> = None;
        let mut data: Option<(u64, u32)> = None;
        let mut offset = 12u64;
        while offset < file_len {
            if offset.checked_add(8).is_none_or(|end| end > file_len) {
                return Err(ImportError::MalformedInput);
            }
            reader
                .seek(SeekFrom::Start(offset))
                .map_err(|_| ImportError::Io)?;
            let mut chunk = [0u8; 8];
            reader
                .read_exact(&mut chunk)
                .map_err(|_| ImportError::MalformedInput)?;
            let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            let body = offset + 8;
            let end = body
                .checked_add(u64::from(size))
                .ok_or(ImportError::MalformedInput)?;
            if end > file_len {
                return Err(ImportError::MalformedInput);
            }
            if &chunk[0..4] == b"fmt " {
                if format.is_none() {
                    let take = usize::try_from(size)
                        .unwrap_or(usize::MAX)
                        .min(MAX_CHUNK_PREFIX);
                    let mut bytes = vec![0u8; take];
                    reader
                        .read_exact(&mut bytes)
                        .map_err(|_| ImportError::MalformedInput)?;
                    let parsed = parse_wav_format(&bytes, size)?;
                    format = Some(parsed.0);
                    encoding = Some(parsed.1);
                    input_sample_width = Some(parsed.2);
                }
            } else if &chunk[0..4] == b"data" && data.is_none() {
                data = Some((body, size));
            }
            let padded = u64::from(size) + u64::from(size & 1);
            let next = body
                .checked_add(padded)
                .ok_or(ImportError::MalformedInput)?;
            offset = if next <= file_len { next } else { end };
        }
        let format = format.ok_or(ImportError::MalformedInput)?;
        let encoding = encoding.ok_or(ImportError::MalformedInput)?;
        let input_sample_width = input_sample_width.ok_or(ImportError::MalformedInput)?;
        let (data_offset, data_len) = data.ok_or(ImportError::MalformedInput)?;
        let input_block_align = input_sample_width * usize::from(format.channels);
        let data_len = usize::try_from(data_len).map_err(|_| ImportError::MalformedInput)?;
        if data_len == 0 || data_len % input_block_align != 0 {
            return Err(ImportError::MalformedInput);
        }
        let frames = (data_len / input_block_align) as u64;
        if frames == 0 {
            return Err(ImportError::MalformedInput);
        }
        reader
            .seek(SeekFrom::Start(data_offset))
            .map_err(|_| ImportError::Io)?;
        Ok(Self::new(
            reader,
            SampleLayout {
                encoding,
                input_sample_width,
                output_format: format,
            },
            frames,
        ))
    }

    fn parse_aiff(
        mut reader: BufReader<File>,
        file_len: u64,
        form_type: &[u8],
    ) -> Result<Self, ImportError> {
        let aifc = form_type == b"AIFC";
        let mut comm: Option<(u16, u32, u16, f64, [u8; 4])> = None;
        let mut ssnd: Option<(u64, u64)> = None;
        let mut offset = 12u64;
        while offset < file_len {
            if offset.checked_add(8).is_none_or(|end| end > file_len) {
                return Err(ImportError::MalformedInput);
            }
            reader
                .seek(SeekFrom::Start(offset))
                .map_err(|_| ImportError::Io)?;
            let mut chunk = [0u8; 8];
            reader
                .read_exact(&mut chunk)
                .map_err(|_| ImportError::MalformedInput)?;
            let size = u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            let body = offset + 8;
            let end = body
                .checked_add(u64::from(size))
                .ok_or(ImportError::MalformedInput)?;
            if end > file_len {
                return Err(ImportError::MalformedInput);
            }
            if &chunk[0..4] == b"COMM" && comm.is_none() {
                let minimum = if aifc { 22 } else { 18 };
                if size < minimum {
                    return Err(ImportError::MalformedInput);
                }
                let take = usize::try_from(size)
                    .unwrap_or(usize::MAX)
                    .min(MAX_CHUNK_PREFIX);
                let mut bytes = vec![0u8; take];
                reader
                    .read_exact(&mut bytes)
                    .map_err(|_| ImportError::MalformedInput)?;
                let channels = u16::from_be_bytes([bytes[0], bytes[1]]);
                let frames = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
                let sample_size = u16::from_be_bytes([bytes[6], bytes[7]]);
                let sample_rate = read_extended80(&bytes[8..18])?;
                let compression = if aifc {
                    [bytes[18], bytes[19], bytes[20], bytes[21]]
                } else {
                    *b"NONE"
                };
                comm = Some((channels, frames, sample_size, sample_rate, compression));
            } else if &chunk[0..4] == b"SSND" && ssnd.is_none() {
                if size < 8 {
                    return Err(ImportError::MalformedInput);
                }
                reader
                    .seek(SeekFrom::Start(body))
                    .map_err(|_| ImportError::Io)?;
                let mut prefix = [0u8; 8];
                reader
                    .read_exact(&mut prefix)
                    .map_err(|_| ImportError::MalformedInput)?;
                let data_offset = u32::from_be_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]);
                let data_start = body + 8 + u64::from(data_offset);
                if data_start > end {
                    return Err(ImportError::MalformedInput);
                }
                ssnd = Some((data_start, end - data_start));
            }
            let padded = u64::from(size) + u64::from(size & 1);
            let next = body
                .checked_add(padded)
                .ok_or(ImportError::MalformedInput)?;
            offset = if next <= file_len { next } else { end };
        }
        let (channels, frames, sample_size, sample_rate, compression) =
            comm.ok_or(ImportError::MalformedInput)?;
        let (data_start, data_len) = ssnd.ok_or(ImportError::MalformedInput)?;
        if channels == 0 || frames == 0 || sample_size == 0 {
            return Err(ImportError::MalformedInput);
        }
        if !sample_rate.is_finite()
            || sample_rate <= 0.0
            || sample_rate.fract().abs() > 1.0e-6
            || sample_rate > f64::from(u32::MAX)
        {
            return Err(ImportError::UnsupportedFormat);
        }
        let sample_rate = sample_rate.round() as u32;
        let (encoding, sample_format, input_sample_width) = match compression {
            [b'N', b'O', b'N', b'E'] | [b't', b'w', b'o', b's'] => {
                if sample_size == 8 {
                    (Encoding::AiffSigned8, SampleFormat::Signed16, 1)
                } else {
                    let (format, width) = integer_sample_format(sample_size)?;
                    (Encoding::BigEndian, format, width)
                }
            }
            [b's', b'o', b'w', b't'] => {
                if sample_size == 8 {
                    (Encoding::AiffSigned8, SampleFormat::Signed16, 1)
                } else {
                    let (format, width) = integer_sample_format(sample_size)?;
                    (Encoding::LittleEndian, format, width)
                }
            }
            [b'f', b'l', b'3', b'2'] | [b'F', b'L', b'3', b'2'] => {
                if sample_size != 32 {
                    return Err(ImportError::UnsupportedFormat);
                }
                (Encoding::BigEndian, SampleFormat::Float32, 4)
            }
            _ => return Err(ImportError::UnsupportedFormat),
        };
        let output_format = PcmFormat::new(sample_rate, channels, sample_format);
        output_format
            .validate()
            .map_err(|_| ImportError::UnsupportedFormat)?;
        let input_block_align = (input_sample_width * usize::from(channels)) as u64;
        let expected = u64::from(frames)
            .checked_mul(input_block_align)
            .ok_or(ImportError::MalformedInput)?;
        if expected > data_len {
            return Err(ImportError::MalformedInput);
        }
        reader
            .seek(SeekFrom::Start(data_start))
            .map_err(|_| ImportError::Io)?;
        Ok(Self::new(
            reader,
            SampleLayout {
                encoding,
                input_sample_width,
                output_format,
            },
            u64::from(frames),
        ))
    }

    fn new(file: BufReader<File>, layout: SampleLayout, total_frames: u64) -> Self {
        let channels = layout.output_format.channels;
        Self {
            file,
            layout,
            input_frame_bytes: layout.input_frame_bytes(channels),
            total_frames,
            frames_read: 0,
            scratch: Vec::new(),
        }
    }

    fn format(&self) -> PcmFormat {
        self.layout.output_format
    }

    fn total_frames(&self) -> u64 {
        self.total_frames
    }

    fn frames_read(&self) -> u64 {
        self.frames_read
    }

    fn input_frame_bytes(&self) -> usize {
        self.input_frame_bytes
    }

    fn total_input_bytes(&self) -> u64 {
        self.total_frames
            .saturating_mul(self.input_frame_bytes as u64)
    }

    fn read_into(&mut self, max_frames: usize, out: &mut Vec<u8>) -> Result<usize, ImportError> {
        out.clear();
        let remaining = self.total_frames - self.frames_read;
        let frames = (max_frames as u64).min(remaining) as usize;
        if frames == 0 {
            return Ok(0);
        }
        let raw_len = frames
            .checked_mul(self.input_frame_bytes)
            .ok_or(ImportError::MalformedInput)?;
        self.scratch.resize(raw_len, 0);
        match self.file.read_exact(&mut self.scratch[..raw_len]) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(ImportError::MalformedInput);
            }
            Err(_) => return Err(ImportError::Io),
        }
        transform_samples(
            self.layout.encoding,
            self.layout.input_sample_width,
            &self.scratch[..raw_len],
            out,
        )?;
        self.frames_read += frames as u64;
        Ok(frames)
    }
}

fn has_audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["wav", "wave", "aif", "aiff", "aifc"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

fn parse_wav_format(
    bytes: &[u8],
    declared_size: u32,
) -> Result<(PcmFormat, Encoding, usize), ImportError> {
    if declared_size < 16 || bytes.len() < 16 {
        return Err(ImportError::MalformedInput);
    }
    let mut format_tag = u16::from_le_bytes([bytes[0], bytes[1]]);
    let channels = u16::from_le_bytes([bytes[2], bytes[3]]);
    let sample_rate = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let _byte_rate = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let block_align = u16::from_le_bytes([bytes[12], bytes[13]]);
    let bits = u16::from_le_bytes([bytes[14], bytes[15]]);
    if channels == 0 || sample_rate == 0 || block_align == 0 {
        return Err(ImportError::MalformedInput);
    }
    if format_tag == 0xFFFE {
        if declared_size < 40 || bytes.len() < 40 {
            return Err(ImportError::MalformedInput);
        }
        let valid_bits = u16::from_le_bytes([bytes[18], bytes[19]]);
        if valid_bits != 0 && valid_bits != bits {
            return Err(ImportError::UnsupportedFormat);
        }
        format_tag = u16::from_le_bytes([bytes[24], bytes[25]]);
    }
    let (sample_format, encoding, input_width) = match format_tag {
        1 => match bits {
            8 => (SampleFormat::Signed16, Encoding::WavUnsigned8, 1),
            16 => (SampleFormat::Signed16, Encoding::LittleEndian, 2),
            24 => (SampleFormat::Signed24, Encoding::LittleEndian, 3),
            32 => (SampleFormat::Signed32, Encoding::LittleEndian, 4),
            _ => return Err(ImportError::UnsupportedFormat),
        },
        3 => match bits {
            32 => (SampleFormat::Float32, Encoding::LittleEndian, 4),
            64 => (SampleFormat::Float32, Encoding::Float64LittleEndian, 8),
            _ => return Err(ImportError::UnsupportedFormat),
        },
        _ => return Err(ImportError::UnsupportedFormat),
    };
    if usize::from(block_align) != usize::from(channels) * input_width {
        return Err(ImportError::MalformedInput);
    }
    let format = PcmFormat::new(sample_rate, channels, sample_format);
    format
        .validate()
        .map_err(|_| ImportError::UnsupportedFormat)?;
    Ok((format, encoding, input_width))
}

fn integer_sample_format(sample_size: u16) -> Result<(SampleFormat, usize), ImportError> {
    match sample_size {
        8 => Ok((SampleFormat::Signed16, 1)),
        16 => Ok((SampleFormat::Signed16, 2)),
        24 => Ok((SampleFormat::Signed24, 3)),
        32 => Ok((SampleFormat::Signed32, 4)),
        _ => Err(ImportError::UnsupportedFormat),
    }
}

fn read_extended80(bytes: &[u8]) -> Result<f64, ImportError> {
    if bytes.len() < 10 {
        return Err(ImportError::MalformedInput);
    }
    let negative = bytes[0] & 0x80 != 0;
    let exponent = (i32::from(bytes[0] & 0x7f) << 8) | i32::from(bytes[1]);
    let mantissa = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);
    if exponent == 0 && mantissa == 0 {
        return Ok(0.0);
    }
    if exponent == 0x7fff {
        return Err(ImportError::UnsupportedFormat);
    }
    let value = (mantissa as f64) * 2f64.powi(exponent - 16_383 - 63);
    Ok(if negative { -value } else { value })
}

fn transform_samples(
    encoding: Encoding,
    input_sample_width: usize,
    raw: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), ImportError> {
    match encoding {
        Encoding::WavUnsigned8 | Encoding::AiffSigned8 => {
            out.reserve(raw.len() * 2);
        }
        _ => out.reserve(raw.len()),
    }
    for sample in raw.chunks_exact(input_sample_width) {
        match encoding {
            Encoding::LittleEndian => out.extend_from_slice(sample),
            Encoding::BigEndian => out.extend(sample.iter().rev()),
            Encoding::WavUnsigned8 => {
                let signed = (i16::from(sample[0]) - 128) << 8;
                out.extend_from_slice(&signed.to_le_bytes());
            }
            Encoding::AiffSigned8 => {
                let signed = ((sample[0] as i8) as i16) << 8;
                out.extend_from_slice(&signed.to_le_bytes());
            }
            Encoding::Float64LittleEndian => {
                let value = f64::from_le_bytes([
                    sample[0], sample[1], sample[2], sample[3], sample[4], sample[5], sample[6],
                    sample[7],
                ]);
                out.extend_from_slice(&(value as f32).to_le_bytes());
            }
        }
    }
    Ok(())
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

/// Streaming normalized audio source for one local file.
pub struct NormalizedAudioFile {
    reader: AudioFileReader,
    normalizer: PcmNormalizer,
    info: ImportAudioInfo,
    finished: bool,
    buffer: Vec<u8>,
}

impl NormalizedAudioFile {
    /// Open and validate a supported local audio file. Decoding itself is
    /// incremental through [`Self::next_chunk`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ImportError> {
        let reader = AudioFileReader::open(path.as_ref())?;
        let format = reader.format();
        let normalizer = PcmNormalizer::new(format).map_err(|_| ImportError::UnsupportedFormat)?;
        let total_frames = reader.total_frames();
        let total_bytes = reader.total_input_bytes();
        let duration = duration_from_samples(total_frames, format.sample_rate_hz);
        Ok(Self {
            info: ImportAudioInfo {
                total_input_frames: total_frames,
                total_input_bytes: total_bytes,
                duration,
            },
            reader,
            normalizer,
            finished: false,
            buffer: Vec::new(),
        })
    }

    /// Input format accepted by the normalizer after container conversion.
    pub fn input_format(&self) -> PcmFormat {
        self.reader.format()
    }

    /// Totals for progress calculation.
    pub fn info(&self) -> ImportAudioInfo {
        self.info
    }

    /// Current progress without decoding another chunk.
    pub fn progress(&self) -> ImportProgress {
        let report = self.normalizer.report();
        let frames = self.reader.frames_read();
        ImportProgress {
            input_bytes_read: frames.saturating_mul(self.reader.input_frame_bytes() as u64),
            total_input_bytes: self.info.total_input_bytes,
            input_frames_processed: frames,
            total_input_frames: self.info.total_input_frames,
            output_samples: report.output_samples,
            processed_duration: report.output_duration(),
            total_duration: self.info.duration,
            clipped_samples: report.clipped_samples,
            audio_complete: self.finished,
        }
    }

    /// Decode and normalize the next bounded block, reporting cancellation
    /// before reading. The final chunk includes the normalizer flush and has
    /// `audio_complete` set.
    pub fn next_chunk(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<ImportAudioChunk>, ImportError> {
        if self.finished {
            return Ok(None);
        }
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let frames_read = self.reader.read_into(READ_FRAMES, &mut self.buffer)?;
        if frames_read == 0 {
            // The header declared at least one frame, so a zero read means the
            // underlying file changed or the reader is inconsistent.
            return Err(ImportError::MalformedInput);
        }
        let mut frames = self.normalizer.push_bytes(&self.buffer);
        let complete = self.reader.frames_read() == self.reader.total_frames();
        if complete {
            frames.extend(self.normalizer.finish());
            self.finished = true;
        }
        let report = self.normalizer.report();
        let frames_processed = self.reader.frames_read();
        if complete && report.output_samples == 0 {
            return Err(ImportError::MalformedInput);
        }
        Ok(Some(ImportAudioChunk {
            frames,
            input_bytes_read: frames_processed
                .saturating_mul(self.reader.input_frame_bytes() as u64),
            input_frames_processed: frames_processed,
            output_samples: report.output_samples,
            processed_duration: report.output_duration(),
            clipped_samples: report.clipped_samples,
            audio_complete: complete,
        }))
    }
}

impl ImportAudioSource for NormalizedAudioFile {
    fn info(&self) -> ImportAudioInfo {
        self.info
    }

    fn next_chunk(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<ImportAudioChunk>, ImportError> {
        NormalizedAudioFile::next_chunk(self, cancelled)
    }
}
