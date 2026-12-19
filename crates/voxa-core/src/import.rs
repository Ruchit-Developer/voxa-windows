//! Portable audio-file import workflow.
//!
//! [`ImportWorkflow`] decodes an injected [`ImportAudioSource`] in bounded
//! normalized chunks, sends canonical PCM to an injected [`ImportBackend`]
//! without opening a microphone and reports progress, partial previews and a
//! terminal transcript. Cancellation is checked between every bounded step and
//! cancels the backend request, and malformed input never starts a worker
//! request once decoding fails.
//!
//! Platform and service adapters supply the concrete file decoder
//! (`voxa_audio::import::NormalizedAudioFile`) and speech client
//! (`voxa_speech_client::import::SpeechImportBackend`). Transcript text is
//! only returned in [`ImportedTranscript`] or exported on explicit request;
//! `Debug` output redacts text and previews.

use crate::{Frame, ModelSelection};
use std::{fmt, fs, path::Path, time::Duration};

/// Maximum canonical PCM samples sent in one backend audio write. Larger
/// source chunks are split into ordered writes of this size.
pub const IMPORT_AUDIO_CHUNK_SAMPLES: usize = 16_384;

/// Monotonic identifier for one import attempt. IDs are never reused within
/// one [`ImportWorkflow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImportId(u64);

impl ImportId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Requested model and recognition options for an imported recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportRequest {
    pub model: ModelSelection,
    /// Optional language hint (`None` means automatic detection).
    pub language: Option<String>,
    /// Ask a streaming model for display-only provisional previews.
    pub live_preview: bool,
}

/// Totals for one decoded source, used to report bounded progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportAudioInfo {
    pub total_input_frames: u64,
    pub total_input_bytes: u64,
    pub duration: Duration,
}

/// One bounded normalized chunk produced by an [`ImportAudioSource`].
pub struct ImportAudioChunk {
    /// Canonical mono 16 kHz signed 16-bit frames.
    pub frames: Vec<Frame>,
    pub input_bytes_read: u64,
    pub input_frames_processed: u64,
    pub output_samples: u64,
    pub processed_duration: Duration,
    pub clipped_samples: u64,
    /// True when this chunk contains the final decoded input, including the
    /// normalizer's flushed partial frame.
    pub audio_complete: bool,
}

/// Progress snapshot after one normalized chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportProgress {
    pub input_bytes_read: u64,
    pub total_input_bytes: u64,
    pub input_frames_processed: u64,
    pub total_input_frames: u64,
    pub output_samples: u64,
    pub processed_duration: Duration,
    pub total_duration: Duration,
    pub clipped_samples: u64,
    pub audio_complete: bool,
}

impl ImportProgress {
    /// Fraction of input audio processed in `0.0..=1.0`.
    pub fn fraction(&self) -> f64 {
        if self.audio_complete {
            return 1.0;
        }
        if self.total_input_frames > 0 {
            (self.input_frames_processed as f64 / self.total_input_frames as f64).clamp(0.0, 1.0)
        } else if self.total_input_bytes > 0 {
            (self.input_bytes_read as f64 / self.total_input_bytes as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Safe backend failure categories. No variant contains paths, audio or text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportBackendError {
    Unavailable,
    Disconnected,
    Timeout,
    Rejected,
    Cancelled,
}

/// Typed import failure. No variant contains transcript text, paths or
/// free-form platform messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportError {
    Cancelled,
    MalformedInput,
    UnsupportedFormat,
    Io,
    Backend(ImportBackendError),
    /// The monotonic import identifier counter was exhausted.
    Exhausted,
}

impl fmt::Display for ImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("audio import was cancelled"),
            Self::MalformedInput => formatter.write_str("audio file is malformed"),
            Self::UnsupportedFormat => formatter.write_str("audio file format is unsupported"),
            Self::Io => formatter.write_str("audio file could not be read or written"),
            Self::Backend(error) => write!(formatter, "transcription backend failed: {error:?}"),
            Self::Exhausted => formatter.write_str("import identifiers are exhausted"),
        }
    }
}

impl std::error::Error for ImportError {}

/// Streaming normalized audio source. `voxa-audio` implements this for local
/// files; tests can supply deterministic mocks without touching the filesystem.
pub trait ImportAudioSource {
    fn info(&self) -> ImportAudioInfo;
    /// Return the next bounded normalized chunk, or `Ok(None)` after the final
    /// chunk. Check `cancelled` before doing expensive work.
    fn next_chunk(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<ImportAudioChunk>, ImportError>;
}

/// Request passed to an [`ImportBackend`] when starting one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportBackendRequest {
    pub import: ImportId,
    pub model: ModelSelection,
    pub language: Option<String>,
    pub live_preview: bool,
}

/// Backend event forwarded to the workflow.
///
/// `Debug` output redacts transcript and preview text.
#[derive(Clone, PartialEq, Eq)]
pub enum ImportBackendEvent {
    Partial {
        sequence: u64,
        text: String,
    },
    Final {
        text: String,
        language: Option<String>,
        finalization: Duration,
    },
}

