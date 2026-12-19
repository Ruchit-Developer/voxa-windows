//! Worker-side speech engine and model interface.
//!
//! The default build has no dependencies. Engines know nothing about the
//! wire protocol, pipes or the desktop application. The worker
//! binary translates protocol commands into these engine calls and translates
//! engine results back into protocol events. Real inference backends replace
//! [`MockEngine`] behind the same contract.
//!
//! The contract has four independent pieces:
//!
//! - [`ModelMetadata`] and [`ModelCapabilities`] describe a model before it is
//!   loaded: name, native audio format, streaming/batch support and accepted
//!   language hints.
//! - [`EngineLifecycle`] and the load/unload methods describe the model
//!   lifecycle. Loading replaces an idle model but is rejected during work.
//! - [`SpeechEngine::begin_transcription`], `push_audio`, `finish_transcription`
//!   and `cancel` describe one streaming attempt with optional provisional
//!   previews.
//! - [`SpeechEngine::transcribe`] is a convenience batch path over the same
//!   lifecycle for callers that already hold a complete recording.

#![forbid(unsafe_code)]

mod backend;
#[cfg(any(feature = "parakeet", feature = "whisper"))]
mod native;
#[cfg(feature = "parakeet")]
mod parakeet;
#[cfg(feature = "whisper")]
mod whisper;

pub use backend::{
    BackendMatrixEntry, BackendSelectionPlan, CompiledBackends, DriverVersion, EngineKind,
    GpuRuntimeProbe, MIN_CUDA_VERSION, MIN_METAL_VERSION, MIN_ROCM_VERSION, MIN_VULKAN_VERSION,
    RuntimeProbeStatus, SkippedBackend, SystemRuntimeProbe, TargetOs, select_backend_plan,
    supported_backends,
};
#[cfg(feature = "parakeet")]
pub use parakeet::{PARAKEET_FILE, ParakeetEngine};
#[cfg(any(feature = "parakeet", feature = "whisper"))]
pub use transcribe_cpp::CancelToken;
#[cfg(feature = "whisper")]
pub use whisper::{WHISPER_BASE_FILE, WHISPER_SMALL_FILE, WhisperEngine};

/// Compute backend that is actually executing a resident model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComputeBackend {
    /// Portable CPU inference.
    Cpu,
    /// Apple Metal GPU acceleration (macOS).
    Metal,
    /// NVIDIA CUDA GPU acceleration (Windows and Linux).
    Cuda,
    /// Cross-vendor Vulkan GPU acceleration (Windows and Linux).
    Vulkan,
    /// AMD ROCm / HIP GPU acceleration (Linux).
    Rocm,
    /// A future or unrecognized backend reported by the native library.
    Other,
}

impl ComputeBackend {
    /// Resolve the native library's backend name without exposing free-form
    /// native error strings.
    pub fn from_native(name: &str) -> Self {
        let normalized = name.trim().to_ascii_lowercase();
        if normalized == "cpu" || normalized.contains("cpu") {
            Self::Cpu
        } else if normalized == "metal" || normalized.starts_with("mtl") {
            // ggml names Metal backends after their device (for example MTL0).
            Self::Metal
        } else if normalized == "cuda" || normalized.starts_with("cuda") {
            // ggml names CUDA devices CUDA0, CUDA1, ...
            Self::Cuda
        } else if normalized == "vulkan"
            || normalized.starts_with("vulkan")
            || normalized.starts_with("vk")
        {
            // ggml names Vulkan devices Vulkan0 or VK0.
            Self::Vulkan
        } else if normalized == "rocm"
            || normalized.starts_with("rocm")
            || normalized.starts_with("hip")
        {
            // ggml names ROCm/HIP devices ROCm0 or HIP0.
            Self::Rocm
        } else {
            Self::Other
        }
    }

    /// Resolve a registered device's vendor kind.
    pub fn from_device_kind(kind: &str) -> Self {
        match kind.trim().to_ascii_lowercase().as_str() {
            "cpu" => Self::Cpu,
            "metal" => Self::Metal,
            "cuda" => Self::Cuda,
            "vulkan" | "vk" => Self::Vulkan,
            "rocm" | "hip" => Self::Rocm,
            _ => Self::Other,
        }
    }

    /// Whether this backend represents a GPU accelerator rather than CPU.
    pub const fn is_gpu(self) -> bool {
        matches!(self, Self::Metal | Self::Cuda | Self::Vulkan | Self::Rocm)
    }

