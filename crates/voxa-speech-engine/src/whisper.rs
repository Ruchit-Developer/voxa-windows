//! Real Whisper inference for the isolated speech worker.
//!
//! Models are read from local files only. Built-in Whisper variants resolve
//! inside the configured models directory; user-provided models use the
//! explicit local path supplied by the protocol. Missing, malformed or
//! incompatible files fail with a typed engine error and are never downloaded.
//! The engine buffers at most [`MAX_TRANSCRIPTION_SAMPLES`] samples for one
//! batch attempt and runs transcribe.cpp's blocking decoder on the worker
//! thread.

use std::{
    fmt,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::Instant,
};

use sha2::{Digest, Sha256};
use transcribe_cpp::{CancelToken, RunOptions, Session};

use crate::{
    BackendPreference, CHANNELS, ComputeBackend, EngineError, EngineKind, EngineLifecycle,
    EngineModel, LanguageHint, LanguageSupport, ModelCapabilities, ModelMetadata, Preview,
    SAMPLE_RATE_HZ, SpeechEngine, Transcription, TranscriptionRequest, native,
};

/// File name of the Whisper Base weights inside the configured models directory.
pub const WHISPER_BASE_FILE: &str = "ggml-base.bin";
/// File name of the Whisper Small weights inside the configured models directory.
pub const WHISPER_SMALL_FILE: &str = "ggml-small.bin";
/// Maximum PCM samples accepted for one batch attempt (ten minutes at 16 kHz).
pub const MAX_TRANSCRIPTION_SAMPLES: usize = 10 * 60 * SAMPLE_RATE_HZ as usize;

/// Whisper batch engine backed by local model files.
///
/// The engine never opens a microphone and never performs network access. A
/// load replaces any idle resident model only after resolving the local path.
/// While a transcription is active, load and unload are rejected; cancelling
/// discards buffered PCM while keeping the resident model ready for another
/// attempt.
pub struct WhisperEngine {
    models_dir: PathBuf,
    loaded: Option<LoadedModel>,
    active: Option<ActiveWhisper>,
    failed: bool,
    backend_preference: BackendPreference,
    active_backend: Option<ComputeBackend>,
}

struct LoadedModel {
    model: EngineModel,
    session: Session,
    languages: LanguageSupport,
}

struct ActiveWhisper {
    model: EngineModel,
    language: LanguageHint,
    samples: Vec<f32>,
}

impl fmt::Debug for WhisperEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Omit the models directory path from diagnostics.
        f.debug_struct("WhisperEngine")
            .field("lifecycle", &self.lifecycle())
            .field("active_backend", &self.active_backend)
            .finish_non_exhaustive()
    }
}

impl WhisperEngine {
    /// Create an engine resolving built-in Whisper files inside `models_dir`.
    pub fn new(models_dir: impl Into<PathBuf>) -> Self {
        Self {
            models_dir: models_dir.into(),
            loaded: None,
            active: None,
            failed: false,
            backend_preference: BackendPreference::Auto,
            active_backend: None,
        }
    }

    /// Select whether a validated GPU accelerator is preferred with CPU fallback
    /// or strict CPU inference is required.
    pub fn with_backend_preference(mut self, preference: BackendPreference) -> Self {
        self.backend_preference = preference;
        self
    }

    /// Configured directory for built-in model files.
    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    fn path_for(
        &self,
        model: EngineModel,
        local_path: Option<&Path>,
    ) -> Result<PathBuf, EngineError> {
        if self.models_dir.as_os_str().is_empty() && !matches!(model, EngineModel::Custom) {
            return Err(EngineError::ModelUnavailable);
        }
        match model {
            EngineModel::WhisperBase => Ok(self.models_dir.join(WHISPER_BASE_FILE)),
            EngineModel::WhisperSmall => Ok(self.models_dir.join(WHISPER_SMALL_FILE)),
            EngineModel::Custom => local_path
                .map(Path::to_path_buf)
                .ok_or(EngineError::ModelUnavailable),
            EngineModel::ParakeetUnifiedEnglish => Err(EngineError::UnsupportedModel),
        }
    }

