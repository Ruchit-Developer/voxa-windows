//! Versioned, transport-independent protocol for Voxa's separate speech worker.
//!
//! This crate owns wire values, validation and the ordered handshake state
//! machine only. It deliberately performs no I/O, framing, spawning, timeout
//! handling or model work. The speech supervisor and worker wire these types
//! to their own transport and engine implementations.
//!
//! Audio crosses the worker boundary as the binary PCM payload described by
//! [`AudioFormat`], not as JSON. All control records are JSON objects with a
//! stable `type` tag and snake_case field names.
//!
//! # Wire contract
//!
//! The protocol version is [`PROTOCOL_VERSION`] (`1`). Both peers exchange
//! [`ClientHello`] and [`WorkerHello`] before any request. The worker reports
//! its version and accepted range; mismatches fail with a readable
//! [`ProtocolError`] that names both versions and the accepted range.
//!
//! ```text
//! client -> worker: ClientHello
//! worker -> client: WorkerHello { protocol_version, min_supported, max_supported }
//! client -> worker: LoadModel { request_id, model, ... }
//! worker -> client: ModelLoading { request_id, model }
//! worker -> client: ModelReady { request_id, model, audio }
//! client -> worker: BeginAudio { request_id, model, session_id, format, ... }
//! worker -> client: AudioAccepted { request_id, format }
//! client -> worker: binary PCM chunks (external to this crate)
//! worker -> client: AudioAck { request_id, sequence, samples }
//! client -> worker: EndAudio { request_id, last_sequence }
//! worker -> client: Partial { request_id, sequence, text }
//! worker -> client: Final { request_id, text, ... }
//! ```
//!
//! Every request owns a [`RequestId`] that is unique for the lifetime of one
//! worker process. A supervisor that restarts the worker and replays retained
//! audio allocates a fresh [`RequestId`]; it never reuses an old ID. Responses
//! echo the request ID so late or stale results can be discarded.
//!
//! The protocol is intentionally strict:
//!
//! - Use the typed encode and decode functions to validate each control record.
//! - Unknown message tags, invalid parameters and out-of-order handshake
//!   messages return typed, allowlisted diagnostics. Free-form peer text is
//!   never copied into a diagnostic.
//! - A terminal response (see [`Event::is_terminal`]) ends a request. No response for that request ID is valid
//!   afterward.
//! - Cancellation is cooperative. The client sends [`Command::Cancel`]; the
//!   worker must eventually answer with [`Event::Cancelled`] or
//!   [`Event::Error`] and must never emit [`Event::Final`] for a cancelled
//!   request. The supervisor discards late replies for any request it has
//!   already abandoned.
//!
//! # Transport boundary
//!
//! This crate does not choose stdin/stdout framing or a length-prefix layout.
//! A transport sends one encoded control record or one binary PCM chunk at a
//! time and returns the bytes to [`decode_command`] or [`decode_event`]. It
//! must keep diagnostics on a separate stderr path and must bound frame sizes
//! before allocating. The worker binary reserves stdout for protocol frames.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::fmt;

/// Current protocol version. Bump on incompatible wire changes.
pub const PROTOCOL_VERSION: u16 = 1;
/// Oldest protocol version this implementation can still speak.
pub const MIN_SUPPORTED_VERSION: u16 = PROTOCOL_VERSION;
/// Newest protocol version this implementation can speak.
pub const MAX_SUPPORTED_VERSION: u16 = PROTOCOL_VERSION;

/// Maximum UTF-16 length of one transcript or preview text field.
pub const MAX_TEXT_UTF16: usize = 16_384;
/// Maximum number of vocabulary hints in one request.
pub const MAX_VOCABULARY: usize = 64;
/// Maximum number of audio chunks (and required final sequence number) per request.
pub const MAX_AUDIO_CHUNKS: u32 = 1_000_000;
/// Maximum number of samples in one binary PCM chunk (`AudioAck.samples`).
pub const MAX_CHUNK_SAMPLES: u32 = 65_536;
/// Maximum model identifier length in bytes.
pub const MAX_MODEL_ID_BYTES: usize = 4096;
/// Maximum language hint length in bytes.
pub const MAX_LANGUAGE_BYTES: usize = 16;

/// Canonical audio format shared by capture, import and the speech worker.
///
/// PCM samples are signed 16-bit little-endian integers in `[-32768, 32767]`,
/// one mono channel, sampled at 16 000 Hz. A chunk carries one or more samples
/// up to [`MAX_CHUNK_SAMPLES`] in one binary frame; the existing core audio
/// frame contains 640 samples, which is 1 280 bytes. A worker must reject a
/// different format rather than resample silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioFormat {
    /// Sample rate in Hz. Must equal [`AudioFormat::SAMPLE_RATE_HZ`].
    pub sample_rate_hz: u32,
    /// Channel count. Must equal `1`.
    pub channels: u16,
    /// Number of significant bits per sample. Must equal `16`.
    pub bits_per_sample: u16,
    /// Sample encoding. Must be [`SampleEncoding::PcmI16LittleEndian`].
    pub encoding: SampleEncoding,
}

