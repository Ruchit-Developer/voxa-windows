//! Real Parakeet streaming inference for the isolated speech worker.
//!
//! Models are read from local files only. The built-in Parakeet Unified English
//! artifact resolves inside the configured models directory and is checked
//! against the same pinned size and SHA-256 digest as the legacy desktop
//! catalog. User-provided Parakeet-compatible GGUFs use the explicit local path
//! supplied by the protocol. Missing, truncated, tampered or incompatible
//! files fail with a typed engine error and are never downloaded.
//!
//! `transcribe_cpp::Stream` borrows its session for the lifetime of a
//! streaming run, so a dedicated worker thread owns the session and stream for
//! the lifetime of the loaded model. The engine sends bounded PCM chunks to
//! that thread, returns provisional previews from changed stream snapshots and
//! flushes the decoder context with silence before finalizing. A cancellation
//! handle interrupts native work, and unloading joins the owning thread so all
//! native resources are released before a reload.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender, SyncSender},
    thread,
    thread::JoinHandle,
    time::Instant,
};

use sha2::{Digest, Sha256};
use transcribe_cpp::{CancelToken, Model, RunOptions, StreamOptions};

use crate::{
    BackendPreference, CHANNELS, ComputeBackend, EngineError, EngineKind, EngineLifecycle,
    EngineModel, LanguageHint, LanguageSupport, ModelCapabilities, ModelMetadata, Preview,
    SAMPLE_RATE_HZ, SpeechEngine, Transcription, TranscriptionRequest, native,
};

/// File name of the Parakeet Unified English weights inside the models directory.
pub const PARAKEET_FILE: &str = "parakeet-unified-en-0.6b-Q8_0.gguf";

const PARAKEET_BYTES: u64 = 731_357_568;
const PARAKEET_SHA256: &str = "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795";
/// Trailing silence fed to the streaming decoder before finalizing, matching
/// the legacy dictation tail flush.
const TAIL_SILENCE_SAMPLES: usize = 3_200;

enum DecodeCommand {
    Begin {
        options: Box<RunOptions>,
        reply: SyncSender<Result<(), EngineError>>,
    },
    Feed {
        samples: Vec<f32>,
        reply: SyncSender<Result<Option<String>, EngineError>>,
    },
    Finish {
        reply: SyncSender<Result<FinishResult, EngineError>>,
    },
    Cancel,
    Shutdown,
}

struct FinishResult {
    text: String,
    finalization_ms: u64,
}

struct DecodeWorker {
    commands: Sender<DecodeCommand>,
    join: Option<JoinHandle<()>>,
    token: CancelToken,
}

impl fmt::Debug for DecodeWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodeWorker").finish_non_exhaustive()
    }
}

