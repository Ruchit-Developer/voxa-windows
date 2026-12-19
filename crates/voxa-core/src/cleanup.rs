//! Portable, Swift-free transcript cleanup contracts and deterministic offline
//! implementation.
//!
//! This module replaces the macOS-only `src/Cleanup.swift` Foundation Models
//! bridge with a platform-independent Rust boundary:
//!
//! - [`CleanupMode::Off`] provides an explicit, safe opt-out that passes
//!   transcripts through verbatim without invoking any backend.
//! - [`RuleBasedCleanup`] provides a zero-download, sub-millisecond offline
//!   cleanup backend that normalizes spacing, hesitation fillers, word
//!   stutters, punctuation spacing and sentence capitalization while
//!   preserving numbers, URLs, emails, code spans, paths and protected terms.
//! - [`ModelCleanupBackend`] and [`ModelBackendAdapter`] define the pluggable
//!   boundary for optional local small-LLM backends (e.g. GGUF/llama.cpp or
//!   ONNX) without pulling model runtimes or network dependencies into
//!   `voxa-core`.
//! - [`TranscriptCleaner`] enforces input bounds, output validation guardrails
//!   (empty/control-character rejection, expansion limits, refusal/preamble
//!   detection and strict numeric-token preservation), fail-open preservation
//!   of the original transcript on any error or missing model, and redacted
//!   `Debug` / diagnostic output that never leaks transcript text.

use crate::workflow::{
    MAX_INSTRUCTION_TEXT_UTF16, MAX_INSTRUCTIONS_UTF16, TransformError, numeric_tokens,
};
use regex::Regex;
use std::fmt;
use std::sync::LazyLock;

/// Default maximum UTF-16 length for standard dictation polish, matching the
/// legacy `Cleanup.swift` / `preferences.h` guard.
pub const MAX_POLISH_TEXT_UTF16: usize = 500;

/// User-facing cleanup mode selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CleanupMode {
    /// Safe opt-out: never modify transcripts or invoke any cleanup backend.
    Off,
    /// Zero-download, offline deterministic cleanup in pure Rust.
    #[default]
    RuleBased,
    /// Optional local model backend (GGUF, ONNX, or platform adapter).
    /// Always preserves the original transcript verbatim if the model is
    /// missing, unavailable, times out, fails or violates guardrails.
    LocalModel,
}

/// Configuration for [`TranscriptCleaner`].
#[derive(Clone, PartialEq, Eq)]
pub struct CleanupConfig {
    pub mode: CleanupMode,
    pub max_polish_utf16: usize,
    pub max_rewrite_utf16: usize,
    pub max_instructions_utf16: usize,
    pub remove_fillers: bool,
    pub collapse_stutters: bool,
    pub protected_terms: Vec<String>,
}

impl Default for CleanupConfig {
    fn default() -> Self {
        Self {
            mode: CleanupMode::RuleBased,
            max_polish_utf16: MAX_POLISH_TEXT_UTF16,
            max_rewrite_utf16: MAX_INSTRUCTION_TEXT_UTF16,
            max_instructions_utf16: MAX_INSTRUCTIONS_UTF16,
            remove_fillers: true,
            collapse_stutters: true,
            protected_terms: Vec::new(),
        }
    }
}

impl CleanupConfig {
    /// Explicit safe opt-out configuration.
    pub fn disabled() -> Self {
        Self {
            mode: CleanupMode::Off,
            ..Self::default()
        }
    }

    /// Configuration targeting an optional local cleanup model.
    pub fn local_model() -> Self {
        Self {
            mode: CleanupMode::LocalModel,
            ..Self::default()
        }
    }
}

impl fmt::Debug for CleanupConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CleanupConfig")
            .field("mode", &self.mode)
            .field("max_polish_utf16", &self.max_polish_utf16)
            .field("max_rewrite_utf16", &self.max_rewrite_utf16)
            .field("max_instructions_utf16", &self.max_instructions_utf16)
            .field("remove_fillers", &self.remove_fillers)
            .field("collapse_stutters", &self.collapse_stutters)
            .field("protected_terms_count", &self.protected_terms.len())
            .finish()
    }
}

/// Kind of cleanup requested for a transcript.
#[derive(Clone, PartialEq, Eq)]
pub enum CleanupTask {
    /// Standard dictation polish: punctuation, capitalization and light prose
    /// cleanup without altering facts or numbers.
    Polish,
    /// User-supplied style or editing instructions (e.g. from a workflow).
    Rewrite { instructions: String },
}