impl AudioFormat {
    /// Canonical mono, 16 kHz, signed 16-bit little-endian PCM.
    pub const CANONICAL: Self = Self {
        sample_rate_hz: Self::SAMPLE_RATE_HZ,
        channels: 1,
        bits_per_sample: 16,
        encoding: SampleEncoding::PcmI16LittleEndian,
    };

    pub const SAMPLE_RATE_HZ: u32 = 16_000;
    pub const BYTES_PER_SAMPLE: usize = 2;

    /// Returns a readable error when this format is not canonical.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.sample_rate_hz != Self::SAMPLE_RATE_HZ {
            return Err(ProtocolError::UnsupportedAudioFormat(
                AudioFormatProblem::SampleRate,
            ));
        }
        if self.channels != 1 {
            return Err(ProtocolError::UnsupportedAudioFormat(
                AudioFormatProblem::Channels,
            ));
        }
        if self.bits_per_sample != 16 {
            return Err(ProtocolError::UnsupportedAudioFormat(
                AudioFormatProblem::BitsPerSample,
            ));
        }
        if self.encoding != SampleEncoding::PcmI16LittleEndian {
            return Err(ProtocolError::UnsupportedAudioFormat(
                AudioFormatProblem::Encoding,
            ));
        }
        Ok(())
    }

    /// Byte length of `samples` PCM samples in this format.
    pub fn pcm_byte_len(samples: usize) -> Option<usize> {
        samples.checked_mul(Self::BYTES_PER_SAMPLE)
    }
}

/// PCM sample representation. Only canonical little-endian signed 16-bit PCM
/// is accepted in protocol version 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleEncoding {
    #[serde(rename = "pcm_s16le")]
    PcmI16LittleEndian,
}

/// Which part of the canonical format was wrong. No values are included in a
/// diagnostic, so malformed peer data cannot leak into logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormatProblem {
    SampleRate,
    Channels,
    BitsPerSample,
    Encoding,
}

/// A request identifier for one attempt within a recording session.
///
/// IDs start at one and are allocated by the client. The numeric value is
/// carried on the wire as `request_id`, so an application can correlate it
/// with its own supervisor state without depending on this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(u64);

impl RequestId {
    /// First valid request identifier.
    pub const FIRST: Self = Self(1);
    /// Reserved request identifier for worker-originated idle-timeout
    /// `model_unloaded` events. It never names a client request, and client
    /// allocators stop before allocating it.
    pub const IDLE_UNLOAD: Self = Self(u64::MAX);

    /// Construct a nonzero request ID. Zero is reserved as "no request".
    pub fn new(value: u64) -> Result<Self, ProtocolError> {
        if value == 0 {
            return Err(ProtocolError::InvalidRequestId);
        }
        Ok(Self(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    /// Allocate the next ID, or fail if the counter is exhausted.
    pub fn next(self) -> Result<Self, ProtocolError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ProtocolError::RequestIdsExhausted)
    }
}

/// Monotonic ID allocator for client-side request IDs.
#[derive(Debug)]
pub struct RequestIdAllocator {
    next: Option<u64>,
}

impl Default for RequestIdAllocator {
    fn default() -> Self {
        Self {
            next: Some(RequestId::FIRST.0),
        }
    }
}

impl RequestIdAllocator {
    /// Allocates monotonically increasing, never-reused IDs within one client
    /// process. Keep this allocator across worker restarts.
    pub fn allocate(&mut self) -> Result<RequestId, ProtocolError> {
        let value = self.next.ok_or(ProtocolError::RequestIdsExhausted)?;
        if value == RequestId::IDLE_UNLOAD.0 {
            self.next = None;
            return Err(ProtocolError::RequestIdsExhausted);
        }
        let id = RequestId(value);
        self.next = value.checked_add(1);
        Ok(id)
    }
}

/// Speech model choices understood by the worker.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelSpec {
    /// Default English streaming model.
    ParakeetUnifiedEnglish,
    /// Multilingual batch model.
    WhisperBase,
    /// Larger multilingual batch model.
    WhisperSmall,
    /// User-provided external GGUF model.
    CustomGguf { path: ModelPath },
}

impl ModelSpec {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::ParakeetUnifiedEnglish | Self::WhisperBase | Self::WhisperSmall => Ok(()),
            Self::CustomGguf { path } => path.validate(),
        }
    }

    fn is_batch_only(&self) -> bool {
        matches!(self, Self::WhisperBase | Self::WhisperSmall)
    }
}

/// Opaque model path validated for length only. The path is never logged or
/// rendered by diagnostics.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelPath(String);

impl ModelPath {
    pub fn new(value: impl Into<String>) -> Result<Self, ProtocolError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_MODEL_ID_BYTES {
            return Err(ProtocolError::InvalidModelPath);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if self.0.is_empty() || self.0.len() > MAX_MODEL_ID_BYTES {
            return Err(ProtocolError::InvalidModelPath);
        }
        Ok(())
    }
}

impl fmt::Display for ModelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<model path>")
    }
}

impl fmt::Debug for ModelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelPath(<redacted>)")
    }
}

/// Language hint for recognition.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LanguageHint(String);

impl LanguageHint {
    pub fn auto() -> Self {
        Self("auto".to_owned())
    }

