//! Worker-side speech engine boundary.
//!
//! This crate deliberately has no dependencies and knows nothing about the
//! wire protocol, pipes, models on disk or the desktop application. The worker
//! binary translates protocol commands into these engine calls and translates
//! engine results back into protocol events. A real inference backend will
//! replace [`MockEngine`] behind the same small contract.

#![forbid(unsafe_code)]

/// Model choices understood by the engine boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineModel {
    ParakeetUnifiedEnglish,
    WhisperBase,
    WhisperSmall,
    Custom,
}

/// One transcription attempt handed to the engine after `begin_audio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptionRequest {
    pub model: EngineModel,
    /// Preview capability requested by the client. Batch-only models may
    /// reject this later; the deterministic mock accepts it for every model.
    pub live_preview: bool,
}

/// Deterministic result returned when the stream ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcription {
    pub text: String,
    pub duration_ms: u64,
    pub finalization_ms: u64,
}

/// Typed engine failures. These carry no paths, audio, transcript text or
/// native error strings so the worker can map them to protocol errors without
/// leaking private data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineError {
    ModelUnavailable,
    NotReady,
    TranscriptionFailed,
    Internal,
}

/// Minimal blocking engine contract used by the worker message loop.
///
/// Calls run on the worker thread, never on the desktop UI thread. The worker
/// validates protocol ordering and bounded chunk sizes before calling in.
pub trait SpeechEngine {
    fn load_model(&mut self, model: EngineModel) -> Result<(), EngineError>;
    fn unload_model(&mut self) -> Result<(), EngineError>;
    fn begin_transcription(&mut self, request: TranscriptionRequest) -> Result<(), EngineError>;
    fn push_audio(&mut self, samples: &[i16]) -> Result<(), EngineError>;
    fn finish_transcription(&mut self) -> Result<Transcription, EngineError>;
    fn cancel(&mut self);
}

/// Deterministic engine used until real inference is wired in.
///
/// It never opens a microphone, reads model files or accesses the network.
/// The mock transcript depends only on how many PCM samples were received, so
/// tests can assert exact output without fixtures or model downloads.
#[derive(Debug, Default)]
pub struct MockEngine {
    loaded: Option<EngineModel>,
    active: Option<Active>,
}

#[derive(Debug)]
struct Active {
    model: EngineModel,
    samples: u64,
}

/// Prefix of every non-empty mock transcript.
pub const MOCK_TRANSCRIPT_PREFIX: &str = "mock transcript";

impl MockEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn loaded_model(&self) -> Option<EngineModel> {
        self.loaded
    }

    pub fn active_samples(&self) -> Option<u64> {
        self.active.as_ref().map(|active| active.samples)
    }
}

impl SpeechEngine for MockEngine {
    fn load_model(&mut self, model: EngineModel) -> Result<(), EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        self.loaded = Some(model);
        Ok(())
    }

    fn unload_model(&mut self) -> Result<(), EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        self.loaded = None;
        Ok(())
    }

    fn begin_transcription(&mut self, request: TranscriptionRequest) -> Result<(), EngineError> {
        if self.active.is_some() || self.loaded != Some(request.model) {
            return Err(EngineError::NotReady);
        }
        self.active = Some(Active {
            model: request.model,
            samples: 0,
        });
        Ok(())
    }

    fn push_audio(&mut self, samples: &[i16]) -> Result<(), EngineError> {
        let active = self.active.as_mut().ok_or(EngineError::NotReady)?;
        active.samples = active.samples.saturating_add(samples.len() as u64);
        Ok(())
    }

    fn finish_transcription(&mut self) -> Result<Transcription, EngineError> {
        let active = self.active.take().ok_or(EngineError::NotReady)?;
        if self.loaded != Some(active.model) {
            return Err(EngineError::NotReady);
        }
        let text = if active.samples == 0 {
            String::new()
        } else {
            format!("{MOCK_TRANSCRIPT_PREFIX}: {} samples", active.samples)
        };
        Ok(Transcription {
            text,
            duration_ms: active.samples.saturating_mul(1_000) / 16_000,
            finalization_ms: 0,
        })
    }

    fn cancel(&mut self) {
        self.active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_is_deterministic_and_needs_no_model_files_or_microphone() {
        let run = || {
            let mut engine = MockEngine::new();
            engine
                .load_model(EngineModel::ParakeetUnifiedEnglish)
                .unwrap();
            engine
                .begin_transcription(TranscriptionRequest {
                    model: EngineModel::ParakeetUnifiedEnglish,
                    live_preview: true,
                })
                .unwrap();
            engine.push_audio(&[1; 160]).unwrap();
            engine.push_audio(&[2; 160]).unwrap();
            engine.finish_transcription().unwrap()
        };
        let first = run();
        assert_eq!(first, run());
        assert_eq!(first.text, "mock transcript: 320 samples");
        assert_eq!(first.duration_ms, 20);
        assert_eq!(first.finalization_ms, 0);
    }

    #[test]
    fn ordering_is_validated_and_cancel_discards_active_work() {
        let mut engine = MockEngine::new();
        let request = TranscriptionRequest {
            model: EngineModel::WhisperBase,
            live_preview: false,
        };
        assert_eq!(
            engine.begin_transcription(request),
            Err(EngineError::NotReady)
        );
        engine.load_model(EngineModel::WhisperBase).unwrap();
        assert_eq!(
            engine.begin_transcription(TranscriptionRequest {
                model: EngineModel::WhisperSmall,
                ..request
            }),
            Err(EngineError::NotReady)
        );
        engine.begin_transcription(request).unwrap();
        assert_eq!(
            engine.load_model(EngineModel::WhisperBase),
            Err(EngineError::NotReady)
        );
        engine.push_audio(&[0; 16]).unwrap();
        assert_eq!(engine.active_samples(), Some(16));
        engine.cancel();
        assert_eq!(engine.active_samples(), None);
        assert_eq!(engine.finish_transcription(), Err(EngineError::NotReady));
        assert_eq!(engine.loaded_model(), Some(EngineModel::WhisperBase));
        engine.unload_model().unwrap();
        assert_eq!(engine.loaded_model(), None);
    }

    #[test]
    fn empty_stream_finishes_with_empty_text() {
        let mut engine = MockEngine::new();
        engine.load_model(EngineModel::Custom).unwrap();
        engine
            .begin_transcription(TranscriptionRequest {
                model: EngineModel::Custom,
                live_preview: false,
            })
            .unwrap();
        assert_eq!(
            engine.finish_transcription().unwrap(),
            Transcription {
                text: String::new(),
                duration_ms: 0,
                finalization_ms: 0,
            }
        );
    }
}
