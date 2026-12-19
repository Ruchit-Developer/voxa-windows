//! Portable shared integration router for CLI, local HTTP API and MCP JSON-RPC.
//!
//! All external integration surfaces route through [`IntegrationService`],
//! sharing `voxa-core`'s [`ImportWorkflow`] and [`workflow`] contracts while
//! keeping external integration handling strictly separated from private speech
//! worker IPC.
//!
//! # Local access controls
//!
//! - No history, microphone, clipboard or settings endpoints are exposed.
//! - Audio file tools (`transcribe`, `meeting`) are disabled unless an explicit
//!   `audio_dir` is configured, and every path is canonicalized and verified to
//!   stay inside `audio_dir` with an allowlisted audio extension.
//! - HTTP requests enforce bounded header/body sizes, reject `Transfer-Encoding`
//!   and ambiguous `Content-Length`, validate local `Host` headers, and support
//!   private `0600` Unix sockets (legacy default) or loopback-only listeners
//!   with constant-time bearer-token verification.
//! - `Debug` implementations redact transcripts, audio paths and bearer tokens.

mod http;
mod json;

use crate::{
    AppError, ImportAudioSource, ImportBackend, ImportBackendError, ImportError, ImportRequest,
    ImportWorkflow, ModelSelection,
    workflow::{OutputMode, Rule, StyleFormatter, TransformBackend, TransformError, Workflow},
};
use regex::Regex;
use std::{
    collections::HashSet,
    fmt, fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{Condvar, LazyLock, Mutex},
    time::{Duration, Instant},
};

#[cfg(unix)]
pub use http::bind_private_unix_socket;
pub use http::{
    AccessPolicy, HttpRequest, HttpResponse, read_http_request, validate_loopback_addr,
};
pub use json::{JsonNumber, JsonParseError, JsonValue, parse_json_slice, parse_json_str};

/// Maximum HTTP body, MCP JSON-RPC line and CLI stdin text size (1 MiB).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Maximum HTTP header block size (8 KiB).
pub const MAX_HEADER_BYTES: usize = 8192;
/// Default maximum in-flight integration calls per service instance.
pub const DEFAULT_MAX_CONCURRENT: usize = 4;
/// Default maximum waiting requests before rejecting with `Overloaded`.
pub const DEFAULT_MAX_QUEUED: usize = 64;

/// Supported audio file extensions for shared-directory transcription.
pub const ALLOWED_AUDIO_EXTENSIONS: &[&str] =
    &["wav", "aiff", "aif", "mp3", "m4a", "flac", "caf", "aac"];

/// Supported MCP protocol versions, matching legacy negotiation order.
pub const SUPPORTED_MCP_VERSIONS: &[&str] =
    &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
/// Default MCP protocol version when the client omits or sends an unknown one.
pub const DEFAULT_MCP_VERSION: &str = "2025-06-18";

/// Help text matching the legacy CLI contract.
pub const CLI_HELP: &str = "Voxa local tools
  voxa cleanup 'text'
  voxa summarize 'transcript'
  voxa transcribe FILE [parakeet|base|small] [auto|en|es|…]
  voxa meeting FILE [parakeet|base|small] [auto|en|es|…]
  voxa serve [--audio-dir DIRECTORY]
  voxa mcp [--audio-dir DIRECTORY]
Use - to read text from stdin. API and MCP only accept audio inside an explicitly shared directory.";

/// Safe, redacted integration error. No variant carries transcripts, tokens or
/// filesystem paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationError {
    InvalidInput(&'static str),
    UnknownOperation,
    AudioDisabled,
    AudioUnavailable,
    AudioOutsideRoot,
    UnsupportedAudioFormat,
    PayloadTooLarge,
    Unauthorized,
    NonLoopbackAddress,
    WorkerUnavailable,
    WorkerDisconnected,
    WorkerTimeout,
    ModelUnavailable,
    Cancelled,
    Overloaded,
    Internal,
}