    pub fn new(value: impl Into<String>) -> Result<Self, ProtocolError> {
        let value = value.into();
        let bytes = value.as_bytes();
        if bytes.len() > MAX_LANGUAGE_BYTES
            || (value != "auto"
                && !(bytes.len() == 2 && bytes.iter().all(|byte| byte.is_ascii_alphabetic())))
        {
            return Err(ProtocolError::InvalidLanguage);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        let bytes = self.0.as_bytes();
        if bytes.len() > MAX_LANGUAGE_BYTES
            || (self.0 != "auto"
                && !(bytes.len() == 2 && bytes.iter().all(|byte| byte.is_ascii_alphabetic())))
        {
            return Err(ProtocolError::InvalidLanguage);
        }
        Ok(())
    }
}

impl Default for LanguageHint {
    fn default() -> Self {
        Self::auto()
    }
}

/// Optional recognition parameters. Defaults match the existing dictation path.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(Default)]
pub struct RecognitionOptions {
    /// Provisional previews may be emitted. Batch-only models reject this.
    pub live_preview: bool,
    /// Language hint. Defaults to automatic detection.
    pub language: LanguageHint,
    /// Optional vocabulary hints; never logged.
    pub vocabulary: Vec<String>,
}

impl fmt::Debug for RecognitionOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecognitionOptions")
            .field("live_preview", &self.live_preview)
            .field("language", &self.language)
            .field("vocabulary_count", &self.vocabulary.len())
            .finish()
    }
}

impl RecognitionOptions {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        self.validate_inner(None)
    }

    /// Validate options against the selected model. Batch-only models cannot
    /// provide live previews. The worker checks custom model capabilities at runtime.
    pub fn validate_for(&self, model: &ModelSpec) -> Result<(), ProtocolError> {
        self.validate_inner(Some(model))
    }

    fn validate_inner(&self, model: Option<&ModelSpec>) -> Result<(), ProtocolError> {
        self.language.validate()?;
        if self.live_preview && model.is_some_and(|model| model.is_batch_only()) {
            return Err(ProtocolError::PreviewUnsupported);
        }
        if self.vocabulary.len() > MAX_VOCABULARY {
            return Err(ProtocolError::TooManyVocabularyHints);
        }
        for entry in &self.vocabulary {
            let units: usize = entry.encode_utf16().count();
            if units == 0 || units > 64 {
                return Err(ProtocolError::InvalidVocabularyHint);
            }
        }
        Ok(())
    }
}

/// First message sent by the supervisor after starting the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientHello {
    /// Protocol version offered by the client.
    pub protocol_version: u16,
    /// Highest protocol version the client can speak.
    pub max_supported: u16,
    /// Client build/version string for diagnostics only; never interpreted.
    pub client_version: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ClientHelloWire {
    ClientHello {
        protocol_version: u16,
        max_supported: u16,
        client_version: String,
    },
}

impl Serialize for ClientHello {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ClientHelloWire::ClientHello {
            protocol_version: self.protocol_version,
            max_supported: self.max_supported,
            client_version: self.client_version.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ClientHello {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match ClientHelloWire::deserialize(deserializer)? {
            ClientHelloWire::ClientHello {
                protocol_version,
                max_supported,
                client_version,
            } => Ok(Self {
                protocol_version,
                max_supported,
                client_version,
            }),
        }
    }
}

impl ClientHello {
    pub fn new(client_version: impl Into<String>) -> Result<Self, ProtocolError> {
        let client_version = client_version.into();
        if client_version.is_empty() || client_version.len() > MAX_MODEL_ID_BYTES {
            return Err(ProtocolError::InvalidHandshake);
        }
        Ok(Self {
            protocol_version: PROTOCOL_VERSION,
            max_supported: MAX_SUPPORTED_VERSION,
            client_version,
        })
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.protocol_version == 0
            || self.max_supported < self.protocol_version
            || self.client_version.is_empty()
            || self.client_version.len() > MAX_MODEL_ID_BYTES
        {
            return Err(ProtocolError::InvalidHandshake);
        }
        Ok(())
    }
}

/// Worker's response to [`ClientHello`]. Both peers verify it before sending
/// any request or event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerHello {
    /// Worker's preferred protocol version.
    pub protocol_version: u16,
    /// Lowest version the worker accepts.
    pub min_supported: u16,
    /// Highest version the worker accepts.
    pub max_supported: u16,
    /// Worker build/version string for diagnostics only.
    pub worker_version: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum WorkerHelloWire {
    WorkerHello {
        protocol_version: u16,
        min_supported: u16,
        max_supported: u16,
        worker_version: String,
    },
}

impl Serialize for WorkerHello {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WorkerHelloWire::WorkerHello {
            protocol_version: self.protocol_version,
            min_supported: self.min_supported,
            max_supported: self.max_supported,
            worker_version: self.worker_version.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WorkerHello {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match WorkerHelloWire::deserialize(deserializer)? {
            WorkerHelloWire::WorkerHello {
                protocol_version,
                min_supported,
                max_supported,
                worker_version,
            } => Ok(Self {
                protocol_version,
                min_supported,
                max_supported,
                worker_version,
            }),
        }
    }
}

impl WorkerHello {
    pub fn current(worker_version: impl Into<String>) -> Result<Self, ProtocolError> {
        let worker_version = worker_version.into();
        if worker_version.is_empty() || worker_version.len() > MAX_MODEL_ID_BYTES {
            return Err(ProtocolError::InvalidHandshake);
        }
        Ok(Self {
            protocol_version: PROTOCOL_VERSION,
            min_supported: MIN_SUPPORTED_VERSION,
            max_supported: MAX_SUPPORTED_VERSION,
            worker_version,
        })
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.protocol_version == 0
            || self.min_supported == 0
            || self.max_supported < self.min_supported
            || !(self.min_supported..=self.max_supported).contains(&self.protocol_version)
            || self.worker_version.is_empty()
            || self.worker_version.len() > MAX_MODEL_ID_BYTES
        {
            return Err(ProtocolError::InvalidHandshake);
        }
        Ok(())
    }