impl fmt::Debug for ImportBackendEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Partial { sequence, .. } => formatter
                .debug_struct("Partial")
                .field("sequence", sequence)
                .field("text", &"<redacted>")
                .finish(),
            Self::Final {
                language,
                finalization,
                ..
            } => formatter
                .debug_struct("Final")
                .field("text", &"<redacted>")
                .field("language", language)
                .field("finalization", finalization)
                .finish(),
        }
    }
}

/// Service boundary for streaming normalized audio to a speech worker.
///
/// The concrete speech client adapter implements this without adding a worker
/// dependency to the application core. `next_event` may block until an event
/// arrives but must check `cancelled` between bounded waits and send
/// cooperative cancellation before returning [`ImportBackendError::Cancelled`].
pub trait ImportBackend {
    fn begin_audio(&mut self, request: ImportBackendRequest) -> Result<(), ImportBackendError>;
    fn send_audio(&mut self, import: ImportId, samples: &[i16]) -> Result<(), ImportBackendError>;
    fn end_audio(&mut self, import: ImportId) -> Result<(), ImportBackendError>;
    fn next_event(
        &mut self,
        import: ImportId,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ImportBackendEvent, ImportBackendError>;
    fn cancel_audio(&mut self, import: ImportId);
}

/// Observable nonterminal import updates.
///
/// `Debug` output redacts provisional preview text.
#[derive(Clone, PartialEq, Eq)]
pub enum ImportEvent {
    Started {
        import: ImportId,
        info: ImportAudioInfo,
    },
    Progress {
        import: ImportId,
        progress: ImportProgress,
    },
    Preview {
        import: ImportId,
        sequence: u64,
        text: String,
    },
    Finalizing {
        import: ImportId,
        progress: ImportProgress,
    },
}

impl fmt::Debug for ImportEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started { import, info } => formatter
                .debug_struct("Started")
                .field("import", import)
                .field("info", info)
                .finish(),
            Self::Progress { import, progress } => formatter
                .debug_struct("Progress")
                .field("import", import)
                .field("progress", progress)
                .finish(),
            Self::Preview {
                import, sequence, ..
            } => formatter
                .debug_struct("Preview")
                .field("import", import)
                .field("sequence", sequence)
                .field("text", &"<redacted>")
                .finish(),
            Self::Finalizing { import, progress } => formatter
                .debug_struct("Finalizing")
                .field("import", import)
                .field("progress", progress)
                .finish(),
        }
    }
}

/// Final transcript and metadata returned by an import.
///
/// `Debug` output redacts the transcript text.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportedTranscript {
    pub import: ImportId,
    pub text: String,
    pub language: Option<String>,
    pub audio_info: ImportAudioInfo,
    pub progress: ImportProgress,
    pub finalization: Duration,
}

impl fmt::Debug for ImportedTranscript {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ImportedTranscript")
            .field("import", &self.import)
            .field("text", &"<redacted>")
            .field("language", &self.language)
            .field("audio_info", &self.audio_info)
            .field("progress", &self.progress)
            .field("finalization", &self.finalization)
            .finish()
    }
}

/// Explicit transcript export format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptExportFormat {
    /// Exact final transcript text without extra decoration.
    PlainText,
    /// Structured JSON with escaped transcript text and safe metadata.
    Json,
}

impl ImportedTranscript {
    /// Format the transcript for explicit user export or copy.
    pub fn export(&self, format: TranscriptExportFormat) -> String {
        match format {
            TranscriptExportFormat::PlainText => self.text.clone(),
            TranscriptExportFormat::Json => {
                let language = match &self.language {
                    Some(language) => format!("\"{}\"", json_escape(language)),
                    None => "null".to_owned(),
                };
                format!(
                    concat!(
                        "{{\"text\":\"{}\",\"language\":{},\"audio_duration_ms\":{},",
                        "\"finalization_ms\":{},\"input_frames\":{},\"output_samples\":{},",
                        "\"clipped_samples\":{}}}"
                    ),
                    json_escape(&self.text),
                    language,
                    self.audio_info.duration.as_millis(),
                    self.finalization.as_millis(),
                    self.audio_info.total_input_frames,
                    self.progress.output_samples,
                    self.progress.clipped_samples,
                )
            }
        }
    }

    /// Write the explicit export to `path`. Imported audio and transcripts are
    /// never written automatically.
    pub fn save(&self, path: &Path, format: TranscriptExportFormat) -> Result<(), ImportError> {
        fs::write(path, self.export(format)).map_err(|_| ImportError::Io)
    }
}

fn json_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '\u{08}' => escaped.push_str("\\b"),
            '\u{0c}' => escaped.push_str("\\f"),
            control if control.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(escaped, "\\u{:04x}", control as u32);
            }
            other => escaped.push(other),
        }
    }
    escaped
}