impl fmt::Debug for CleanupTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Polish => write!(f, "CleanupTask::Polish"),
            Self::Rewrite { instructions } => f
                .debug_struct("CleanupTask::Rewrite")
                .field("instructions", &"<redacted>")
                .field("instructions_utf16", &instructions.encode_utf16().count())
                .finish(),
        }
    }
}

/// One cleanup invocation passed to a [`CleanupBackend`].
///
/// `Debug` output redacts transcript text and custom instructions.
#[derive(Clone, PartialEq, Eq)]
pub struct CleanupRequest<'a> {
    pub input: &'a str,
    pub task: CleanupTask,
    pub technical: bool,
    pub remove_fillers: bool,
    pub collapse_stutters: bool,
    pub protected_terms: &'a [String],
}

impl fmt::Debug for CleanupRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CleanupRequest")
            .field("input", &"<redacted>")
            .field("input_bytes", &self.input.len())
            .field("task", &self.task)
            .field("technical", &self.technical)
            .field("remove_fillers", &self.remove_fillers)
            .field("collapse_stutters", &self.collapse_stutters)
            .field("protected_terms_count", &self.protected_terms.len())
            .finish()
    }
}

/// Readiness state reported by a [`CleanupBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupAvailability {
    /// Backend is ready to run offline.
    Ready,
    /// A configured local model file is missing or not yet installed.
    ModelMissing,
    /// Backend is unavailable on this platform or runtime.
    Unavailable,
}

/// Typed backend failure. Contains no transcript text or filesystem paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupError {
    ModelMissing,
    Unavailable,
    TimedOut,
    Cancelled,
    Failed,
}

impl From<CleanupError> for TransformError {
    fn from(error: CleanupError) -> Self {
        match error {
            CleanupError::ModelMissing | CleanupError::Unavailable => Self::Unavailable,
            CleanupError::TimedOut => Self::TimedOut,
            CleanupError::Cancelled | CleanupError::Failed => Self::Failed,
        }
    }
}

/// Pluggable offline transcript cleanup backend.
pub trait CleanupBackend {
    /// Stable, non-sensitive backend identifier (e.g. `"rule-based"`, `"llama-cpp"`).
    fn name(&self) -> &'static str;

    /// Passive readiness check without triggering downloads or network access.
    fn availability(&self) -> CleanupAvailability;

    /// Run cleanup on `request` and return the candidate output.
    fn clean(&mut self, request: &CleanupRequest<'_>) -> Result<String, CleanupError>;
}

/// Metadata describing an optional local cleanup model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDescriptor {
    pub id: String,
    pub family: String,
    pub quantization: Option<String>,
    pub approx_size_mb: u32,
    pub local_only: bool,
}

/// Abstraction for optional local small-LLM cleanup backends (e.g. GGUF via
/// llama.cpp, candle, or ONNX Runtime).
pub trait ModelCleanupBackend {
    fn backend_name(&self) -> &'static str;
    fn descriptor(&self) -> &ModelDescriptor;
    fn is_model_installed(&self) -> bool;
    fn infer(&mut self, request: &CleanupRequest<'_>) -> Result<String, CleanupError>;
}

/// Adapts any [`ModelCleanupBackend`] to [`CleanupBackend`], ensuring missing
/// models always fail safely before inference is attempted.
#[derive(Debug)]
pub struct ModelBackendAdapter<M> {
    inner: M,
}

impl<M: ModelCleanupBackend> ModelBackendAdapter<M> {
    pub fn new(inner: M) -> Self {
        Self { inner }
    }

    pub fn inner(&self) -> &M {
        &self.inner
    }

    pub fn inner_mut(&mut self) -> &mut M {
        &mut self.inner
    }

    pub fn descriptor(&self) -> &ModelDescriptor {
        self.inner.descriptor()
    }
}

impl<M: ModelCleanupBackend> CleanupBackend for ModelBackendAdapter<M> {
    fn name(&self) -> &'static str {
        self.inner.backend_name()
    }

    fn availability(&self) -> CleanupAvailability {
        if !self.inner.descriptor().local_only {
            return CleanupAvailability::Unavailable;
        }
        if self.inner.is_model_installed() {
            CleanupAvailability::Ready
        } else {
            CleanupAvailability::ModelMissing
        }
    }