    /// Client-side negotiation against the client's supported range. Reports
    /// the worker's offered version and the range this client accepts.
    pub fn negotiate(&self, client_min: u16, client_max: u16) -> Result<u16, ProtocolError> {
        self.validate()?;
        if client_min == 0 || client_max < client_min {
            return Err(ProtocolError::InvalidHandshake);
        }
        let range = client_min..=client_max;
        let version = self.protocol_version;
        let worker_range = self.min_supported..=self.max_supported;
        if version != PROTOCOL_VERSION
            || !range.contains(&version)
            || !worker_range.contains(&version)
        {
            return Err(ProtocolError::UnsupportedVersion {
                offered: version,
                accepted_min: client_min,
                accepted_max: client_max,
            });
        }
        Ok(version)
    }

    /// Worker-side negotiation. Runs in a fresh worker that accepts its own
    /// build's range and echoes the negotiated version and range in a hello.
    pub fn negotiate_client_hello(
        client: &ClientHello,
        worker_version: &str,
    ) -> Result<Self, ProtocolError> {
        client.validate()?;
        let worker = Self::current(worker_version)?;
        let client_offered = client.protocol_version;
        let client_range = client_offered..=client.max_supported;
        let worker_range = worker.min_supported..=worker.max_supported;
        let worker_accepts_offer = worker_range.contains(&client_offered);
        let client_accepts_worker = client_range.contains(&worker.protocol_version);
        if !worker_accepts_offer || !client_accepts_worker {
            return Err(ProtocolError::UnsupportedVersion {
                offered: client_offered,
                accepted_min: worker.min_supported,
                accepted_max: worker.max_supported,
            });
        }
        Ok(worker)
    }
}

/// Client commands. Every variant except [`Command::Cancel`] must arrive only
/// after a successful handshake; [`Command::Cancel`] may arrive at any time
/// for an active request ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Ask the worker to load and verify a model. `request_id` scopes the
    /// load; `model` may be repeated to reload or switch models.
    LoadModel {
        request_id: RequestId,
        model: ModelSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unload_after_minutes: Option<u16>,
    },
    /// Release any loaded model without ending the worker process.
    UnloadModel { request_id: RequestId },
    /// One transcription attempt. `model` is included so the worker can
    /// reject audio for a model that is not loaded for this request.
    BeginAudio {
        request_id: RequestId,
        /// Model that must already be loaded before this request is accepted.
        model: ModelSpec,
        /// Session correlation supplied by the supervisor. Not an attempt ID.
        session_id: u64,
        format: AudioFormat,
        options: RecognitionOptions,
    },
    /// Tells the worker the chunk stream is complete. `last_sequence` is the
    /// number of acknowledged PCM chunks, or zero for an empty recording.
    EndAudio {
        request_id: RequestId,
        last_sequence: u32,
    },
    /// Cooperative cancellation. May arrive while audio is streaming or while
    /// a batch transcript is finalizing.
    Cancel { request_id: RequestId },
    /// Liveness probe. The worker answers with [`Event::Pong`].
    Ping { request_id: RequestId },
}

impl Command {
    pub fn request_id(&self) -> RequestId {
        match self {
            Self::LoadModel { request_id, .. }
            | Self::UnloadModel { request_id }
            | Self::BeginAudio { request_id, .. }
            | Self::EndAudio { request_id, .. }
            | Self::Cancel { request_id }
            | Self::Ping { request_id } => *request_id,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::LoadModel { .. } => "load_model",
            Self::UnloadModel { .. } => "unload_model",
            Self::BeginAudio { .. } => "begin_audio",
            Self::EndAudio { .. } => "end_audio",
            Self::Cancel { .. } => "cancel",
            Self::Ping { .. } => "ping",
        }
    }

    /// Structural validation that does not require session state.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        validate_request_id(self.request_id())?;
        match self {
            Self::LoadModel {
                model,
                unload_after_minutes,
                ..
            } => {
                model.validate()?;
                if let Some(minutes) = unload_after_minutes
                    && !matches!(minutes, 1 | 5 | 15)
                {
                    return Err(ProtocolError::InvalidIdleTimeout);
                }
                Ok(())
            }
            Self::UnloadModel { .. } | Self::Cancel { .. } | Self::Ping { .. } => Ok(()),
            Self::BeginAudio {
                model,
                session_id,
                format,
                options,
                ..
            } => {
                if *session_id == 0 {
                    return Err(ProtocolError::InvalidSessionId);
                }
                format.validate()?;
                model.validate()?;
                options.validate_for(model)
            }
            Self::EndAudio { last_sequence, .. } => {
                if *last_sequence > MAX_AUDIO_CHUNKS {
                    return Err(ProtocolError::InvalidAudioSequence);
                }
                Ok(())
            }
        }
    }
}