impl IntegrationError {
    /// Stable, user-facing error message compatible with legacy clients.
    pub const fn public_message(self) -> &'static str {
        match self {
            Self::InvalidInput(msg) => msg,
            Self::UnknownOperation => "Unknown operation",
            Self::AudioDisabled => "Audio access disabled. Supply --audio-dir.",
            Self::AudioUnavailable => "Audio file unavailable",
            Self::AudioOutsideRoot => "Audio file outside shared folder",
            Self::UnsupportedAudioFormat => "Expected an audio file",
            Self::PayloadTooLarge => "Request too large",
            Self::Unauthorized => "Unauthorized",
            Self::NonLoopbackAddress => "Only loopback addresses are allowed",
            Self::WorkerUnavailable => "Speech worker unavailable",
            Self::WorkerDisconnected => "Speech worker disconnected",
            Self::WorkerTimeout => "Speech worker timed out",
            Self::ModelUnavailable => "Speech model unavailable",
            Self::Cancelled => "Request cancelled",
            Self::Overloaded => "Too many concurrent requests",
            Self::Internal => "Internal error",
        }
    }

    /// HTTP status code and reason phrase for this error.
    pub const fn http_status(self) -> (u16, &'static str) {
        match self {
            Self::Unauthorized => (401, "Unauthorized"),
            Self::NonLoopbackAddress => (403, "Forbidden"),
            Self::PayloadTooLarge => (413, "Payload Too Large"),
            Self::WorkerUnavailable
            | Self::WorkerDisconnected
            | Self::WorkerTimeout
            | Self::ModelUnavailable
            | Self::Overloaded => (503, "Service Unavailable"),
            Self::Internal => (500, "Internal Server Error"),
            Self::InvalidInput(_)
            | Self::UnknownOperation
            | Self::AudioDisabled
            | Self::AudioUnavailable
            | Self::AudioOutsideRoot
            | Self::UnsupportedAudioFormat
            | Self::Cancelled => (400, "Bad Request"),
        }
    }
}

impl fmt::Display for IntegrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.public_message())
    }
}

impl std::error::Error for IntegrationError {}

impl From<ImportError> for IntegrationError {
    fn from(error: ImportError) -> Self {
        match error {
            ImportError::Cancelled => Self::Cancelled,
            ImportError::MalformedInput => Self::InvalidInput("Audio file is malformed"),
            ImportError::UnsupportedFormat => Self::UnsupportedAudioFormat,
            ImportError::Io => Self::AudioUnavailable,
            ImportError::Exhausted => Self::Internal,
            ImportError::Backend(backend) => match backend {
                ImportBackendError::Unavailable => Self::WorkerUnavailable,
                ImportBackendError::Disconnected => Self::WorkerDisconnected,
                ImportBackendError::Timeout => Self::WorkerTimeout,
                ImportBackendError::Rejected => Self::ModelUnavailable,
                ImportBackendError::Cancelled => Self::Cancelled,
            },
        }
    }
}

/// Validated speech recognition options for `transcribe` and `meeting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscribeOptions {
    pub model: ModelSelection,
    pub language: Option<String>,
}

/// Output of `cleanup`. `Debug` output redacts text.
#[derive(Clone, PartialEq, Eq)]
pub struct CleanupOutput {
    pub text: String,
    pub model_used: bool,
}

impl fmt::Debug for CleanupOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CleanupOutput")
            .field("text", &"<redacted>")
            .field("model_used", &self.model_used)
            .finish()
    }
}

/// Output of `transcribe`. `Debug` output redacts transcript text.
#[derive(Clone, PartialEq)]
pub struct TranscribeOutput {
    pub text: String,
    pub raw: String,
    pub language: String,
    pub seconds: f64,
}

impl fmt::Debug for TranscribeOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TranscribeOutput")
            .field("text", &"<redacted>")
            .field("raw", &"<redacted>")
            .field("language", &self.language)
            .field("seconds", &self.seconds)
            .finish()
    }
}

/// One diarized turn in a meeting report. `Debug` output redacts text.
#[derive(Clone, PartialEq, Eq)]
pub struct MeetingTurn {
    pub start_ms: usize,
    pub speaker: Option<usize>,
    pub text: String,
}

impl fmt::Debug for MeetingTurn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingTurn")
            .field("start_ms", &self.start_ms)
            .field("speaker", &self.speaker)
            .field("text", &"<redacted>")
            .finish()
    }
}

/// Output of `meeting`. `Debug` output redacts turns and summary.
#[derive(Clone, PartialEq)]
pub struct MeetingOutput {
    pub turns: Vec<MeetingTurn>,
    pub summary: String,
    pub seconds: f64,
}

impl fmt::Debug for MeetingOutput {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingOutput")
            .field("turns_count", &self.turns.len())
            .field("summary", &"<redacted>")
            .field("seconds", &self.seconds)
            .finish()
    }
}

/// Optional shared workflow formatting and vocabulary rules applied to
/// transcriptions and cleanup output.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct IntegrationWorkflowConfig {
    pub mode: OutputMode,
    pub workflow: Workflow,
    pub dictionary: Vec<Rule>,
}

impl fmt::Debug for IntegrationWorkflowConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IntegrationWorkflowConfig")
            .field("mode", &self.mode)
            .field("dictionary_count", &self.dictionary.len())
            .finish()
    }
}

/// Service boundary supplied by the desktop/worker host to [`IntegrationService`].
///
/// Implementations wire local audio decoding (`voxa-audio`) and the speech
/// client (`voxa-speech-client`) without exposing private worker IPC to
/// external CLI/HTTP/MCP callers.
pub trait IntegrationBackend: Send + Sync {
    /// Whether the underlying speech worker is currently ready.
    fn is_ready(&self) -> bool {
        true
    }

    /// Run local prose cleanup on English text.
    fn cleanup(&self, text: &str) -> Result<CleanupOutput, IntegrationError>;