    fn clean(&mut self, request: &CleanupRequest<'_>) -> Result<String, CleanupError> {
        if !self.inner.descriptor().local_only {
            return Err(CleanupError::Unavailable);
        }
        if !self.inner.is_model_installed() {
            return Err(CleanupError::ModelMissing);
        }
        self.inner.infer(request)
    }
}

/// Built-in stub representing a configured local cleanup model that has not
/// been downloaded yet. Always reports [`CleanupAvailability::ModelMissing`]
/// and never accesses the network.
#[derive(Debug, Clone)]
pub struct MissingModelBackend {
    descriptor: ModelDescriptor,
}

impl MissingModelBackend {
    pub fn new(descriptor: ModelDescriptor) -> Self {
        Self { descriptor }
    }
}

impl ModelCleanupBackend for MissingModelBackend {
    fn backend_name(&self) -> &'static str {
        "local-model"
    }

    fn descriptor(&self) -> &ModelDescriptor {
        &self.descriptor
    }

    fn is_model_installed(&self) -> bool {
        false
    }

    fn infer(&mut self, _request: &CleanupRequest<'_>) -> Result<String, CleanupError> {
        Err(CleanupError::ModelMissing)
    }
}

/// Reason a candidate cleanup output was rejected by safety guardrails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionReason {
    EmptyOutput,
    ControlCharacters,
    LengthExceeded,
    RefusalOrPreamble,
    NumbersChanged,
}

/// Outcome status of one [`TranscriptCleaner`] invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupStatus {
    /// Safe opt-out (`CleanupMode::Off`); input returned untouched.
    Disabled,
    /// Cleanup ran and produced a validated updated transcript.
    Applied,
    /// Cleanup ran and the transcript was already clean.
    Unchanged,
    /// Input was empty, technical, or exceeded configured length limits.
    Skipped,
    /// Configured local model is not installed; original preserved verbatim.
    FallbackModelMissing,
    /// Backend is unavailable; original preserved verbatim.
    FallbackUnavailable,
    /// Backend exceeded its deadline; original preserved verbatim.
    FallbackTimedOut,
    /// Cleanup was cancelled; original preserved verbatim.
    FallbackCancelled,
    /// Backend failed; original preserved verbatim.
    FallbackFailed,
    /// Candidate output violated guardrails; original preserved verbatim.
    FallbackRejected(RejectionReason),
}

impl CleanupStatus {
    /// Whether this status represents a fail-open fallback to the original text.
    pub fn is_fallback(self) -> bool {
        matches!(
            self,
            Self::FallbackModelMissing
                | Self::FallbackUnavailable
                | Self::FallbackTimedOut
                | Self::FallbackCancelled
                | Self::FallbackFailed
                | Self::FallbackRejected(_)
        )
    }
}

/// Allowlisted, transcript-free diagnostic emitted for cleanup fallbacks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CleanupDiagnostic {
    code: &'static str,
    backend: &'static str,
    message: &'static str,
}

impl CleanupDiagnostic {
    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn backend(&self) -> &'static str {
        self.backend
    }

    pub fn user_message(&self) -> &'static str {
        self.message
    }
}

impl fmt::Display for CleanupDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "cleanup code={} backend={}", self.code, self.backend)
    }
}

impl fmt::Debug for CleanupDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Result of cleaning a transcript. Always carries usable text (falling back
/// to the verbatim original on any failure) and redacts text from `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct CleanupOutcome {
    text: String,
    status: CleanupStatus,
    backend: &'static str,
    preserved_original: bool,
    input_chars: usize,
    output_chars: usize,
}

impl CleanupOutcome {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn into_text(self) -> String {
        self.text
    }

    pub fn status(&self) -> CleanupStatus {
        self.status
    }