/// Worker events and replies. `request_id` always echoes the originating
/// command, except for [`Event::WorkerShutdown`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    /// Model load has begun.
    ModelLoading {
        request_id: RequestId,
        model: ModelSpec,
    },
    /// Model is verified and ready. `audio` is always the canonical format
    /// for version 1 and is included so the client does not assume it.
    ModelReady {
        request_id: RequestId,
        model: ModelSpec,
        audio: AudioFormat,
    },
    /// Model was unloaded. An explicit unload echoes the `UnloadModel` request
    /// ID; an idle-timeout unload uses the reserved
    /// [`RequestId::IDLE_UNLOAD`] identifier because no client request caused
    /// it.
    ModelUnloaded { request_id: RequestId },
    /// Worker accepted `BeginAudio` and is ready for PCM chunks.
    AudioAccepted {
        request_id: RequestId,
        format: AudioFormat,
    },
    /// Acknowledges one PCM chunk. `sequence` starts at one and must be
    /// contiguous; `samples` is the number of i16 samples acknowledged.
    AudioAck {
        request_id: RequestId,
        sequence: u32,
        samples: u32,
    },
    /// Display-only provisional text. Sequence numbers start at one and may
    /// skip when the producer coalesces previews. Never triggers delivery.
    Partial {
        request_id: RequestId,
        sequence: u32,
        text: String,
    },
    /// Terminal successful transcript for the request. No later event for
    /// this request ID is valid.
    Final {
        request_id: RequestId,
        text: String,
        model: ModelSpec,
        language: LanguageHint,
        duration_ms: u64,
        finalization_ms: u64,
    },
    /// Terminal cooperative cancellation acknowledgement. The worker must not
    /// emit [`Event::Final`] for this request afterward.
    Cancelled { request_id: RequestId },
    /// Terminal failure. `error` is a typed, redacted diagnostic; no peer
    /// free-form error string is carried.
    Error {
        request_id: RequestId,
        error: TerminalError,
    },
    /// Response to [`Command::Ping`].
    Pong { request_id: RequestId },
    /// Unsolicited notice that the worker is exiting after draining. No
    /// response is expected. The supervisor must treat all outstanding
    /// requests as failed.
    WorkerShutdown { reason: ShutdownReason },
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event")
            .field("kind", &self.kind())
            .field("request_id", &self.request_id())
            .finish_non_exhaustive()
    }
}

impl Event {
    /// Returns the request ID for request-scoped events.
    pub fn request_id(&self) -> Option<RequestId> {
        match self {
            Self::ModelLoading { request_id, .. }
            | Self::ModelReady { request_id, .. }
            | Self::ModelUnloaded { request_id }
            | Self::AudioAccepted { request_id, .. }
            | Self::AudioAck { request_id, .. }
            | Self::Partial { request_id, .. }
            | Self::Final { request_id, .. }
            | Self::Cancelled { request_id }
            | Self::Error { request_id, .. }
            | Self::Pong { request_id } => Some(*request_id),
            Self::WorkerShutdown { .. } => None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::ModelLoading { .. } => "model_loading",
            Self::ModelReady { .. } => "model_ready",
            Self::ModelUnloaded { .. } => "model_unloaded",
            Self::AudioAccepted { .. } => "audio_accepted",
            Self::AudioAck { .. } => "audio_ack",
            Self::Partial { .. } => "partial",
            Self::Final { .. } => "final",
            Self::Cancelled { .. } => "cancelled",
            Self::Error { .. } => "error",
            Self::Pong { .. } => "pong",
            Self::WorkerShutdown { .. } => "worker_shutdown",
        }
    }

    /// Terminal events end the request lifecycle.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::ModelReady { .. }
                | Self::ModelUnloaded { .. }
                | Self::Pong { .. }
                | Self::Final { .. }
                | Self::Cancelled { .. }
                | Self::Error { .. }
        )
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if let Some(request_id) = self.request_id() {
            validate_request_id(request_id)?;
        }
        match self {
            Self::ModelLoading { model, .. } => model.validate(),
            Self::ModelReady { model, audio, .. } => {
                model.validate()?;
                audio.validate()
            }
            Self::ModelUnloaded { .. } | Self::Pong { .. } | Self::WorkerShutdown { .. } => Ok(()),
            Self::AudioAccepted { format, .. } => format.validate(),
            Self::AudioAck {
                sequence, samples, ..
            } => {
                if *sequence == 0 || *sequence > MAX_AUDIO_CHUNKS {
                    return Err(ProtocolError::InvalidAudioSequence);
                }
                if *samples == 0 || *samples > MAX_CHUNK_SAMPLES {
                    return Err(ProtocolError::InvalidAudioChunk);
                }
                Ok(())
            }
            Self::Partial { sequence, text, .. } => {
                if *sequence == 0 {
                    return Err(ProtocolError::InvalidPreviewSequence);
                }
                validate_text(text)
            }
            Self::Final {
                text,
                language,
                model,
                ..
            } => {
                validate_text(text)?;
                language.validate()?;
                model.validate()
            }
            Self::Cancelled { .. } => Ok(()),
            Self::Error { error, .. } => error.validate(),
        }
    }
}