    /// Stable lowercase name safe for diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Metal => "metal",
            Self::Cuda => "cuda",
            Self::Vulkan => "vulkan",
            Self::Rocm => "rocm",
            Self::Other => "other",
        }
    }
}

/// Runtime backend preference for engines that support more than one backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackendPreference {
    /// Use the compiled acceleration backend when available and fall back to
    /// CPU if it is unavailable or fails to initialize.
    #[default]
    Auto,
    /// Use CPU inference only and never initialize an accelerator.
    Cpu,
}

/// Canonical engine input rate. Engines accept mono signed 16-bit PCM at this
/// rate; callers normalize capture and import audio before crossing the
/// engine boundary.
pub const SAMPLE_RATE_HZ: u32 = 16_000;
/// Canonical engine input channel count.
pub const CHANNELS: u16 = 1;
/// Canonical engine input sample width.
pub const BITS_PER_SAMPLE: u16 = 16;
/// Largest number of samples handed to `push_audio` in one batch step.
pub const MAX_BATCH_CHUNK_SAMPLES: usize = 65_536;

/// Model choices understood by the engine boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineModel {
    ParakeetUnifiedEnglish,
    WhisperBase,
    WhisperSmall,
    Custom,
}

/// Language hint passed to an engine. `Auto` lets the model detect the spoken
/// language; `Code` is a lower-case two-letter ISO 639-1 code.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum LanguageHint {
    #[default]
    Auto,
    Code(String),
}

impl LanguageHint {
    /// Automatic language detection.
    pub fn auto() -> Self {
        Self::Auto
    }

    /// Construct an explicit two-letter language code. Returns `None` for an
    /// invalid or empty hint. Values are normalized to lower case.
    pub fn code(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        if value.len() == 2 && value.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            Some(Self::Code(value.to_ascii_lowercase()))
        } else {
            None
        }
    }

    /// Alias for [`LanguageHint::code`] matching the protocol constructor.
    pub fn new(value: impl Into<String>) -> Option<Self> {
        Self::code(value)
    }

    /// Parse a wire-style hint: `"auto"` or a two-letter code.
    pub fn parse(value: &str) -> Option<Self> {
        if value == "auto" {
            Some(Self::Auto)
        } else {
            Self::code(value)
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::Code(code) => code,
        }
    }
}

/// Language support advertised by a model. No paths or user content belong in
/// these values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanguageSupport {
    /// Only the listed two-letter codes are accepted. `auto_detect` controls
    /// whether `LanguageHint::Auto` is accepted too.
    List {
        codes: Vec<String>,
        auto_detect: bool,
    },
    /// Any valid two-letter code and `auto` are accepted. Used for custom
    /// models whose capabilities are discovered at runtime.
    Any,
    /// No language hint is accepted, including `auto`.
    None,
}

impl LanguageSupport {
    /// English-only model. Automatic detection is accepted because the only
    /// possible result is English.
    pub fn english_only() -> Self {
        Self::list(&["en"], true)
    }

    /// Fixed set of two-letter codes with an explicit auto-detection flag.
    pub fn list(codes: &[&str], auto_detect: bool) -> Self {
        Self::List {
            codes: codes.iter().map(|code| code.to_ascii_lowercase()).collect(),
            auto_detect,
        }
    }

    /// Accept any valid code and automatic detection.
    pub fn any() -> Self {
        Self::Any
    }

    /// Reject every language hint.
    pub fn none() -> Self {
        Self::None
    }

    pub fn accepts(&self, hint: &LanguageHint) -> bool {
        match (self, hint) {
            (Self::Any, _) => true,
            (Self::None, _) => false,
            (Self::List { auto_detect, .. }, LanguageHint::Auto) => *auto_detect,
            (Self::List { codes, .. }, LanguageHint::Code(code)) => codes
                .iter()
                .any(|supported| supported.eq_ignore_ascii_case(code)),
        }
    }
}

/// Static capabilities of a model. The worker checks these before starting a
/// request so an unsupported option is rejected without touching audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCapabilities {
    /// Accepts incremental audio and can produce output before the stream ends.
    pub streaming: bool,
    /// Can emit provisional previews when a request asks for them.
    pub live_preview: bool,
    /// Supports transcribing a complete recording.
    pub batch: bool,
    /// Accepted language hints.
    pub languages: LanguageSupport,
}