    pub fn backend(&self) -> &'static str {
        self.backend
    }

    pub fn preserved_original(&self) -> bool {
        self.preserved_original
    }

    pub fn input_chars(&self) -> usize {
        self.input_chars
    }

    pub fn output_chars(&self) -> usize {
        self.output_chars
    }

    /// Returns a redacted diagnostic when cleanup fell back to the original
    /// transcript because of an error, missing model or guardrail rejection.
    pub fn diagnostic(&self) -> Option<CleanupDiagnostic> {
        let (code, message) = match self.status {
            CleanupStatus::FallbackModelMissing => (
                "cleanup_model_missing",
                "The cleanup model is not installed. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackUnavailable => (
                "cleanup_unavailable",
                "Transcript cleanup is unavailable. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackTimedOut => (
                "cleanup_timed_out",
                "Transcript cleanup timed out. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackCancelled => (
                "cleanup_cancelled",
                "Transcript cleanup was cancelled. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackFailed => (
                "cleanup_failed",
                "Transcript cleanup failed. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackRejected(RejectionReason::EmptyOutput) => (
                "cleanup_rejected_empty",
                "Cleanup returned empty output. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackRejected(RejectionReason::ControlCharacters) => (
                "cleanup_rejected_control",
                "Cleanup output contained control characters. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackRejected(RejectionReason::LengthExceeded) => (
                "cleanup_rejected_length",
                "Cleanup output exceeded safe length limits. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackRejected(RejectionReason::RefusalOrPreamble) => (
                "cleanup_rejected_preamble",
                "Cleanup output looked like an assistant reply. Original transcript was preserved.",
            ),
            CleanupStatus::FallbackRejected(RejectionReason::NumbersChanged) => (
                "cleanup_rejected_numbers",
                "Cleanup altered numeric values. Original transcript was preserved.",
            ),
            CleanupStatus::Disabled
            | CleanupStatus::Applied
            | CleanupStatus::Unchanged
            | CleanupStatus::Skipped => return None,
        };
        Some(CleanupDiagnostic {
            code,
            backend: self.backend,
            message,
        })
    }
}

impl fmt::Debug for CleanupOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CleanupOutcome")
            .field("text", &"<redacted>")
            .field("status", &self.status)
            .field("backend", &self.backend)
            .field("preserved_original", &self.preserved_original)
            .field("input_chars", &self.input_chars)
            .field("output_chars", &self.output_chars)
            .finish()
    }
}

/// Validates a candidate cleanup output against safety guardrails.
pub fn validate_cleanup_output(
    input: &str,
    output: &str,
    task: &CleanupTask,
) -> Result<(), RejectionReason> {
    if output.trim().is_empty() {
        return Err(RejectionReason::EmptyOutput);
    }
    let has_forbidden_control = match task {
        CleanupTask::Polish => output.chars().any(char::is_control),
        CleanupTask::Rewrite { .. } => output.chars().any(|c| c.is_control() && c != '\n'),
    };
    if has_forbidden_control {
        return Err(RejectionReason::ControlCharacters);
    }

    let input_utf16 = input.encode_utf16().count();
    let output_utf16 = output.encode_utf16().count();
    let max_output_utf16 = match task {
        CleanupTask::Polish => input_utf16.saturating_mul(2).max(16),
        CleanupTask::Rewrite { .. } => (input_utf16.saturating_mul(3) + 80).min(2000),
    };
    if output_utf16 > max_output_utf16 {
        return Err(RejectionReason::LengthExceeded);
    }

    let lowered = output.trim_start().to_lowercase();
    const BLOCKED_PREFIXES: [&str; 7] = [
        "i'm sorry",
        "i cannot",
        "i can't",
        "as an ai",
        "here is the",
        "here's the",
        "sure, here",
    ];
    if BLOCKED_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
    {
        return Err(RejectionReason::RefusalOrPreamble);
    }

    if !numeric_tokens(input).eq(numeric_tokens(output)) {
        return Err(RejectionReason::NumbersChanged);
    }

    Ok(())
}

/// Portable coordinator that applies cleanup according to [`CleanupConfig`],
/// validates candidate output, and guarantees the original transcript is
/// preserved verbatim on opt-out, missing model, error, timeout, cancellation
/// or guardrail rejection.
pub struct TranscriptCleaner<B = RuleBasedCleanup> {
    config: CleanupConfig,
    rule_based: RuleBasedCleanup,
    model_backend: Option<B>,
}

impl Default for TranscriptCleaner<RuleBasedCleanup> {
    fn default() -> Self {
        Self::new(CleanupConfig::default())
    }
}

impl TranscriptCleaner<RuleBasedCleanup> {
    /// Create a cleaner using the built-in zero-download deterministic backend
    /// (or disabled when `config.mode == CleanupMode::Off`).
    pub fn new(config: CleanupConfig) -> Self {
        Self {
            config,
            rule_based: RuleBasedCleanup,
            model_backend: None,
        }
    }
}