    // Same pinned Whisper artifacts as the legacy desktop catalog in src/engine.rs.
    fn verify(model: EngineModel, path: &Path) -> Result<(), EngineError> {
        let info = path.metadata().map_err(|_| EngineError::ModelUnavailable)?;
        if !info.is_file() {
            return Err(EngineError::ModelUnavailable);
        }
        let (bytes, hash) = match model {
            EngineModel::WhisperBase => (
                147951465,
                "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
            ),
            EngineModel::WhisperSmall => (
                487601967,
                "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
            ),
            EngineModel::Custom => return Ok(()),
            EngineModel::ParakeetUnifiedEnglish => return Err(EngineError::UnsupportedModel),
        };
        if info.len() != bytes {
            return Err(EngineError::ModelUnavailable);
        }
        let mut file = File::open(path).map_err(|_| EngineError::ModelUnavailable)?;
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest).map_err(|_| EngineError::ModelUnavailable)?;
        if format!("{:x}", digest.finalize()) != hash {
            return Err(EngineError::ModelUnavailable);
        }
        Ok(())
    }

    fn open(
        kind: EngineModel,
        path: &Path,
        preference: BackendPreference,
    ) -> Result<(LoadedModel, ComputeBackend), EngineError> {
        Self::verify(kind, path)?;
        native::load_with_fallback(path, EngineKind::Whisper, preference, |model, _backend| {
            let capabilities = model
                .capabilities()
                .map_err(|_| EngineError::ModelUnavailable)?;
            if model.arch() != "whisper" || capabilities.native_sample_rate != SAMPLE_RATE_HZ as i32
            {
                return Err(EngineError::UnsupportedModel);
            }
            let languages = LanguageSupport::List {
                auto_detect: capabilities.supports_language_detect
                    || capabilities.languages.len() == 1,
                codes: capabilities.languages,
            };
            let session = model.session().map_err(|_| EngineError::ModelUnavailable)?;
            Ok(LoadedModel {
                model: kind,
                session,
                languages,
            })
        })
    }

    fn capabilities(&self, model: EngineModel) -> ModelCapabilities {
        ModelCapabilities {
            streaming: false,
            live_preview: false,
            batch: true,
            languages: self
                .loaded
                .as_ref()
                .filter(|loaded| loaded.model == model)
                .map(|loaded| loaded.languages.clone())
                .unwrap_or(LanguageSupport::Any),
        }
    }
}

impl SpeechEngine for WhisperEngine {
    fn metadata(&self, model: EngineModel) -> Result<ModelMetadata, EngineError> {
        let (name, description) = match model {
            EngineModel::WhisperBase => ("Whisper Base", "Multilingual batch model"),
            EngineModel::WhisperSmall => ("Whisper Small", "Larger multilingual batch model"),
            EngineModel::Custom => ("Custom GGUF", "User-provided local speech model"),
            EngineModel::ParakeetUnifiedEnglish => return Err(EngineError::UnsupportedModel),
        };
        Ok(ModelMetadata {
            model,
            name: name.to_owned(),
            description: description.to_owned(),
            sample_rate_hz: SAMPLE_RATE_HZ,
            channels: CHANNELS,
            capabilities: self.capabilities(model),
        })
    }

    fn lifecycle(&self) -> EngineLifecycle {
        if let Some(active) = &self.active {
            EngineLifecycle::Transcribing(active.model)
        } else if let Some(loaded) = &self.loaded {
            EngineLifecycle::Ready(loaded.model)
        } else if self.failed {
            EngineLifecycle::Failed
        } else {
            EngineLifecycle::Unloaded
        }
    }

    fn active_backend(&self) -> Option<ComputeBackend> {
        self.active_backend
    }