fn validate_request_id(request_id: RequestId) -> Result<(), ProtocolError> {
    if request_id.get() == 0 {
        return Err(ProtocolError::InvalidRequestId);
    }
    Ok(())
}

fn validate_text(text: &str) -> Result<(), ProtocolError> {
    if text.encode_utf16().count() > MAX_TEXT_UTF16 {
        return Err(ProtocolError::TextTooLong);
    }
    Ok(())
}

/// Why the worker is shutting down. These are protocol-level reasons only;
/// native error strings belong in redacted stderr diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    Requested,
    IdleUnload,
    ModelSwitch,
    Fatal,
}

/// Terminal errors a worker can report for a request. The enum deliberately
/// contains no free-form text, paths, PCM or transcript data, so diagnostics
/// are safe to log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
pub enum TerminalError {
    /// Worker could not load or verify the requested model.
    ModelUnavailable,
    /// Requested backend is unsupported by this worker build.
    UnsupportedModel { model: ModelSpec },
    /// Model is not loaded or is busy with another request.
    NotReady,
    /// Incoming audio did not match the advertised format.
    UnsupportedAudioFormat { problem: AudioFormatProblem },
    /// PCM chunk carried zero samples or exceeded the configured bound.
    InvalidAudioChunk,
    /// Sequence number skipped or repeated.
    SequenceOutOfOrder { expected: u32, received: u32 },
    /// Audio queue or chunk stream exceeded the bounded capacity.
    AudioOverflow { capacity: u32 },
    /// A request ID was reused or an earlier request is still active.
    RequestAlreadyFinished,
    /// Request lifecycle message arrived in the wrong order.
    RequestOutOfOrder,
    /// Batch model was asked for live previews.
    PreviewUnsupported,
    /// The requested live preview sequence was not increasing.
    InvalidPreviewSequence,
    /// Recognition failed after audio was accepted.
    TranscriptionFailed,
    /// Request was cancelled; no transcript may be delivered.
    RequestCancelled,
    /// Request fields failed structural validation.
    InvalidRequest,
    /// A response referenced an unknown request ID.
    UnknownRequest,
    /// Unexpected internal worker failure.
    Internal,
}