/// Owns monotonic import identifiers and drives the decode/send/receive flow.
#[derive(Debug, Default)]
pub struct ImportWorkflow {
    next_id: u64,
}

impl ImportWorkflow {
    pub fn new() -> Self {
        Self::default()
    }

    /// Transcribe one source through `backend`, reporting bounded progress and
    /// display-only previews through `observer`.
    ///
    /// The source is decoded lazily: a malformed file that fails while opening
    /// or reading never sends audio to the backend, and a failure after
    /// `begin_audio` sends cooperative cancellation. Cancellation checked before
    /// a step or reported by the backend clears the attempt and returns
    /// [`ImportError::Cancelled`].
    pub fn import<S: ImportAudioSource + ?Sized, B: ImportBackend + ?Sized>(
        &mut self,
        source: &mut S,
        backend: &mut B,
        request: ImportRequest,
        cancelled: &dyn Fn() -> bool,
        observer: &mut dyn FnMut(ImportEvent),
    ) -> Result<ImportedTranscript, ImportError> {
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let next_id = self.next_id.checked_add(1).ok_or(ImportError::Exhausted)?;
        self.next_id = next_id;
        let import = ImportId(next_id);
        let info = source.info();
        if info.total_input_frames == 0 || info.total_input_bytes == 0 || info.duration.is_zero() {
            return Err(ImportError::MalformedInput);
        }
        observer(ImportEvent::Started { import, info });
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let backend_request = ImportBackendRequest {
            import,
            model: request.model,
            language: request.language,
            live_preview: request.live_preview,
        };
        backend
            .begin_audio(backend_request)
            .map_err(ImportError::Backend)?;
        if cancelled() {
            backend.cancel_audio(import);
            return Err(ImportError::Cancelled);
        }
        let result = self.drive(import, info, source, backend, cancelled, observer);
        if result.is_err() {
            backend.cancel_audio(import);
        }
        result
    }

    fn drive<S: ImportAudioSource + ?Sized, B: ImportBackend + ?Sized>(
        &mut self,
        import: ImportId,
        info: ImportAudioInfo,
        source: &mut S,
        backend: &mut B,
        cancelled: &dyn Fn() -> bool,
        observer: &mut dyn FnMut(ImportEvent),
    ) -> Result<ImportedTranscript, ImportError> {
        let mut last_progress = ImportProgress {
            total_input_bytes: info.total_input_bytes,
            total_input_frames: info.total_input_frames,
            total_duration: info.duration,
            ..ImportProgress::default()
        };
        loop {
            if cancelled() {
                return Err(ImportError::Cancelled);
            }
            let Some(chunk) = source.next_chunk(cancelled)? else {
                break;
            };
            let progress = ImportProgress {
                input_bytes_read: chunk.input_bytes_read,
                total_input_bytes: info.total_input_bytes,
                input_frames_processed: chunk.input_frames_processed,
                total_input_frames: info.total_input_frames,
                output_samples: chunk.output_samples,
                processed_duration: chunk.processed_duration,
                total_duration: info.duration,
                clipped_samples: chunk.clipped_samples,
                audio_complete: chunk.audio_complete,
            };
            let mut samples =
                Vec::with_capacity(chunk.frames.iter().map(|frame| frame.len).sum::<usize>());
            for frame in &chunk.frames {
                samples.extend_from_slice(&frame.data[..frame.len]);
            }
            for part in samples.chunks(IMPORT_AUDIO_CHUNK_SAMPLES) {
                if cancelled() {
                    return Err(ImportError::Cancelled);
                }
                backend
                    .send_audio(import, part)
                    .map_err(ImportError::Backend)?;
            }
            observer(ImportEvent::Progress { import, progress });
            last_progress = progress;
        }
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        last_progress.audio_complete = true;
        observer(ImportEvent::Finalizing {
            import,
            progress: last_progress,
        });
        backend.end_audio(import).map_err(ImportError::Backend)?;
        loop {
            if cancelled() {
                return Err(ImportError::Cancelled);
            }
            let event = backend.next_event(import, cancelled).map_err(|error| {
                if error == ImportBackendError::Cancelled {
                    ImportError::Cancelled
                } else {
                    ImportError::Backend(error)
                }
            })?;
            match event {
                ImportBackendEvent::Partial { sequence, text } => {
                    observer(ImportEvent::Preview {
                        import,
                        sequence,
                        text,
                    });
                }
                ImportBackendEvent::Final {
                    text,
                    language,
                    finalization,
                } => {
                    return Ok(ImportedTranscript {
                        import,
                        text,
                        language,
                        audio_info: info,
                        progress: last_progress,
                        finalization,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escape_handles_quotes_controls_and_unicode() {
        assert_eq!(
            json_escape("a \"b\" \\ c\n\t\u{0001}é"),
            "a \\\"b\\\" \\\\ c\\n\\t\\u0001é"
        );
    }
}