    /// Open a validated audio file inside the shared directory as a streaming
    /// normalized [`ImportAudioSource`] for [`ImportWorkflow`].
    fn open_audio_source(
        &self,
        path: &Path,
    ) -> Result<Box<dyn ImportAudioSource>, IntegrationError>;

    /// Create an [`ImportBackend`] handle for one [`ImportWorkflow`] run.
    fn create_import_backend(&self) -> Result<Box<dyn ImportBackend>, IntegrationError>;

    /// Run a meeting transcription (optionally with speaker diarization).
    fn transcribe_meeting(
        &self,
        path: &Path,
        options: &TranscribeOptions,
        speakers: bool,
    ) -> Result<MeetingOutput, IntegrationError>;
}

/// Concurrency and size limits for [`IntegrationService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceLimits {
    pub max_concurrent: usize,
    pub max_queued: usize,
    pub max_body_bytes: usize,
    pub queue_timeout: Duration,
}

impl Default for ServiceLimits {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            max_queued: DEFAULT_MAX_QUEUED,
            max_body_bytes: MAX_BODY_BYTES,
            queue_timeout: Duration::from_secs(30),
        }
    }
}

struct ConcurrencyState {
    active: usize,
    queued: usize,
}

struct ConcurrencyLimiter {
    max_concurrent: usize,
    max_queued: usize,
    timeout: Duration,
    state: Mutex<ConcurrencyState>,
    condvar: Condvar,
}

impl ConcurrencyLimiter {
    fn new(max_concurrent: usize, max_queued: usize, timeout: Duration) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            max_queued,
            timeout,
            state: Mutex::new(ConcurrencyState {
                active: 0,
                queued: 0,
            }),
            condvar: Condvar::new(),
        }
    }

    fn acquire(&self) -> Result<ConcurrencyPermit<'_>, IntegrationError> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.active < self.max_concurrent {
            guard.active += 1;
            return Ok(ConcurrencyPermit { limiter: self });
        }
        if guard.queued >= self.max_queued {
            return Err(IntegrationError::Overloaded);
        }
        guard.queued += 1;
        let deadline = Instant::now() + self.timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                guard.queued -= 1;
                return Err(IntegrationError::Overloaded);
            }
            let wait = deadline.saturating_duration_since(now);
            let (next_guard, result) = self
                .condvar
                .wait_timeout(guard, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
            if guard.active < self.max_concurrent {
                guard.queued -= 1;
                guard.active += 1;
                return Ok(ConcurrencyPermit { limiter: self });
            }
            if result.timed_out() {
                guard.queued -= 1;
                return Err(IntegrationError::Overloaded);
            }
        }
    }

    fn release(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active = guard.active.saturating_sub(1);
        self.condvar.notify_one();
    }
}

struct ConcurrencyPermit<'a> {
    limiter: &'a ConcurrencyLimiter,
}

impl Drop for ConcurrencyPermit<'_> {
    fn drop(&mut self) {
        self.limiter.release();
    }
}

/// Shared, thread-safe router for CLI, HTTP and MCP integration requests.
pub struct IntegrationService<B: IntegrationBackend> {
    backend: B,
    audio_dir: Option<PathBuf>,
    access_policy: AccessPolicy,
    workflow: Option<IntegrationWorkflowConfig>,
    limits: ServiceLimits,
    limiter: ConcurrencyLimiter,
    server_version: String,
}

impl<B: IntegrationBackend> fmt::Debug for IntegrationService<B> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IntegrationService")
            .field("audio_enabled", &self.audio_dir.is_some())
            .field("access_policy", &self.access_policy)
            .field("workflow", &self.workflow)
            .field("limits", &self.limits)
            .field("server_version", &self.server_version)
            .finish()
    }
}