impl DecodeWorker {
    fn spawn(model: Model) -> Result<Self, EngineError> {
        let token = CancelToken::new();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (commands, receiver) = mpsc::channel();
        let thread_token = token.clone();
        let join = thread::Builder::new()
            .name("parakeet-stream".into())
            .spawn(move || decode_loop(model, thread_token, ready_tx, receiver))
            .map_err(|_| EngineError::Internal)?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                commands,
                join: Some(join),
                token,
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = join.join();
                Err(EngineError::Internal)
            }
        }
    }

    fn begin(&self, options: RunOptions) -> Result<(), EngineError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(DecodeCommand::Begin {
                options: Box::new(options),
                reply,
            })
            .map_err(|_| EngineError::Internal)?;
        result.recv().map_err(|_| EngineError::Internal)?
    }

    fn feed(&self, samples: Vec<f32>) -> Result<Option<String>, EngineError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(DecodeCommand::Feed { samples, reply })
            .map_err(|_| EngineError::Internal)?;
        result.recv().map_err(|_| EngineError::Internal)?
    }

    fn finish(&self) -> Result<FinishResult, EngineError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(DecodeCommand::Finish { reply })
            .map_err(|_| EngineError::Internal)?;
        result.recv().map_err(|_| EngineError::Internal)?
    }

    fn cancel(&self) {
        self.token.cancel();
        let _ = self.commands.send(DecodeCommand::Cancel);
    }

    fn shutdown(&mut self) {
        self.token.cancel();
        let _ = self.commands.send(DecodeCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Own the session and its borrowed stream on one thread. The loop returns on
/// shutdown or when the engine drops the command sender.
fn decode_loop(
    model: Model,
    token: CancelToken,
    ready: SyncSender<Result<(), EngineError>>,
    commands: Receiver<DecodeCommand>,
) {
    let mut session = match model.session() {
        Ok(session) => session,
        Err(_) => {
            let _ = ready.send(Err(EngineError::ModelUnavailable));
            return;
        }
    };
    session.set_cancel_token(&token);
    if ready.send(Ok(())).is_err() {
        return;
    }
    'outer: while let Ok(command) = commands.recv() {
        match command {
            DecodeCommand::Begin { options, reply } => {
                token.reset();
                match session.stream(options.as_ref(), &StreamOptions::default()) {
                    Ok(mut stream) => {
                        let _ = reply.send(Ok(()));
                        // Keep the borrowed stream in this scope only, so the
                        // session is unambiguously free after finish or cancel.
                        loop {
                            match commands.recv() {
                                Ok(DecodeCommand::Feed { samples, reply }) => {
                                    match stream.feed(&samples) {
                                        Ok(update) => {
                                            let changed = update.committed_changed
                                                || update.tentative_changed
                                                || update.result_changed;
                                            let text = changed.then(|| stream.text().full);
                                            let _ = reply.send(Ok(text));
                                        }
                                        Err(_) => {
                                            let _ =
                                                reply.send(Err(EngineError::TranscriptionFailed));
                                            break;
                                        }
                                    }
                                }
                                Ok(DecodeCommand::Finish { reply }) => {
                                    let started = Instant::now();
                                    let tail = [0.0f32; TAIL_SILENCE_SAMPLES];
                                    let result = stream
                                        .feed(&tail)
                                        .and_then(|_| stream.finalize())
                                        .map(|_| stream.text().full.trim().to_owned());
                                    let finalization_ms =
                                        u64::try_from(started.elapsed().as_millis())
                                            .unwrap_or(u64::MAX);
                                    let _ = reply.send(
                                        result
                                            .map(|text| FinishResult {
                                                text,
                                                finalization_ms,
                                            })
                                            .map_err(|_| EngineError::TranscriptionFailed),
                                    );
                                    break;
                                }
                                Ok(DecodeCommand::Begin { reply, .. }) => {
                                    let _ = reply.send(Err(EngineError::NotReady));
                                }
                                Ok(DecodeCommand::Cancel) => break,
                                Ok(DecodeCommand::Shutdown) | Err(_) => break 'outer,
                            }
                        }
                        // Dropping the stream releases the model's compute lease.
                    }
                    Err(_) => {
                        let _ = reply.send(Err(EngineError::TranscriptionFailed));
                    }
                }
            }
            DecodeCommand::Feed { reply, .. } => {
                let _ = reply.send(Err(EngineError::NotReady));
            }
            DecodeCommand::Finish { reply } => {
                let _ = reply.send(Err(EngineError::NotReady));
            }
            DecodeCommand::Cancel => {}
            DecodeCommand::Shutdown => break,
        }
    }
}

/// Parakeet streaming engine backed by local model files.
///
/// The engine never opens a microphone and never performs network access. A
/// load replaces an idle resident model only after resolving and verifying the
/// local path. While a transcription is active, load and unload are rejected;
/// cancelling discards the active stream while keeping the resident model ready
/// for another attempt.
pub struct ParakeetEngine {
    models_dir: PathBuf,
    loaded: Option<LoadedParakeet>,
    active: Option<ActiveParakeet>,
    failed: bool,
    backend_preference: BackendPreference,
    active_backend: Option<ComputeBackend>,
}

struct LoadedParakeet {
    model: EngineModel,
    languages: LanguageSupport,
    worker: DecodeWorker,
}

struct ActiveParakeet {
    model: EngineModel,
    live_preview: bool,
    samples: u64,
}

impl fmt::Debug for ParakeetEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Omit the models directory path from diagnostics.
        f.debug_struct("ParakeetEngine")
            .field("lifecycle", &self.lifecycle())
            .field("active_backend", &self.active_backend)
            .finish_non_exhaustive()
    }
}