impl ModelCapabilities {
    /// English-only streaming model. Also supports batch transcription.
    pub fn streaming_english() -> Self {
        Self {
            streaming: true,
            live_preview: true,
            batch: true,
            languages: LanguageSupport::english_only(),
        }
    }

    /// Multilingual streaming model. Also supports batch transcription.
    pub fn streaming_multilingual(codes: &[&str]) -> Self {
        Self {
            streaming: true,
            live_preview: true,
            batch: true,
            languages: LanguageSupport::list(codes, true),
        }
    }

    /// Multilingual batch-only model. Rejects live previews.
    pub fn batch_multilingual(codes: &[&str]) -> Self {
        Self {
            streaming: false,
            live_preview: false,
            batch: true,
            languages: LanguageSupport::list(codes, true),
        }
    }

    /// Streaming model whose language support is discovered at runtime.
    pub fn streaming_any_language() -> Self {
        Self {
            streaming: true,
            live_preview: true,
            batch: true,
            languages: LanguageSupport::any(),
        }
    }

    /// Remove streaming and preview support from this capability set.
    pub fn batch_only(mut self) -> Self {
        self.streaming = false;
        self.live_preview = false;
        self
    }
}

/// Metadata for one model known to an engine. Paths and user content must not
/// be included so metadata stays safe to log or publish in diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelMetadata {
    pub model: EngineModel,
    pub name: String,
    pub description: String,
    /// Native input sample rate expected by the engine.
    pub sample_rate_hz: u32,
    /// Native input channel count expected by the engine.
    pub channels: u16,
    pub capabilities: ModelCapabilities,
}

/// Lifecycle state of an engine. `Transcribing` means one request owns the
/// loaded model; load and unload are rejected until it finishes or cancels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineLifecycle {
    Unloaded,
    Ready(EngineModel),
    Transcribing(EngineModel),
    Failed,
}

impl EngineLifecycle {
    pub const fn model(self) -> Option<EngineModel> {
        match self {
            Self::Ready(model) | Self::Transcribing(model) => Some(model),
            Self::Unloaded | Self::Failed => None,
        }
    }

    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready(_))
    }
}

/// One transcription attempt handed to the engine after `begin_audio`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptionRequest {
    pub model: EngineModel,
    /// Preview capability requested by the client. Batch-only models reject
    /// this when transcription begins.
    pub live_preview: bool,
    /// Language hint. Defaults to automatic detection.
    pub language: LanguageHint,
}

impl TranscriptionRequest {
    pub fn new(model: EngineModel, live_preview: bool) -> Self {
        Self {
            model,
            live_preview,
            language: LanguageHint::Auto,
        }
    }

    pub fn with_language(mut self, language: LanguageHint) -> Self {
        self.language = language;
        self
    }
}

/// Display-only provisional text emitted while a stream is active. Sequence
/// numbers and delivery policy belong to the caller, not the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub text: String,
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
    UnsupportedModel,
    ModelUnavailable,
    NotReady,
    PreviewUnsupported,
    UnsupportedLanguage,
    TranscriptionFailed,
    Internal,
}

/// Common blocking engine contract used by the worker message loop.
///
/// Calls run on the worker thread, never on the desktop UI thread. The worker
/// validates protocol ordering and bounded chunk sizes before calling in.
pub trait SpeechEngine {
    /// Inspect metadata and capabilities without loading the model.
    fn metadata(&self, model: EngineModel) -> Result<ModelMetadata, EngineError>;

    /// Current lifecycle state.
    fn lifecycle(&self) -> EngineLifecycle;

    /// Active compute backend for the resident model, if the engine exposes a
    /// native backend. `None` when unloaded, failed, or for the mock engine.
    fn active_backend(&self) -> Option<ComputeBackend> {
        None
    }

    /// Load and verify a model. Returns its metadata. Loading replaces an
    /// idle model but is rejected while a transcription is active.
    fn load_model(&mut self, model: EngineModel) -> Result<ModelMetadata, EngineError>;

    /// Load a model, using `local_path` when the request names a user-provided
    /// local model file. Engines without file-backed models ignore the path and
    /// keep their built-in behavior. The path must be read locally; engines
    /// never fetch missing files from the network.
    fn load_model_with_path(
        &mut self,
        model: EngineModel,
        local_path: Option<&std::path::Path>,
    ) -> Result<ModelMetadata, EngineError> {
        let _ = local_path;
        self.load_model(model)
    }

    /// Release the loaded model. Rejected while a transcription is active.
    fn unload_model(&mut self) -> Result<(), EngineError>;