impl<B: CleanupBackend> TranscriptCleaner<B> {
    /// Create a cleaner wired to an optional local model backend.
    pub fn with_model_backend(config: CleanupConfig, backend: B) -> Self {
        Self {
            config,
            rule_based: RuleBasedCleanup,
            model_backend: Some(backend),
        }
    }

    pub fn config(&self) -> &CleanupConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut CleanupConfig {
        &mut self.config
    }

    /// Passive readiness check for the currently configured mode.
    pub fn availability(&self) -> CleanupAvailability {
        match self.config.mode {
            CleanupMode::Off | CleanupMode::RuleBased => CleanupAvailability::Ready,
            CleanupMode::LocalModel => match &self.model_backend {
                Some(backend) => backend.availability(),
                None => CleanupAvailability::ModelMissing,
            },
        }
    }

    /// Polish a dictation transcript according to the current configuration.
    pub fn polish(&mut self, input: &str, technical: bool) -> CleanupOutcome {
        self.run(input, CleanupTask::Polish, technical)
    }

    /// Run an instruction-driven rewrite (compatible with `workflow::TransformBackend::rewrite`).
    pub fn rewrite(&mut self, input: &str, instructions: &str, technical: bool) -> CleanupOutcome {
        self.run(
            input,
            CleanupTask::Rewrite {
                instructions: instructions.to_owned(),
            },
            technical,
        )
    }

    /// Helper that bridges directly into [`crate::workflow::TransformBackend::rewrite`].
    pub fn rewrite_for_workflow(
        &mut self,
        input: &str,
        instructions: &str,
    ) -> Result<String, TransformError> {
        let outcome = self.rewrite(input, instructions, false);
        match outcome.status() {
            CleanupStatus::Applied | CleanupStatus::Unchanged => Ok(outcome.into_text()),
            CleanupStatus::Disabled
            | CleanupStatus::Skipped
            | CleanupStatus::FallbackModelMissing
            | CleanupStatus::FallbackUnavailable => Err(TransformError::Unavailable),
            CleanupStatus::FallbackTimedOut => Err(TransformError::TimedOut),
            CleanupStatus::FallbackCancelled
            | CleanupStatus::FallbackFailed
            | CleanupStatus::FallbackRejected(_) => Err(TransformError::Failed),
        }
    }

    /// Execute one cleanup request with full guardrails and fail-open recovery.
    pub fn run(&mut self, input: &str, task: CleanupTask, technical: bool) -> CleanupOutcome {
        let input_chars = input.chars().count();
        let preserve = |status: CleanupStatus, backend: &'static str| CleanupOutcome {
            text: input.to_owned(),
            status,
            backend,
            preserved_original: true,
            input_chars,
            output_chars: input_chars,
        };

        if self.config.mode == CleanupMode::Off {
            return preserve(CleanupStatus::Disabled, "disabled");
        }

        if input.trim().is_empty() || technical {
            let backend = match self.config.mode {
                CleanupMode::Off => "disabled",
                CleanupMode::RuleBased => self.rule_based.name(),
                CleanupMode::LocalModel => self
                    .model_backend
                    .as_ref()
                    .map_or("local-model", CleanupBackend::name),
            };
            return preserve(CleanupStatus::Skipped, backend);
        }

        let input_utf16 = input.encode_utf16().count();
        match &task {
            CleanupTask::Polish => {
                if input_utf16 > self.config.max_polish_utf16 {
                    let backend = match self.config.mode {
                        CleanupMode::Off => "disabled",
                        CleanupMode::RuleBased => self.rule_based.name(),
                        CleanupMode::LocalModel => self
                            .model_backend
                            .as_ref()
                            .map_or("local-model", CleanupBackend::name),
                    };
                    return preserve(CleanupStatus::Skipped, backend);
                }
            }
            CleanupTask::Rewrite { instructions } => {
                if instructions.trim().is_empty()
                    || instructions.encode_utf16().count() > self.config.max_instructions_utf16
                    || input_utf16 > self.config.max_rewrite_utf16
                    || contains_rewrite_technical_markers(input)
                {
                    let backend = match self.config.mode {
                        CleanupMode::Off => "disabled",
                        CleanupMode::RuleBased => self.rule_based.name(),
                        CleanupMode::LocalModel => self
                            .model_backend
                            .as_ref()
                            .map_or("local-model", CleanupBackend::name),
                    };
                    return preserve(CleanupStatus::Skipped, backend);
                }
            }
        }