impl TerminalError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ModelUnavailable => "model_unavailable",
            Self::UnsupportedModel { .. } => "unsupported_model",
            Self::NotReady => "not_ready",
            Self::UnsupportedAudioFormat { .. } => "unsupported_audio_format",
            Self::InvalidAudioChunk => "invalid_audio_chunk",
            Self::SequenceOutOfOrder { .. } => "sequence_out_of_order",
            Self::AudioOverflow { .. } => "audio_overflow",
            Self::RequestAlreadyFinished => "request_already_finished",
            Self::RequestOutOfOrder => "request_out_of_order",
            Self::PreviewUnsupported => "preview_unsupported",
            Self::InvalidPreviewSequence => "invalid_preview_sequence",
            Self::TranscriptionFailed => "transcription_failed",
            Self::RequestCancelled => "request_cancelled",
            Self::InvalidRequest => "invalid_request",
            Self::UnknownRequest => "unknown_request",
            Self::Internal => "internal",
        }
    }

    /// A stable, user-safe sentence for logs and UI mapping. Never includes
    /// peer-supplied text.
    pub fn message(&self) -> &'static str {
        match self {
            Self::ModelUnavailable => {
                "The speech model is unavailable. Select an installed model in Models."
            }
            Self::UnsupportedModel { .. } => {
                "This worker does not support the selected speech model."
            }
            Self::NotReady => "The speech worker is not ready. Reload the model and try again.",
            Self::UnsupportedAudioFormat { .. } => {
                "The speech worker requires mono 16 kHz 16-bit PCM audio."
            }
            Self::InvalidAudioChunk => "The speech worker received an invalid audio chunk.",
            Self::SequenceOutOfOrder { .. } => "Audio chunks arrived out of order. Record again.",
            Self::AudioOverflow { .. } => {
                "Audio exceeded the speech worker buffer. Record a shorter clip."
            }
            Self::RequestAlreadyFinished => "That request already finished. Start a new recording.",
            Self::RequestOutOfOrder => "The speech worker received a message out of order.",
            Self::PreviewUnsupported => "Live previews are unavailable for this model.",
            Self::InvalidPreviewSequence => "A provisional transcript arrived out of order.",
            Self::TranscriptionFailed => {
                "Transcription failed. Check the selected language and record again."
            }
            Self::RequestCancelled => "The request was cancelled.",
            Self::InvalidRequest => "The speech worker rejected an invalid request.",
            Self::UnknownRequest => "The speech worker received an unknown request.",
            Self::Internal => "The speech worker failed. Reload the model and try again.",
        }
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::UnsupportedModel { model } => model.validate(),
            Self::SequenceOutOfOrder { expected, received } => {
                if *expected == 0
                    || *received == 0
                    || *expected > MAX_AUDIO_CHUNKS
                    || *received > MAX_AUDIO_CHUNKS
                {
                    return Err(ProtocolError::InvalidError);
                }
                Ok(())
            }
            Self::AudioOverflow { capacity } => {
                if *capacity == 0 || *capacity > MAX_AUDIO_CHUNKS {
                    return Err(ProtocolError::InvalidError);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

/// Errors produced while validating, encoding or decoding protocol values.
/// Display strings are stable and contain no paths, audio or transcript text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    UnsupportedVersion {
        offered: u16,
        accepted_min: u16,
        accepted_max: u16,
    },
    InvalidHandshake,
    InvalidRequestId,
    RequestIdsExhausted,
    InvalidModelPath,
    InvalidLanguage,
    InvalidIdleTimeout,
    InvalidSessionId,
    InvalidAudioSequence,
    InvalidAudioChunk,
    InvalidPreviewSequence,
    InvalidError,
    UnsupportedAudioFormat(AudioFormatProblem),
    PreviewUnsupported,
    TooManyVocabularyHints,
    InvalidVocabularyHint,
    TextTooLong,
    UnexpectedMessage {
        expected: &'static str,
        received: &'static str,
    },
    MalformedMessage,
    TrailingBytes,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion {
                offered,
                accepted_min,
                accepted_max,
            } => write!(
                f,
                "incompatible speech protocol version. Peer offered {offered}. The supported version range is {accepted_min}..={accepted_max}"
            ),
            Self::InvalidHandshake => f.write_str("invalid speech protocol handshake"),
            Self::InvalidRequestId => f.write_str("request_id must be greater than zero"),
            Self::RequestIdsExhausted => f.write_str("speech request IDs are exhausted"),
            Self::InvalidModelPath => f.write_str("model path is empty or too long"),
            Self::InvalidLanguage => {
                f.write_str("language hint must be 'auto' or a two-letter code")
            }
            Self::InvalidIdleTimeout => f.write_str("idle timeout must be 1, 5 or 15 minutes"),
            Self::InvalidSessionId => f.write_str("session_id must be greater than zero"),
            Self::InvalidAudioSequence => f.write_str("audio sequence number is invalid"),
            Self::InvalidAudioChunk => f.write_str("audio chunk sample count is invalid"),
            Self::InvalidPreviewSequence => {
                f.write_str("preview sequence number must be greater than zero")
            }
            Self::InvalidError => f.write_str("terminal error payload is invalid"),
            Self::UnsupportedAudioFormat(problem) => match problem {
                AudioFormatProblem::SampleRate => {
                    f.write_str("audio must be 16000 Hz mono 16-bit little-endian PCM")
                }
                AudioFormatProblem::Channels => f.write_str("audio must be mono (one channel)"),
                AudioFormatProblem::BitsPerSample => f.write_str("audio must use 16-bit samples"),
                AudioFormatProblem::Encoding => {
                    f.write_str("audio must be signed 16-bit little-endian PCM")
                }
            },
            Self::PreviewUnsupported => {
                f.write_str("live previews are only supported by streaming models")
            }
            Self::TooManyVocabularyHints => f.write_str("too many vocabulary hints"),
            Self::InvalidVocabularyHint => f.write_str("vocabulary hint is empty or too long"),
            Self::TextTooLong => f.write_str("transcript text exceeds the protocol limit"),
            Self::UnexpectedMessage { expected, received } => {
                write!(f, "expected {expected}, received {received}")
            }
            Self::MalformedMessage => f.write_str("malformed speech protocol message"),
            Self::TrailingBytes => f.write_str("speech protocol frame has trailing bytes"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// The single ordered handshake state machine. Transport code owns when bytes
/// arrive; this type decides whether the next message is legal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handshake {
    /// Waiting for [`ClientHello`] (worker side) or nothing sent yet (client).
    AwaitingClientHello,
    /// A [`ClientHello`] was accepted and [`WorkerHello`] is expected.
    AwaitingWorkerHello { client: ClientHello },
    /// Negotiation succeeded; the worker may now receive commands.
    Ready { version: u16 },
    /// Negotiation permanently failed; no further messages are accepted.
    Failed(ProtocolError),
}

impl Handshake {
    pub fn new() -> Self {
        Self::AwaitingClientHello
    }

    /// Client side: record a validated offer before sending it to the worker.
    /// The connection remains in [`Handshake::AwaitingWorkerHello`] until
    /// [`Handshake::accept_worker_hello`] succeeds.
    pub fn offer_client_hello(&mut self, hello: ClientHello) -> Result<(), ProtocolError> {
        match self {
            Self::AwaitingClientHello => {
                hello.validate()?;
                *self = Self::AwaitingWorkerHello { client: hello };
                Ok(())
            }
            Self::AwaitingWorkerHello { .. } | Self::Ready { .. } => {
                Err(ProtocolError::UnexpectedMessage {
                    expected: "worker_hello",
                    received: "client_hello",
                })
            }
            Self::Failed(error) => Err(error.clone()),
        }
    }

    /// Worker side: accept a [`ClientHello`] and produce the matching
    /// [`WorkerHello`]. An incompatible offer permanently fails the handshake
    /// and returns a readable diagnostic naming the offered version and the
    /// range this worker accepts.
    pub fn accept_client_hello(
        &mut self,
        hello: ClientHello,
    ) -> Result<WorkerHello, ProtocolError> {
        match self {
            Self::AwaitingClientHello => {
                if let Err(error) = hello.validate() {
                    *self = Self::Failed(error.clone());
                    return Err(error);
                }
                match WorkerHello::negotiate_client_hello(&hello, env!("CARGO_PKG_VERSION")) {
                    Ok(response) => {
                        *self = Self::Ready {
                            version: response.protocol_version,
                        };
                        Ok(response)
                    }
                    Err(error) => {
                        *self = Self::Failed(error.clone());
                        Err(error)
                    }
                }
            }
            Self::AwaitingWorkerHello { .. } => Err(ProtocolError::UnexpectedMessage {
                expected: "worker_hello",
                received: "client_hello",
            }),
            Self::Ready { .. } => Err(ProtocolError::UnexpectedMessage {
                expected: "command",
                received: "client_hello",
            }),
            Self::Failed(error) => Err(error.clone()),
        }
    }

    /// Client side: validate the worker's hello and complete negotiation.
    /// This mirrors [`WorkerHello::negotiate_client_hello`] from the client
    /// point of view, including the worker's advertised [min, max] range.
    pub fn accept_worker_hello(&mut self, hello: WorkerHello) -> Result<u16, ProtocolError> {
        let Self::AwaitingWorkerHello { client } = self else {
            return Err(ProtocolError::UnexpectedMessage {
                expected: "client_hello",
                received: "worker_hello",
            });
        };
        let result = hello.negotiate(client.protocol_version, client.max_supported);
        match result {
            Ok(version) => {
                *self = Self::Ready { version };
                Ok(version)
            }
            Err(error) => {
                *self = Self::Failed(error.clone());
                Err(error)
            }
        }
    }

    /// Whether the handshake completed and the peer may exchange requests.
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn version(&self) -> Option<u16> {
        match self {
            Self::Ready { version } => Some(*version),
            _ => None,
        }
    }

    /// Verify the negotiated version matches this crate before exchanging
    /// application messages.
    pub fn verify(&self) -> Result<u16, ProtocolError> {
        match self {
            Self::Ready { version } if *version == PROTOCOL_VERSION => Ok(*version),
            Self::Ready { version } => Err(ProtocolError::UnsupportedVersion {
                offered: *version,
                accepted_min: MIN_SUPPORTED_VERSION,
                accepted_max: MAX_SUPPORTED_VERSION,
            }),
            Self::Failed(error) => Err(error.clone()),
            Self::AwaitingClientHello | Self::AwaitingWorkerHello { .. } => {
                Err(ProtocolError::InvalidHandshake)
            }
        }
    }
}

impl Default for Handshake {
    fn default() -> Self {
        Self::new()
    }
}

/// Encode a control message as one compact JSON object with no trailing
/// newline. Framing and length prefixes belong to the transport layer.
fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, ProtocolError> {
    serde_json::to_vec(message).map_err(|_| ProtocolError::MalformedMessage)
}

/// Decode a control message, rejecting trailing bytes and unknown fields.
/// Discard parser errors because they may include private peer input.
fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, ProtocolError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = T::deserialize(&mut deserializer).map_err(|_| ProtocolError::MalformedMessage)?;
    deserializer
        .end()
        .map_err(|_| ProtocolError::TrailingBytes)?;
    Ok(value)
}