impl<B: IntegrationBackend> IntegrationService<B> {
    /// Create a new integration service with default limits and Unix-socket
    /// local access policy.
    pub fn new(backend: B, audio_dir: Option<PathBuf>) -> Result<Self, IntegrationError> {
        let canonical_dir = match audio_dir {
            None => None,
            Some(dir) => {
                let canonical = fs::canonicalize(dir)
                    .map_err(|_| IntegrationError::InvalidInput("Expected a directory"))?;
                if !canonical.is_dir() {
                    return Err(IntegrationError::InvalidInput("Expected a directory"));
                }
                Some(canonical)
            }
        };
        let limits = ServiceLimits::default();
        let limiter = ConcurrencyLimiter::new(
            limits.max_concurrent,
            limits.max_queued,
            limits.queue_timeout,
        );
        Ok(Self {
            backend,
            audio_dir: canonical_dir,
            access_policy: AccessPolicy::unix_socket(),
            workflow: None,
            limits,
            limiter,
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }

    pub fn with_access_policy(mut self, policy: AccessPolicy) -> Self {
        self.access_policy = policy;
        self
    }

    pub fn with_workflow(mut self, workflow: IntegrationWorkflowConfig) -> Self {
        self.workflow = Some(workflow);
        self
    }

    pub fn with_limits(mut self, limits: ServiceLimits) -> Self {
        self.limiter = ConcurrencyLimiter::new(
            limits.max_concurrent,
            limits.max_queued,
            limits.queue_timeout,
        );
        self.limits = limits;
        self
    }

    pub fn audio_enabled(&self) -> bool {
        self.audio_dir.is_some()
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Execute one named tool (`summarize`, `cleanup`, `transcribe`, `meeting`)
    /// using the shared validation, access-control and workflow pipeline.
    pub fn call_tool(&self, name: &str, args: &JsonValue) -> Result<JsonValue, IntegrationError> {
        self.call_tool_with_root(name, args, self.audio_dir.as_deref())
    }

    fn call_tool_with_root(
        &self,
        name: &str,
        args: &JsonValue,
        audio_root: Option<&Path>,
    ) -> Result<JsonValue, IntegrationError> {
        match name {
            "summarize" => {
                let text = required_nonempty_str(args, "text")?;
                let _permit = self.limiter.acquire()?;
                let summary = summarize(text);
                Ok(JsonValue::object(vec![(
                    "summary",
                    JsonValue::String(summary),
                )]))
            }
            "cleanup" => {
                let text = required_nonempty_str(args, "text")?;
                let _permit = self.limiter.acquire()?;
                let mut cleaned = self.backend.cleanup(text)?;
                if let Some(cfg) = &self.workflow {
                    cleaned.text = apply_integration_workflow(&cleaned.text, cfg);
                }
                Ok(JsonValue::object(vec![
                    ("text", JsonValue::String(cleaned.text)),
                    ("model_used", JsonValue::Bool(cleaned.model_used)),
                ]))
            }
            "transcribe" | "meeting" => {
                let root = audio_root.ok_or(IntegrationError::AudioDisabled)?;
                let speakers = parse_speakers_option(name, args)?;
                let options = parse_transcribe_options(args)?;
                let file_arg = required_nonempty_str(args, "file")?;
                let path = resolve_audio_path(root, file_arg)?;

                let _permit = self.limiter.acquire()?;
                if name == "meeting" {
                    let mut report = self.backend.transcribe_meeting(&path, &options, speakers)?;
                    if report.summary.is_empty() && !report.turns.is_empty() {
                        let combined = report
                            .turns
                            .iter()
                            .map(|turn| turn.text.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        report.summary = summarize(&combined);
                    }
                    let turns = report
                        .turns
                        .into_iter()
                        .map(|turn| {
                            let speaker = match turn.speaker {
                                Some(id) => JsonValue::int(id as i64),
                                None => JsonValue::Null,
                            };
                            JsonValue::object(vec![
                                ("start_ms", JsonValue::int(turn.start_ms as i64)),
                                ("speaker", speaker),
                                ("text", JsonValue::String(turn.text)),
                            ])
                        })
                        .collect();
                    return Ok(JsonValue::object(vec![
                        ("turns", JsonValue::Array(turns)),
                        ("summary", JsonValue::String(report.summary)),
                        ("seconds", JsonValue::float(report.seconds)),
                    ]));
                }

                let output = self.run_transcribe_workflow(&path, options)?;
                Ok(JsonValue::object(vec![
                    ("text", JsonValue::String(output.text)),
                    ("raw", JsonValue::String(output.raw)),
                    ("language", JsonValue::String(output.language)),
                    ("seconds", JsonValue::float(output.seconds)),
                ]))
            }
            _ => Err(IntegrationError::UnknownOperation),
        }
    }

    fn run_transcribe_workflow(
        &self,
        path: &Path,
        options: TranscribeOptions,
    ) -> Result<TranscribeOutput, IntegrationError> {
        let mut source = self.backend.open_audio_source(path)?;
        let mut import_backend = self.backend.create_import_backend()?;
        let mut workflow = ImportWorkflow::new();
        let imported = workflow.import(
            &mut *source,
            &mut *import_backend,
            ImportRequest {
                model: options.model,
                language: options.language.clone(),
                live_preview: false,
            },
            &|| false,
            &mut |_| {},
        )?;
        let raw = imported.text;
        let language = imported.language.or(options.language).unwrap_or_default();
        let is_english = language.is_empty() || language == "en";
        let mut text = if is_english {
            self.backend.cleanup(&raw)?.text
        } else {
            raw.clone()
        };
        if let Some(cfg) = &self.workflow {
            if is_english {
                text = apply_integration_workflow(&text, cfg);
            } else {
                text = crate::workflow::rewrite(&text, &cfg.dictionary, &[]);
            }
        }
        Ok(TranscribeOutput {
            text,
            raw,
            language,
            seconds: imported.audio_info.duration.as_secs_f64(),
        })
    }

    /// Handle one parsed [`HttpRequest`] with local access controls and exact
    /// response formatting.
    pub fn handle_http(&self, request: &HttpRequest) -> HttpResponse {
        if let Err(err) = self.access_policy.authorize(request) {
            let (code, reason) = err.http_status();
            return HttpResponse::error(code, reason, err.public_message());
        }
        if request.method == "GET" && request.path == "/v1/health" {
            let body = JsonValue::object(vec![
                ("ready", JsonValue::Bool(self.backend.is_ready())),
                ("audio", JsonValue::Bool(self.audio_dir.is_some())),
            ])
            .to_json_string();
            return HttpResponse::ok(body);
        }
        if request.method != "POST" {
            return HttpResponse::error(400, "Bad Request", "Use POST");
        }
        let Some(name) = request.path.strip_prefix("/v1/") else {
            return HttpResponse::error(400, "Bad Request", "Invalid endpoint");
        };
        if name.is_empty() || name.contains('/') {
            return HttpResponse::error(400, "Bad Request", "Invalid endpoint");
        }
        let args = match parse_json_slice(&request.body) {
            Ok(value) => value,
            Err(_) => {
                return HttpResponse::error(400, "Bad Request", "Invalid JSON");
            }
        };
        match self.call_tool(name, &args) {
            Ok(value) => HttpResponse::ok(value.to_json_string()),
            Err(err) => {
                let (code, reason) = err.http_status();
                HttpResponse::error(code, reason, err.public_message())
            }
        }
    }

    /// Read one HTTP/1.1 request from `stream`, route it and write the JSON
    /// HTTP/1.1 response back to `stream`.
    pub fn handle_http_stream(&self, stream: &mut (impl Read + Write)) -> io::Result<HttpResponse> {
        let response = match read_http_request(stream, self.limits.max_body_bytes) {
            Ok(request) => self.handle_http(&request),
            Err(err) => {
                let (code, reason) = err.http_status();
                HttpResponse::error(code, reason, err.public_message())
            }
        };
        let bytes = response.to_bytes();
        stream.write_all(&bytes)?;
        stream.flush()?;
        Ok(response)
    }

    /// Handle one decoded MCP JSON-RPC 2.0 request. Returns `None` for
    /// notifications (messages without an `"id"` field).
    pub fn handle_mcp_value(&self, request: &JsonValue) -> Option<JsonValue> {
        let id = request.get("id").cloned().unwrap_or(JsonValue::Null);
        let rpc_error = |code: i64, message: &str| {
            JsonValue::object(vec![
                ("jsonrpc", JsonValue::String("2.0".to_owned())),
                ("id", id.clone()),
                (
                    "error",
                    JsonValue::object(vec![
                        ("code", JsonValue::int(code)),
                        ("message", JsonValue::String(message.to_owned())),
                    ]),
                ),
            ])
        };
        if request.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0")
            || request.get("method").and_then(JsonValue::as_str).is_none()
        {
            return Some(rpc_error(-32600, "Invalid request"));
        }
        // Notifications omit `id` and expect no reply.
        request.get("id")?;
        let method = request.get("method").and_then(JsonValue::as_str)?;
        let params = request.get("params").unwrap_or(&JsonValue::Null);

        let result = match method {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(JsonValue::as_str)
                    .filter(|v| SUPPORTED_MCP_VERSIONS.contains(v))
                    .unwrap_or(DEFAULT_MCP_VERSION);
                JsonValue::object(vec![
                    ("protocolVersion", JsonValue::String(version.to_owned())),
                    (
                        "capabilities",
                        JsonValue::object(vec![("tools", JsonValue::Object(Vec::new()))]),
                    ),
                    (
                        "serverInfo",
                        JsonValue::object(vec![
                            ("name", JsonValue::String("voxa".to_owned())),
                            ("version", JsonValue::String(self.server_version.clone())),
                        ]),
                    ),
                ])
            }
            "ping" => JsonValue::Object(Vec::new()),
            "tools/list" => JsonValue::object(vec![(
                "tools",
                JsonValue::Array(mcp_tool_descriptions(self.audio_dir.is_some())),
            )]),
            "tools/call" => {
                let Some(tool_name) = params.get("name").and_then(JsonValue::as_str) else {
                    return Some(rpc_error(-32602, "Missing tool name"));
                };
                let arguments = params.get("arguments").unwrap_or(&JsonValue::Null);
                let (failed, text) = match self.call_tool(tool_name, arguments) {
                    Ok(value) => (false, value.to_json_string()),
                    Err(err) => (true, err.public_message().to_owned()),
                };
                JsonValue::object(vec![
                    ("isError", JsonValue::Bool(failed)),
                    (
                        "content",
                        JsonValue::Array(vec![JsonValue::object(vec![
                            ("type", JsonValue::String("text".to_owned())),
                            ("text", JsonValue::String(text)),
                        ])]),
                    ),
                ])
            }
            _ => return Some(rpc_error(-32601, "Method not found")),
        };

        Some(JsonValue::object(vec![
            ("jsonrpc", JsonValue::String("2.0".to_owned())),
            ("id", id),
            ("result", result),
        ]))
    }

    /// Handle one newline-delimited MCP JSON-RPC request frame.
    pub fn handle_mcp_line(&self, line: &[u8]) -> Result<Option<String>, IntegrationError> {
        if line.len() > self.limits.max_body_bytes {
            return Err(IntegrationError::PayloadTooLarge);
        }
        let reply = match parse_json_slice(line) {
            Ok(value) => self.handle_mcp_value(&value),
            Err(_) => Some(JsonValue::object(vec![
                ("jsonrpc", JsonValue::String("2.0".to_owned())),
                ("id", JsonValue::Null),
                (
                    "error",
                    JsonValue::object(vec![
                        ("code", JsonValue::int(-32700)),
                        ("message", JsonValue::String("Parse error".to_owned())),
                    ]),
                ),
            ])),
        };
        Ok(reply.map(|value| value.to_json_string()))
    }

    /// Run a newline-delimited MCP JSON-RPC session over `input` and `output`.
    pub fn serve_mcp(
        &self,
        mut input: impl BufRead,
        mut output: impl Write,
    ) -> Result<(), IntegrationError> {
        let limit = self.limits.max_body_bytes as u64;
        loop {
            let mut line = Vec::new();
            let read = input
                .by_ref()
                .take(limit + 1)
                .read_until(b'\n', &mut line)
                .map_err(|_| IntegrationError::Internal)?;
            if read == 0 {
                break;
            }
            if line.len() as u64 > limit {
                return Err(IntegrationError::PayloadTooLarge);
            }
            if let Some(reply) = self.handle_mcp_line(&line)? {
                writeln!(output, "{reply}").map_err(|_| IntegrationError::Internal)?;
                output.flush().map_err(|_| IntegrationError::Internal)?;
            }
        }
        Ok(())
    }

    /// Parse and execute a headless CLI command (`args` excluding argv[0]).
    pub fn execute_cli(
        &self,
        args: &[String],
        stdin: &mut impl Read,
    ) -> Result<CliOutcome, IntegrationError> {
        let Some(command) = args.first().map(String::as_str) else {
            return Ok(CliOutcome::NotHandled);
        };
        match command {
            "--help" | "-h" | "help" => Ok(CliOutcome::Help(CLI_HELP)),
            "serve" | "mcp" => {
                let root = match &args[1..] {
                    [] => None,
                    [flag, path] if flag == "--audio-dir" => {
                        let canonical = fs::canonicalize(path)
                            .map_err(|_| IntegrationError::InvalidInput("Expected a directory"))?;
                        if !canonical.is_dir() {
                            return Err(IntegrationError::InvalidInput("Expected a directory"));
                        }
                        Some(canonical)
                    }
                    _ => return Err(IntegrationError::InvalidInput(CLI_HELP)),
                };
                if command == "serve" {
                    Ok(CliOutcome::Serve { audio_dir: root })
                } else {
                    Ok(CliOutcome::Mcp { audio_dir: root })
                }
            }
            "cleanup" | "summarize" | "transcribe" | "meeting" => {
                let Some(arg) = args.get(1) else {
                    return Err(IntegrationError::InvalidInput(CLI_HELP));
                };
                if matches!(command, "transcribe" | "meeting") {
                    if args.len() > 4 {
                        return Err(IntegrationError::InvalidInput(CLI_HELP));
                    }
                    let path =
                        fs::canonicalize(arg).map_err(|_| IntegrationError::AudioUnavailable)?;
                    let parent = path.parent().ok_or(IntegrationError::AudioUnavailable)?;
                    let file_name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .ok_or(IntegrationError::AudioUnavailable)?;
                    let mut entries =
                        vec![("file".to_owned(), JsonValue::String(file_name.to_owned()))];
                    if let Some(model) = args.get(2) {
                        entries.push(("model".to_owned(), JsonValue::String(model.clone())));
                    }
                    if let Some(language) = args.get(3) {
                        entries.push(("language".to_owned(), JsonValue::String(language.clone())));
                    }
                    let value = self.call_tool_with_root(
                        command,
                        &JsonValue::Object(entries),
                        Some(parent),
                    )?;
                    Ok(CliOutcome::Json(value.to_json_string()))
                } else {
                    let mut text = args[1..].join(" ");
                    if arg == "-" {
                        if args.len() != 2 {
                            return Err(IntegrationError::InvalidInput(
                                "Use - alone to read standard input",
                            ));
                        }
                        text.clear();
                        let limit = self.limits.max_body_bytes as u64;
                        stdin
                            .take(limit + 1)
                            .read_to_string(&mut text)
                            .map_err(|_| IntegrationError::InvalidInput("Invalid UTF-8 input"))?;
                    }
                    if text.len() > self.limits.max_body_bytes {
                        return Err(IntegrationError::PayloadTooLarge);
                    }
                    let value = self.call_tool(
                        command,
                        &JsonValue::object(vec![("text", JsonValue::String(text))]),
                    )?;
                    Ok(CliOutcome::Json(value.to_json_string()))
                }
            }
            _ => Ok(CliOutcome::NotHandled),
        }
    }
}

/// Outcome of executing a CLI invocation through [`IntegrationService::execute_cli`].
#[derive(Clone, PartialEq, Eq)]
pub enum CliOutcome {
    /// Arguments did not match an integration subcommand (launch desktop GUI).
    NotHandled,
    /// Help text to print to stdout.
    Help(&'static str),
    /// JSON result to print to stdout.
    Json(String),
    /// Caller should start the local HTTP server with the validated audio dir.
    Serve { audio_dir: Option<PathBuf> },
    /// Caller should start the MCP stdio server with the validated audio dir.
    Mcp { audio_dir: Option<PathBuf> },
}

impl fmt::Debug for CliOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHandled => formatter.write_str("NotHandled"),
            Self::Help(_) => formatter.write_str("Help(<help>)"),
            Self::Json(_) => formatter.write_str("Json(<redacted>)"),
            Self::Serve { audio_dir } => formatter
                .debug_struct("Serve")
                .field("audio_enabled", &audio_dir.is_some())
                .finish(),
            Self::Mcp { audio_dir } => formatter
                .debug_struct("Mcp")
                .field("audio_enabled", &audio_dir.is_some())
                .finish(),
        }
    }
}

/// Canonicalize `name` under `root` and enforce shared-directory containment
/// and allowlisted audio extensions.
pub fn resolve_audio_path(root: &Path, name: &str) -> Result<PathBuf, IntegrationError> {
    if name.trim().is_empty() || name.contains('\0') {
        return Err(IntegrationError::InvalidInput("Missing input"));
    }
    let canonical_root = fs::canonicalize(root).map_err(|_| IntegrationError::AudioUnavailable)?;
    let path = canonical_root
        .join(name)
        .canonicalize()
        .map_err(|_| IntegrationError::AudioUnavailable)?;
    if !path.starts_with(&canonical_root) || !path.is_file() {
        return Err(IntegrationError::AudioOutsideRoot);
    }
    let ext = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !ALLOWED_AUDIO_EXTENSIONS.contains(&ext.as_str()) {
        return Err(IntegrationError::UnsupportedAudioFormat);
    }
    Ok(path)
}

/// MCP tool descriptors matching the legacy schema exactly.
pub fn mcp_tool_descriptions(audio: bool) -> Vec<JsonValue> {
    let mut tools = Vec::new();
    for (name, desc) in [
        ("cleanup", "Clean English dictation locally"),
        ("summarize", "Extract highlights, decisions and follow-ups"),
        ("transcribe", "Transcribe a shared audio file"),
        (
            "meeting",
            "Transcribe a shared meeting with numbered speakers and summary",
        ),
    ] {
        let is_file = matches!(name, "meeting" | "transcribe");
        if is_file && !audio {
            continue;
        }
        let mut props = if is_file {
            vec![
                (
                    "file".to_owned(),
                    JsonValue::object(vec![
                        ("type", JsonValue::String("string".to_owned())),
                        (
                            "description",
                            JsonValue::String(
                                "Path relative to the shared audio directory".to_owned(),
                            ),
                        ),
                    ]),
                ),
                (
                    "model".to_owned(),
                    JsonValue::object(vec![
                        ("type", JsonValue::String("string".to_owned())),
                        (
                            "enum",
                            JsonValue::Array(vec![
                                JsonValue::String("parakeet".to_owned()),
                                JsonValue::String("base".to_owned()),
                                JsonValue::String("small".to_owned()),
                            ]),
                        ),
                    ]),
                ),
                (
                    "language".to_owned(),
                    JsonValue::object(vec![("type", JsonValue::String("string".to_owned()))]),
                ),
            ]
        } else {
            vec![(
                "text".to_owned(),
                JsonValue::object(vec![("type", JsonValue::String("string".to_owned()))]),
            )]
        };
        if name == "meeting" {
            props.push((
                "speakers".to_owned(),
                JsonValue::object(vec![("type", JsonValue::String("boolean".to_owned()))]),
            ));
        }
        let required_field = if is_file { "file" } else { "text" };
        tools.push(JsonValue::object(vec![
            ("name", JsonValue::String(name.to_owned())),
            ("description", JsonValue::String(desc.to_owned())),
            (
                "inputSchema",
                JsonValue::object(vec![
                    ("type", JsonValue::String("object".to_owned())),
                    ("properties", JsonValue::Object(props)),
                    (
                        "required",
                        JsonValue::Array(vec![JsonValue::String(required_field.to_owned())]),
                    ),
                ]),
            ),
        ]));
    }
    tools
}

/// Deterministic extractive transcript summarizer shared across CLI, HTTP, MCP
/// and meeting notes. Mirrors the legacy `meeting::summarize` rules.
pub fn summarize(text: &str) -> String {
    static DECISION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:we agreed|we decided|decisions?|approved|we chose|we will go with)\b")
            .expect("valid decision regex")
    });
    static FOLLOW_UP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:action items?|i will|i['’]ll|we need to|follow[ -]up|next steps?|please|by friday|assigned to)\b",
        )
        .expect("valid follow-up regex")
    });
    let mut seen = HashSet::new();
    let mut groups: [Vec<&str>; 3] = Default::default();
    let bytes = text.as_bytes();
    let ends = text
        .match_indices(['.', '?', '!', '\n', '。', '।'])
        .filter_map(|(i, mark)| {
            if mark == "."
                && i > 0
                && bytes[i - 1].is_ascii_alphanumeric()
                && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)
            {
                return None;
            }
            Some(i + mark.len())
        })
        .chain(std::iter::once(text.len()));
    let mut start = 0;
    for end in ends {
        let s = text[start..end].trim();
        start = end;
        if s.chars().count() < 4 || !seen.insert(s.to_lowercase()) {
            continue;
        }
        let kind = if DECISION.is_match(s) {
            1
        } else if FOLLOW_UP.is_match(s) {
            2
        } else {
            0
        };
        groups[kind].push(s);
    }
    let mut lines = Vec::new();
    for (i, group) in groups.iter().enumerate() {
        if group.is_empty() {
            continue;
        }
        lines.push(["Highlights", "Decisions", "Follow-ups"][i].to_owned());
        let n = group.len().min(if i == 0 { 4 } else { 8 });
        for j in 0..n {
            let sentence = group[j * (group.len() - 1) / (n - 1).max(1)];
            let mut item = sentence.chars().take(320).collect::<String>();
            if item.len() < sentence.len() {
                item.push('…');
            }
            lines.push(format!("• {item}"));
        }
    }
    if lines.is_empty() {
        text.chars().take(320).collect()
    } else {
        lines.join("\n")
    }
}