impl ParakeetEngine {
    /// Create an engine resolving built-in Parakeet files inside `models_dir`.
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
            EngineModel::ParakeetUnifiedEnglish => Ok(self.models_dir.join(PARAKEET_FILE)),
            EngineModel::Custom => local_path
                .map(Path::to_path_buf)
                .ok_or(EngineError::ModelUnavailable),
            EngineModel::WhisperBase | EngineModel::WhisperSmall => {
                Err(EngineError::UnsupportedModel)
            }
        }
    }

    // Same pinned Parakeet artifact as the legacy desktop catalog in src/engine.rs.
    fn verify(model: EngineModel, path: &Path) -> Result<(), EngineError> {
        if matches!(model, EngineModel::Custom) {
            let info = fs::metadata(path).map_err(|_| EngineError::ModelUnavailable)?;
            return if info.is_file() {
                Ok(())
            } else {
                Err(EngineError::ModelUnavailable)
            };
        }
        if model != EngineModel::ParakeetUnifiedEnglish {
            return Err(EngineError::UnsupportedModel);
        }
        let info = path.metadata().map_err(|_| EngineError::ModelUnavailable)?;
        if !info.is_file() || info.len() != PARAKEET_BYTES {
            return Err(EngineError::ModelUnavailable);
        }
        let mut file = fs::File::open(path).map_err(|_| EngineError::ModelUnavailable)?;
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest).map_err(|_| EngineError::ModelUnavailable)?;
        if format!("{:x}", digest.finalize()) != PARAKEET_SHA256 {
            return Err(EngineError::ModelUnavailable);
        }
        Ok(())
    }

    fn open(
        kind: EngineModel,
        path: &Path,
        preference: BackendPreference,
    ) -> Result<(LoadedParakeet, ComputeBackend), EngineError> {
        Self::verify(kind, path)?;
        native::load_with_fallback(path, EngineKind::Parakeet, preference, |model, _backend| {
            let capabilities = model
                .capabilities()
                .map_err(|_| EngineError::ModelUnavailable)?;
            if model.arch() != "parakeet"
                || capabilities.native_sample_rate != SAMPLE_RATE_HZ as i32
                || !capabilities.supports_streaming
            {
                return Err(EngineError::UnsupportedModel);
            }
            let languages = if capabilities.languages.is_empty() || capabilities.languages == ["en"]
            {
                LanguageSupport::english_only()
            } else {
                LanguageSupport::List {
                    auto_detect: capabilities.supports_language_detect
                        || capabilities.languages.len() == 1,
                    codes: capabilities.languages,
                }
            };
            let worker = DecodeWorker::spawn(model.clone())?;
            Ok(LoadedParakeet {
                model: kind,
                languages,
                worker,
            })
        })
    }

    fn capabilities(&self, model: EngineModel) -> ModelCapabilities {
        let languages = self
            .loaded
            .as_ref()
            .filter(|loaded| loaded.model == model)
            .map(|loaded| loaded.languages.clone())
            .unwrap_or_else(LanguageSupport::english_only);
        ModelCapabilities {
            streaming: true,
            live_preview: true,
            batch: true,
            languages,
        }
    }
}

impl SpeechEngine for ParakeetEngine {
    fn metadata(&self, model: EngineModel) -> Result<ModelMetadata, EngineError> {
        let (name, description) = match model {
            EngineModel::ParakeetUnifiedEnglish => (
                "Parakeet Unified English",
                "Default English streaming model",
            ),
            EngineModel::Custom => ("Custom GGUF", "User-provided local speech model"),
            EngineModel::WhisperBase | EngineModel::WhisperSmall => {
                return Err(EngineError::UnsupportedModel);
            }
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
        if !loaded.languages.accepts(&request.language) {
            return Err(EngineError::UnsupportedLanguage);
        }
        let mut options = RunOptions::default();
        if let LanguageHint::Code(code) = &request.language {
            options.language = Some(code.clone());
        }
        loaded.worker.begin(options)?;
        self.active = Some(ActiveParakeet {
            model: request.model,
            live_preview: request.live_preview,
            samples: 0,
        });
        Ok(())
    }

    fn push_audio(&mut self, samples: &[i16]) -> Result<Vec<Preview>, EngineError> {
        let active = self.active.as_mut().ok_or(EngineError::NotReady)?;
        active.samples = active
            .samples
            .checked_add(samples.len() as u64)
            .ok_or(EngineError::TranscriptionFailed)?;
        let loaded = self.loaded.as_ref().ok_or(EngineError::NotReady)?;
        if loaded.model != active.model {
            return Err(EngineError::NotReady);
        }
        let pcm: Vec<f32> = samples
            .iter()
            .map(|&sample| sample as f32 / 32768.0)
            .collect();
        let preview = loaded.worker.feed(pcm)?;
        Ok(match (active.live_preview, preview) {
            (true, Some(text)) => vec![Preview { text }],
            _ => Vec::new(),
        })
    }

    fn finish_transcription(&mut self) -> Result<Transcription, EngineError> {
        let active = self.active.take().ok_or(EngineError::NotReady)?;
        let loaded = self.loaded.as_ref().ok_or(EngineError::NotReady)?;
        if loaded.model != active.model {
            return Err(EngineError::NotReady);
        }
        let result = loaded.worker.finish()?;
        let duration_ms = active.samples.saturating_mul(1000) / SAMPLE_RATE_HZ as u64;
        Ok(Transcription {
            text: result.text,
            duration_ms,
            finalization_ms: result.finalization_ms,
        })
    }

    fn cancel(&mut self) {
        self.active = None;
        if let Some(loaded) = &self.loaded {
            loaded.worker.cancel();
        }
    }
}