    fn load_model(&mut self, model: EngineModel) -> Result<ModelMetadata, EngineError> {
        self.load_model_with_path(model, None)
    }

    fn load_model_with_path(
        &mut self,
        model: EngineModel,
        local_path: Option<&Path>,
    ) -> Result<ModelMetadata, EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        self.metadata(model)?;
        let path = match self.path_for(model, local_path) {
            Ok(path) => path,
            Err(error) => {
                self.loaded = None;
                self.active_backend = None;
                self.failed = true;
                return Err(error);
            }
        };
        // Release the idle model before opening its replacement so two sets of
        // weights are never resident at once, including on failure.
        self.loaded = None;
        self.active_backend = None;
        match Self::open(model, &path, self.backend_preference) {
            Ok((loaded, backend)) => {
                self.loaded = Some(loaded);
                self.active_backend = Some(backend);
                self.failed = false;
                self.metadata(model)
            }
            Err(error) => {
                self.active_backend = None;
                self.failed = true;
                Err(error)
            }
        }
    }

    fn unload_model(&mut self) -> Result<(), EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        self.loaded = None;
        self.active_backend = None;
        self.failed = false;
        Ok(())
    }

    fn begin_transcription(&mut self, request: TranscriptionRequest) -> Result<(), EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        let Some(loaded) = &self.loaded else {
            return Err(EngineError::NotReady);
        };
        if loaded.model != request.model {
            return Err(EngineError::NotReady);
        }
        if request.live_preview {
            return Err(EngineError::PreviewUnsupported);
        }
        if !loaded.languages.accepts(&request.language) {
            return Err(EngineError::UnsupportedLanguage);
        }
        self.active = Some(ActiveWhisper {
            model: request.model,
            language: request.language,
            samples: Vec::new(),
        });
        Ok(())
    }

    fn push_audio(&mut self, samples: &[i16]) -> Result<Vec<Preview>, EngineError> {
        let active = self.active.as_mut().ok_or(EngineError::NotReady)?;
        let new_len = active
            .samples
            .len()
            .checked_add(samples.len())
            .ok_or(EngineError::TranscriptionFailed)?;
        if new_len > MAX_TRANSCRIPTION_SAMPLES {
            return Err(EngineError::TranscriptionFailed);
        }
        active
            .samples
            .extend(samples.iter().map(|&sample| sample as f32 / 32768.0));
        // Whisper is a batch decoder: previews are rejected before audio and
        // never produced from a partial buffer.
        Ok(Vec::new())
    }

    fn finish_transcription(&mut self) -> Result<Transcription, EngineError> {
        self.finish_with_token(&CancelToken::new())
    }

    fn cancel(&mut self) {
        self.active = None;
    }
}

impl WhisperEngine {
    /// Install a fresh per-request token so the pipe loop can interrupt native decoding.
    pub fn finish_with_token(&mut self, token: &CancelToken) -> Result<Transcription, EngineError> {
        let active = self.active.take().ok_or(EngineError::NotReady)?;
        let Some(loaded) = self.loaded.as_mut() else {
            return Err(EngineError::NotReady);
        };
        if loaded.model != active.model {
            return Err(EngineError::NotReady);
        }
        if active.samples.is_empty() {
            return Ok(Transcription {
                text: String::new(),
                duration_ms: 0,
                finalization_ms: 0,
            });
        }
        let mut options = RunOptions::default();
        if let LanguageHint::Code(code) = &active.language {
            options.language = Some(code.clone());
        }
        loaded.session.set_cancel_token(token);
        let started = Instant::now();
        let result = loaded
            .session
            .run(&active.samples, &options)
            .map_err(|_| EngineError::TranscriptionFailed)?;
        let finalization_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let duration_ms =
            (active.samples.len() as u64).saturating_mul(1000) / SAMPLE_RATE_HZ as u64;
        Ok(Transcription {
            text: result.text.trim().to_owned(),
            duration_ms,
            finalization_ms,
        })
    }
}