        let request = CleanupRequest {
            input,
            task,
            technical,
            remove_fillers: self.config.remove_fillers,
            collapse_stutters: self.config.collapse_stutters,
            protected_terms: &self.config.protected_terms,
        };

        let (backend_name, result) = match self.config.mode {
            CleanupMode::Off => unreachable!(),
            CleanupMode::RuleBased => (self.rule_based.name(), self.rule_based.clean(&request)),
            CleanupMode::LocalModel => match self.model_backend.as_mut() {
                Some(backend) => {
                    let name = backend.name();
                    match backend.availability() {
                        CleanupAvailability::Ready => (name, backend.clean(&request)),
                        CleanupAvailability::ModelMissing => {
                            (name, Err(CleanupError::ModelMissing))
                        }
                        CleanupAvailability::Unavailable => (name, Err(CleanupError::Unavailable)),
                    }
                }
                None => ("local-model", Err(CleanupError::ModelMissing)),
            },
        };

        match result {
            Ok(raw_candidate) => {
                let candidate = raw_candidate.trim().to_owned();
                match validate_cleanup_output(input, &candidate, &request.task) {
                    Ok(()) => {
                        let unchanged = candidate == input;
                        let output_chars = candidate.chars().count();
                        CleanupOutcome {
                            text: candidate,
                            status: if unchanged {
                                CleanupStatus::Unchanged
                            } else {
                                CleanupStatus::Applied
                            },
                            backend: backend_name,
                            preserved_original: unchanged,
                            input_chars,
                            output_chars,
                        }
                    }
                    Err(reason) => preserve(CleanupStatus::FallbackRejected(reason), backend_name),
                }
            }
            Err(CleanupError::ModelMissing) => {
                preserve(CleanupStatus::FallbackModelMissing, backend_name)
            }
            Err(CleanupError::Unavailable) => {
                preserve(CleanupStatus::FallbackUnavailable, backend_name)
            }
            Err(CleanupError::TimedOut) => preserve(CleanupStatus::FallbackTimedOut, backend_name),
            Err(CleanupError::Cancelled) => {
                preserve(CleanupStatus::FallbackCancelled, backend_name)
            }
            Err(CleanupError::Failed) => preserve(CleanupStatus::FallbackFailed, backend_name),
        }
    }
}

impl<B: CleanupBackend> fmt::Debug for TranscriptCleaner<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptCleaner")
            .field("config", &self.config)
            .field(
                "model_backend",
                &self.model_backend.as_ref().map(CleanupBackend::name),
            )
            .finish()
    }
}

fn contains_rewrite_technical_markers(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '@' | '/' | '_' | '`'))
}

/// Zero-download, offline deterministic cleanup backend implemented in pure Rust.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuleBasedCleanup;

impl CleanupBackend for RuleBasedCleanup {
    fn name(&self) -> &'static str {
        "rule-based"
    }

    fn availability(&self) -> CleanupAvailability {
        CleanupAvailability::Ready
    }

    fn clean(&mut self, request: &CleanupRequest<'_>) -> Result<String, CleanupError> {
        if matches!(request.task, CleanupTask::Rewrite { .. }) {
            return Err(CleanupError::Unavailable);
        }
        if request.technical || request.input.trim().is_empty() {
            return Ok(request.input.to_owned());
        }
        Ok(deterministic_polish(
            request.input,
            request.remove_fillers,
            request.collapse_stutters,
            request.protected_terms,
        ))
    }
}

// Private-Use Area sentinels for masking protected spans so no regex or casing
// rule can ever touch URLs, emails, code spans, paths, numbers or custom terms.
const SENTINEL_START: char = '\u{E000}';
const SENTINEL_END: char = '\u{E001}';
const SENTINEL_DIGIT_BASE: u32 = 0xE010;

fn contains_sentinel_chars(text: &str) -> bool {
    text.chars().any(|c| matches!(c as u32, 0xE000..=0xE01F))
}

fn encode_sentinel(index: usize) -> String {
    let mut out = String::new();
    out.push(SENTINEL_START);
    let mut value = index;
    let mut nibbles = Vec::new();
    loop {
        nibbles.push((value & 0xF) as u32);
        value >>= 4;
        if value == 0 {
            break;
        }
    }
    for nibble in nibbles.into_iter().rev() {
        out.push(char::from_u32(SENTINEL_DIGIT_BASE + nibble).expect("valid PUA char"));
    }
    out.push(SENTINEL_END);
    out
}