    /// Start one transcription attempt after validating capabilities and the
    /// language hint.
    fn begin_transcription(&mut self, request: TranscriptionRequest) -> Result<(), EngineError>;

    /// Feed the next ordered PCM chunk. Returns any provisional previews
    /// produced by this chunk; batch-only models return an empty vector.
    fn push_audio(&mut self, samples: &[i16]) -> Result<Vec<Preview>, EngineError>;

    /// End the stream and return the final transcript.
    fn finish_transcription(&mut self) -> Result<Transcription, EngineError>;

    /// Cancel active work and discard partial output. The loaded model stays
    /// resident so another attempt can begin.
    fn cancel(&mut self);

    /// Transcribe one complete recording through the same lifecycle. The
    /// default implementation uses begin/push/finish and cancels on failure.
    /// Complete recordings larger than one engine chunk are fed in bounded
    /// steps so a real engine never receives an unbounded slice.
    fn transcribe(
        &mut self,
        request: TranscriptionRequest,
        samples: &[i16],
    ) -> Result<Transcription, EngineError> {
        self.begin_transcription(request)?;
        for chunk in samples.chunks(MAX_BATCH_CHUNK_SAMPLES) {
            if let Err(error) = self.push_audio(chunk) {
                self.cancel();
                return Err(error);
            }
        }
        match self.finish_transcription() {
            Ok(transcription) => Ok(transcription),
            Err(error) => {
                self.cancel();
                Err(error)
            }
        }
    }
}

/// Prefix of every non-empty mock transcript.
pub const MOCK_TRANSCRIPT_PREFIX: &str = "mock transcript";
/// Prefix of every non-empty mock preview.
pub const MOCK_PREVIEW_PREFIX: &str = "mock preview";

const MULTILINGUAL_CODES: &[&str] = &["en", "es", "fr", "de", "hi"];

/// Deterministic engine used until real inference is wired in.
///
/// It never opens a microphone, reads model files or accesses the network.
/// The mock transcript depends only on how many PCM samples were received, so
/// tests can assert exact output without fixtures or model downloads. Default
/// model profiles match the product capabilities: Parakeet streams English,
/// Whisper models are multilingual batch models and custom models discover
/// language support at runtime. Use [`MockEngine::with_models`] or
/// [`MockEngine::with_capabilities`] to test another capability profile.
#[derive(Debug, Default)]
pub struct MockEngine {
    loaded: Option<EngineModel>,
    active: Option<Active>,
    models: Option<Vec<ModelMetadata>>,
    capabilities_override: Option<ModelCapabilities>,
    fail_load: bool,
    fail_transcription: bool,
    failed: bool,
}

#[derive(Debug)]
struct Active {
    model: EngineModel,
    samples: u64,
    live_preview: bool,
}

impl MockEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Use the same capability profile for every default model. Contract tests
    /// use this to exercise streaming, batch-only and language variations
    /// without adding another mock type.
    pub fn with_capabilities(mut self, capabilities: ModelCapabilities) -> Self {
        self.capabilities_override = Some(capabilities);
        self
    }

    /// Expose only the supplied models with their metadata. Loading or
    /// beginning a transcription for any other model returns
    /// [`EngineError::UnsupportedModel`].
    pub fn with_models(mut self, models: Vec<ModelMetadata>) -> Self {
        self.models = Some(models);
        self
    }

    /// Simulate a model that cannot be loaded.
    pub fn with_load_failure(mut self) -> Self {
        self.fail_load = true;
        self
    }

    /// Simulate a transcription that fails when the stream ends.
    pub fn with_transcription_failure(mut self) -> Self {
        self.fail_transcription = true;
        self
    }

    pub fn loaded_model(&self) -> Option<EngineModel> {
        self.loaded
    }

    pub fn active_samples(&self) -> Option<u64> {
        self.active.as_ref().map(|active| active.samples)
    }

    fn default_metadata(model: EngineModel) -> ModelMetadata {
        let (name, description, capabilities) = match model {
            EngineModel::ParakeetUnifiedEnglish => (
                "Parakeet Unified English",
                "Default English streaming model",
                ModelCapabilities::streaming_english(),
            ),
            EngineModel::WhisperBase => (
                "Whisper Base",
                "Multilingual batch model",
                ModelCapabilities::batch_multilingual(MULTILINGUAL_CODES),
            ),
            EngineModel::WhisperSmall => (
                "Whisper Small",
                "Larger multilingual batch model",
                ModelCapabilities::batch_multilingual(MULTILINGUAL_CODES),
            ),
            EngineModel::Custom => (
                "Custom GGUF",
                "User-provided local speech model",
                ModelCapabilities::streaming_any_language(),
            ),
        };
        ModelMetadata {
            model,
            name: name.to_owned(),
            description: description.to_owned(),
            sample_rate_hz: SAMPLE_RATE_HZ,
            channels: CHANNELS,
            capabilities,
        }
    }
}