fn required_nonempty_str<'a>(args: &'a JsonValue, key: &str) -> Result<&'a str, IntegrationError> {
    args.get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or(IntegrationError::InvalidInput("Missing input"))
}

fn parse_speakers_option(name: &str, args: &JsonValue) -> Result<bool, IntegrationError> {
    match args.get("speakers") {
        None => Ok(true),
        Some(_) if name != "meeting" => Err(IntegrationError::InvalidInput(
            "speakers is only supported for meeting",
        )),
        Some(value) => value
            .as_bool()
            .ok_or(IntegrationError::InvalidInput("speakers must be a boolean")),
    }
}

fn parse_transcribe_options(args: &JsonValue) -> Result<TranscribeOptions, IntegrationError> {
    let model = match args.get("model") {
        None => ModelSelection::ParakeetUnifiedEnglish,
        Some(value) => {
            let name = value
                .as_str()
                .ok_or(IntegrationError::InvalidInput("model must be a string"))?;
            match name {
                "parakeet" => ModelSelection::ParakeetUnifiedEnglish,
                "base" => ModelSelection::WhisperBase,
                "small" => ModelSelection::WhisperSmall,
                _ => return Err(IntegrationError::InvalidInput("Unknown speech model")),
            }
        }
    };
    let language = match args.get("language") {
        None => None,
        Some(value) if value.as_str() == Some("auto") => None,
        Some(value) => {
            let code = value
                .as_str()
                .ok_or(IntegrationError::InvalidInput("language must be a string"))?;
            if code.len() != 2 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
                return Err(IntegrationError::InvalidInput(
                    "Use auto or a two-letter language code",
                ));
            }
            Some(code.to_owned())
        }
    };
    if model == ModelSelection::ParakeetUnifiedEnglish
        && language.as_deref().is_some_and(|code| code != "en")
    {
        return Err(IntegrationError::InvalidInput(
            "Use base or small for multilingual audio",
        ));
    }
    Ok(TranscribeOptions { model, language })
}

struct PureWorkflowBackend;

impl StyleFormatter for PureWorkflowBackend {
    fn style(&mut self, text: &str, _mode: OutputMode) -> Result<String, AppError> {
        Ok(text.to_owned())
    }
}

impl TransformBackend for PureWorkflowBackend {
    fn rewrite(&mut self, _text: &str, _instructions: &str) -> Result<String, TransformError> {
        Err(TransformError::Unavailable)
    }

    fn script(&mut self, _source: &str, _text: &str) -> Result<String, TransformError> {
        Err(TransformError::Unavailable)
    }
}

fn apply_integration_workflow(text: &str, config: &IntegrationWorkflowConfig) -> String {
    let mut backend = PureWorkflowBackend;
    let (out, _) = crate::workflow::apply_workflow(
        text,
        config.mode,
        &config.workflow,
        &config.dictionary,
        false,
        &mut backend,
    );
    out
}