fn mask_protected_spans(input: &str, protected_terms: &[String]) -> (String, Vec<String>) {
    static PROTECTED_SPAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"`[^`]+`",
            r"|https?://[^\s,.;:!?()\[\]{}<>]+",
            r"|www\.[^\s,.;:!?()\[\]{}<>]+",
            r"|\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b",
            r"|(?:[+−-]?[₹$£€]?|[₹$£€][+−-])[.,]?\d+(?:[.,:]\d+)*%?",
            r"|[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+",
            r"|[A-Za-z0-9]+(?:_[A-Za-z0-9]+)+",
            r"|[A-Za-z0-9]+(?:::[A-Za-z0-9]+)+",
        ))
        .expect("valid protected span regex")
    });

    let mut spans: Vec<(usize, usize)> = PROTECTED_SPAN
        .find_iter(input)
        .map(|m| (m.start(), m.end()))
        .collect();

    if !protected_terms.is_empty() {
        let mut sorted_terms: Vec<&str> = protected_terms
            .iter()
            .map(String::as_str)
            .filter(|t| !t.trim().is_empty())
            .collect();
        sorted_terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
        for term in sorted_terms {
            let pattern = format!(r"(?i)\b{}\b", regex::escape(term));
            if let Ok(re) = Regex::new(&pattern) {
                for m in re.find_iter(input) {
                    spans.push((m.start(), m.end()));
                }
            }
        }
    }

    if spans.is_empty() {
        return (input.to_owned(), Vec::new());
    }

    // Sort by start ascending, then longest span first, and keep non-overlapping spans.
    spans.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        if let Some(&(_, prev_end)) = merged.last()
            && start < prev_end
        {
            continue;
        }
        merged.push((start, end));
    }

    let mut masked = String::with_capacity(input.len());
    let mut stored = Vec::with_capacity(merged.len());
    let mut cursor = 0;
    for (start, end) in merged {
        masked.push_str(&input[cursor..start]);
        let idx = stored.len();
        stored.push(input[start..end].to_owned());
        masked.push_str(&encode_sentinel(idx));
        cursor = end;
    }
    masked.push_str(&input[cursor..]);
    (masked, stored)
}