impl SpeechEngine for MockEngine {
    fn metadata(&self, model: EngineModel) -> Result<ModelMetadata, EngineError> {
        let mut metadata = match &self.models {
            Some(models) => models
                .iter()
                .find(|entry| entry.model == model)
                .cloned()
                .ok_or(EngineError::UnsupportedModel)?,
            None => Self::default_metadata(model),
        };
        if let Some(capabilities) = &self.capabilities_override {
            metadata.capabilities = capabilities.clone();
        }
        Ok(metadata)
    }

    fn lifecycle(&self) -> EngineLifecycle {
        if let Some(active) = &self.active {
            EngineLifecycle::Transcribing(active.model)
        } else if let Some(model) = self.loaded {
            EngineLifecycle::Ready(model)
        } else if self.failed {
            EngineLifecycle::Failed
        } else {
            EngineLifecycle::Unloaded
        }
    }

    fn load_model(&mut self, model: EngineModel) -> Result<ModelMetadata, EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        let metadata = self.metadata(model)?;
        if self.fail_load {
            self.loaded = None;
            self.failed = true;
            return Err(EngineError::ModelUnavailable);
        }
        self.loaded = Some(model);
        self.failed = false;
        Ok(metadata)
    }

    fn unload_model(&mut self) -> Result<(), EngineError> {
        if self.active.is_some() {
            return Err(EngineError::NotReady);
        }
        self.loaded = None;
        self.failed = false;
        Ok(())
    }

    fn begin_transcription(&mut self, request: TranscriptionRequest) -> Result<(), EngineError> {
        let metadata = self.metadata(request.model)?;
        if self.active.is_some() || self.loaded != Some(request.model) {
            return Err(EngineError::NotReady);
        }
        if request.live_preview && !metadata.capabilities.live_preview {
            return Err(EngineError::PreviewUnsupported);
        }
        if !metadata.capabilities.languages.accepts(&request.language) {
            return Err(EngineError::UnsupportedLanguage);
        }
        if !metadata.capabilities.streaming && !metadata.capabilities.batch {
            return Err(EngineError::NotReady);
        }
        self.active = Some(Active {
            model: request.model,
            samples: 0,
            live_preview: request.live_preview,
        });
        Ok(())
    }

    fn push_audio(&mut self, samples: &[i16]) -> Result<Vec<Preview>, EngineError> {
        let active = self.active.as_mut().ok_or(EngineError::NotReady)?;
        active.samples = active.samples.saturating_add(samples.len() as u64);
        let mut previews = Vec::new();
        if active.live_preview && !samples.is_empty() {
            previews.push(Preview {
                text: format!("{MOCK_PREVIEW_PREFIX}: {} samples", active.samples),
            });
        }
        Ok(previews)
    }

    fn finish_transcription(&mut self) -> Result<Transcription, EngineError> {
        let active = self.active.take().ok_or(EngineError::NotReady)?;
        if self.loaded != Some(active.model) {
            return Err(EngineError::NotReady);
        }
        if self.fail_transcription {
            return Err(EngineError::TranscriptionFailed);
        }
        let text = if active.samples == 0 {
            String::new()
        } else {
            format!("{MOCK_TRANSCRIPT_PREFIX}: {} samples", active.samples)
        };
        Ok(Transcription {
            text,
            duration_ms: active.samples.saturating_mul(1_000) / SAMPLE_RATE_HZ as u64,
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
                .begin_transcription(TranscriptionRequest::new(
                    EngineModel::ParakeetUnifiedEnglish,
                    true,
                ))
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
        let request = TranscriptionRequest::new(EngineModel::WhisperBase, false);
        assert_eq!(
            engine.begin_transcription(request.clone()),
            Err(EngineError::NotReady)
        );
        engine.load_model(EngineModel::WhisperBase).unwrap();
        assert_eq!(
            engine.begin_transcription(TranscriptionRequest::new(EngineModel::WhisperSmall, false)),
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
            .begin_transcription(TranscriptionRequest::new(EngineModel::Custom, false))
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