/// Encode a [`ClientHello`] after validation.
pub fn encode_client_hello(hello: &ClientHello) -> Result<Vec<u8>, ProtocolError> {
    hello.validate()?;
    encode(hello)
}

/// Decode a [`ClientHello`] and validate its fields.
pub fn decode_client_hello(bytes: &[u8]) -> Result<ClientHello, ProtocolError> {
    let hello: ClientHello = decode(bytes)?;
    hello.validate()?;
    Ok(hello)
}

/// Encode a [`WorkerHello`] after validation.
pub fn encode_worker_hello(hello: &WorkerHello) -> Result<Vec<u8>, ProtocolError> {
    hello.validate()?;
    encode(hello)
}

/// Decode a [`WorkerHello`] and validate its fields.
pub fn decode_worker_hello(bytes: &[u8]) -> Result<WorkerHello, ProtocolError> {
    let hello: WorkerHello = decode(bytes)?;
    hello.validate()?;
    Ok(hello)
}

/// Convenience wrapper for decoding a [`Command`].
pub fn decode_command(bytes: &[u8]) -> Result<Command, ProtocolError> {
    let command: Command = decode(bytes)?;
    command.validate()?;
    Ok(command)
}

/// Convenience wrapper for decoding an [`Event`].
pub fn decode_event(bytes: &[u8]) -> Result<Event, ProtocolError> {
    let event: Event = decode(bytes)?;
    event.validate()?;
    Ok(event)
}

/// Encode a [`Command`] after validating it.
pub fn encode_command(command: &Command) -> Result<Vec<u8>, ProtocolError> {
    command.validate()?;
    encode(command)
}

/// Encode an [`Event`] after validation.
pub fn encode_event(event: &Event) -> Result<Vec<u8>, ProtocolError> {
    event.validate()?;
    encode(event)
}