fn unmask_protected_spans(text: &str, stored: &[String]) -> String {
    if stored.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == SENTINEL_START {
            let mut idx: usize = 0;
            let mut valid = false;
            while let Some(&next) = chars.peek() {
                chars.next();
                if next == SENTINEL_END {
                    valid = true;
                    break;
                }
                let code = next as u32;
                if (SENTINEL_DIGIT_BASE..SENTINEL_DIGIT_BASE + 16).contains(&code) {
                    idx = (idx << 4) | ((code - SENTINEL_DIGIT_BASE) as usize);
                } else {
                    valid = false;
                    break;
                }
            }
            if valid && let Some(original) = stored.get(idx) {
                out.push_str(original);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn deterministic_polish(
    input: &str,
    remove_fillers: bool,
    collapse_stutters: bool,
    protected_terms: &[String],
) -> String {
    if contains_sentinel_chars(input) {
        return input.to_owned();
    }

    let (masked, stored) = mask_protected_spans(input, protected_terms);
    let mut lines_out = Vec::new();

    for raw_line in masked.split('\n') {
        let mut s = collapse_horizontal_whitespace(raw_line.trim());
        if s.is_empty() {
            lines_out.push(String::new());
            continue;
        }
        if remove_fillers {
            let without = strip_fillers(&s);
            if !without.trim().is_empty() {
                s = without;
            }
        }
        if collapse_stutters {
            s = dedupe_adjacent_words(&s);
        }
        s = normalize_punctuation_spacing(&s);
        s = capitalize_pronoun_i(&s);
        s = capitalize_sentences(&s);
        s = ensure_terminal_punctuation(&s);
        lines_out.push(s);
    }

    let joined = lines_out.join("\n");
    let restored = unmask_protected_spans(&joined, &stored);
    if restored.trim().is_empty() {
        input.to_owned()
    } else {
        restored
    }
}

fn collapse_horizontal_whitespace(text: &str) -> String {
    static HSPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[ \t]+").expect("valid horizontal whitespace regex"));
    HSPACE.replace_all(text, " ").into_owned()
}

fn strip_fillers(text: &str) -> String {
    // 1. Parenthetical mid-sentence fillers: ", uh, " -> " "
    static MID_PAREN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i),\s*\b(?:um+|uh+|er|erm|ah)\b\s*,").expect("valid mid filler regex")
    });
    // 2. Leading fillers: "Um, " or "Uh "
    static LEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*\b(?:um+|uh+|er|erm|ah)\b(?:,\s*|\s+)")
            .expect("valid lead filler regex")
    });
    // 3. Trailing fillers: ", um" or " uh" (optionally before terminal punctuation)
    static TRAILING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:,\s*|\s+)\b(?:um+|uh+|er|erm|ah)\b([.!?]?)\s*$")
            .expect("valid trail filler regex")
    });
    // 4. Standalone inline fillers between words: "we should uh ship" -> "we should ship"
    static INLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\s+\b(?:um+|uh+|er|erm|ah)\b,?\s+").expect("valid inline filler regex")
    });

    let mut current = text.to_owned();
    loop {
        let next = MID_PAREN.replace_all(&current, " ").into_owned();
        let next = LEADING.replace(&next, "").into_owned();
        let next = TRAILING.replace(&next, "$1").into_owned();
        let next = INLINE.replace_all(&next, " ").into_owned();
        let next = collapse_horizontal_whitespace(next.trim());
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn dedupe_adjacent_words(text: &str) -> String {
    let tokens: Vec<&str> = text.split(' ').collect();
    if tokens.len() < 2 {
        return text.to_owned();
    }
    let mut out: Vec<&str> = Vec::with_capacity(tokens.len());
    for token in tokens {
        if let Some(&prev) = out.last()
            && is_plain_word(prev)
            && is_plain_word(token)
            && prev.eq_ignore_ascii_case(token)
            && !matches!(prev.to_ascii_lowercase().as_str(), "had" | "that")
        {
            continue;
        }
        out.push(token);
    }
    out.join(" ")
}

fn is_plain_word(token: &str) -> bool {
    !token.is_empty() && token.chars().all(char::is_alphabetic)
}

fn normalize_punctuation_spacing(text: &str) -> String {
    static SPACE_BEFORE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s+([.,!?;:])").expect("valid space-before regex"));
    static SPACE_AFTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"([,;:])(\p{L})").expect("valid space-after regex"));
    static DOUBLE_COMMA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r",\s*,").expect("valid double comma regex"));

    let s = SPACE_BEFORE.replace_all(text, "$1");
    let s = DOUBLE_COMMA.replace_all(&s, ",");
    let s = SPACE_AFTER.replace_all(&s, "$1 $2");
    collapse_horizontal_whitespace(s.trim())
}

fn capitalize_pronoun_i(text: &str) -> String {
    static STANDALONE_I: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\bi\b(?P<suffix>(?:['’](?:m|ve|ll|d))\b)?").expect("valid pronoun regex")
    });
    STANDALONE_I
        .replace_all(text, |caps: &regex::Captures<'_>| {
            if let Some(suffix) = caps.name("suffix") {
                format!("I{}", suffix.as_str())
            } else {
                "I".to_owned()
            }
        })
        .into_owned()
}

fn capitalize_sentences(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut capitalize_next = true;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == SENTINEL_START {
            // Copy sentinel verbatim and clear sentence-start flag so a
            // leading protected span (e.g. a URL) isn't followed by a capital.
            out.push(c);
            for next in chars.by_ref() {
                out.push(next);
                if next == SENTINEL_END {
                    break;
                }
            }
            capitalize_next = false;
            continue;
        }
        if capitalize_next && c.is_alphabetic() {
            out.extend(c.to_uppercase());
            capitalize_next = false;
        } else {
            out.push(c);
            if matches!(c, '.' | '!' | '?') {
                if chars.peek().is_some_and(|next| next.is_whitespace()) {
                    capitalize_next = true;
                }
            } else if !c.is_whitespace() && !matches!(c, '"' | '\'' | '(' | '[') {
                capitalize_next = false;
            }
        }
    }
    out
}

fn ensure_terminal_punctuation(text: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return String::new();
    }
    // Only add a period to multi-word prose that doesn't already end with
    // terminal punctuation.
    let word_count = trimmed.split_whitespace().count();
    if word_count < 2 {
        return trimmed.to_owned();
    }
    let last = trimmed.chars().last().unwrap();
    if matches!(last, '.' | '!' | '?' | ':' | ';' | '…') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}
