//! Portable meeting recording, session metadata, persistence and transcription
//! orchestration.
//!
//! [`MeetingWorkflow`] coordinates permission checks, bounded chunked audio
//! ingestion, speaker-aware turn splitting, local summarization, atomic
//! on-disk persistence ([`MeetingStore`]) and re-transcription of retained
//! meeting audio.
//!
//! Privacy invariants:
//! - Transcript text, meeting summaries, user-supplied titles, audio samples
//!   and filesystem paths are never included in `Debug` output or typed error
//!   variants.
//! - Saved meetings are written atomically (write temporary file + rename) with
//!   owner-only permissions on Unix (`0700` directory, `0600` files).
//! - Memory remains strictly bounded for long meetings: audio is drained as
//!   bounded turn windows are transcribed, and optional retained PCM is
//!   streamed to disk through a fixed-size buffer.

use crate::ModelSelection;
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use voxa_platform::{Authorization, Unavailable, permissions::Desktop};

/// Canonical sample rate for meeting PCM (mono 16 kHz signed 16-bit).
pub const MEETING_SAMPLE_RATE_HZ: u32 = 16_000;

/// Maximum canonical PCM samples sent in one backend audio write.
pub const MEETING_AUDIO_WRITE_SAMPLES: usize = 16_384;

/// Default maximum samples in a single transcription chunk (20 seconds at 16 kHz).
pub const DEFAULT_MAX_CHUNK_SAMPLES: usize = 320_000;

/// Default start offset within a maximal chunk to search for a quiet split point
/// (15 seconds at 16 kHz).
pub const DEFAULT_QUIET_SEARCH_START_SAMPLES: usize = 240_000;

/// Default quiet-window width used when choosing a split point (50 ms at 16 kHz).
pub const DEFAULT_QUIET_WINDOW_SAMPLES: usize = 800;

/// Default minimum samples required before sending a turn window to ASR (100 ms).
pub const DEFAULT_MIN_TURN_SAMPLES: usize = 1_600;

/// Default absolute sample amplitude above which a window is considered active speech.
pub const DEFAULT_SILENCE_THRESHOLD: u16 = 20;

/// Default bounded capacity of the remote system-audio ring buffer (250 ms at 16 kHz).
pub const DEFAULT_REMOTE_RING_CAPACITY: usize = 4_000;

/// Default upper bound on unconsumed rolling audio samples (90 seconds at 16 kHz).
pub const DEFAULT_MAX_BUFFERED_SAMPLES: usize = 16_000 * 90;

const RETAINED_IO_BUFFER_BYTES: usize = 4 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const SCHEMA_VERSION: u64 = 1;

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Monotonic identifier for a saved or active meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeetingId(u64);

impl MeetingId {
    /// Construct a validated non-zero meeting identifier.
    pub const fn new(id: u64) -> Option<Self> {
        if id == 0 { None } else { Some(Self(id)) }
    }

    /// Return the underlying numeric identifier.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Supported audio sources for a meeting recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MeetingSource {
    /// Capture only the local microphone.
    MicrophoneOnly,
    /// Capture only system / remote meeting audio.
    SystemAudioOnly,
    /// Capture both the local microphone and system audio.
    #[default]
    MicrophoneAndSystemAudio,
}

impl MeetingSource {
    pub const fn uses_microphone(self) -> bool {
        matches!(self, Self::MicrophoneOnly | Self::MicrophoneAndSystemAudio)
    }

    pub const fn uses_system_audio(self) -> bool {
        matches!(self, Self::SystemAudioOnly | Self::MicrophoneAndSystemAudio)
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::MicrophoneOnly => "microphone_only",
            Self::SystemAudioOnly => "system_audio_only",
            Self::MicrophoneAndSystemAudio => "microphone_and_system_audio",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "microphone_only" => Some(Self::MicrophoneOnly),
            "system_audio_only" => Some(Self::SystemAudioOnly),
            "microphone_and_system_audio" => Some(Self::MicrophoneAndSystemAudio),
            _ => None,
        }
    }
}

/// Policy controlling behavior when system audio is unavailable or drops mid-meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SystemAudioFallbackPolicy {
    /// Continue recording with the microphone only when [`MeetingSource::MicrophoneAndSystemAudio`]
    /// was requested and microphone access is granted.
    #[default]
    FallbackToMicrophone,
    /// Require system audio; fail startup or interrupt capture if it is unavailable.
    RequireSystemAudio,
}

/// Permission category checked before starting a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeetingPermissionKind {
    Microphone,
    SystemAudio,
}

/// Normalized permission status for a meeting audio source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeetingPermissionStatus {
    Granted,
    NotDetermined,
    Denied,
    Restricted,
    Unsupported,
    Unavailable,
}

/// Typed reason system audio could not be started or stopped mid-meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemAudioUnavailableReason {
    PermissionNotDetermined,
    PermissionDenied,
    PermissionRestricted,
    Unsupported,
    StreamStopped,
    FormatUnavailable,
    DeviceUnavailable,
}

impl SystemAudioUnavailableReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PermissionNotDetermined => "permission_not_determined",
            Self::PermissionDenied => "permission_denied",
            Self::PermissionRestricted => "permission_restricted",
            Self::Unsupported => "unsupported",
            Self::StreamStopped => "stream_stopped",
            Self::FormatUnavailable => "format_unavailable",
            Self::DeviceUnavailable => "device_unavailable",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "permission_not_determined" => Some(Self::PermissionNotDetermined),
            "permission_denied" => Some(Self::PermissionDenied),
            "permission_restricted" => Some(Self::PermissionRestricted),
            "unsupported" => Some(Self::Unsupported),
            "stream_stopped" => Some(Self::StreamStopped),
            "format_unavailable" => Some(Self::FormatUnavailable),
            "device_unavailable" => Some(Self::DeviceUnavailable),
            _ => None,
        }
    }
}

/// Actionable explanation when a meeting falls back from mic+system audio to
/// microphone-only capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemAudioDegraded {
    pub reason: SystemAudioUnavailableReason,
    pub remediation: &'static str,
}

/// Result of checking permissions before starting a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeetingPermissionPlan {
    pub requested: MeetingSource,
    pub effective: MeetingSource,
    pub degraded: Option<SystemAudioDegraded>,
}

/// Platform-independent permission probe for meeting recording.
///
/// Adapters query current OS authorization passively without prompting.
pub trait MeetingPermissions {
    fn desktop(&self) -> Desktop;
    fn microphone_authorization(&self) -> Result<Authorization, Unavailable>;
    fn system_audio_authorization(&self) -> Result<Authorization, Unavailable>;
}

/// Return actionable, platform-appropriate remediation text for a meeting permission.
pub fn meeting_permission_remediation(
    desktop: Desktop,
    kind: MeetingPermissionKind,
    status: MeetingPermissionStatus,
) -> &'static str {
    match status {
        MeetingPermissionStatus::Granted => "",
        MeetingPermissionStatus::Restricted => {
            "Ask your administrator to review this recording permission."
        }
        MeetingPermissionStatus::Unsupported => match kind {
            MeetingPermissionKind::Microphone => {
                "Microphone capture is unsupported on this desktop. Import a local audio file instead."
            }
            MeetingPermissionKind::SystemAudio => {
                "System audio capture is unsupported on this desktop. Record with the microphone only."
            }
        },
        MeetingPermissionStatus::Unavailable => {
            "Check the audio device and desktop session, then try again."
        }
        MeetingPermissionStatus::NotDetermined | MeetingPermissionStatus::Denied => {
            match (desktop, kind) {
                (Desktop::MacOS, MeetingPermissionKind::Microphone) => {
                    "Allow Voxa under System Settings -> Privacy & Security -> Microphone."
                }
                (Desktop::MacOS, MeetingPermissionKind::SystemAudio) => {
                    "Allow Voxa under System Settings -> Privacy & Security -> Screen & System Audio Recording."
                }
                (Desktop::Windows, MeetingPermissionKind::Microphone) => {
                    "Allow microphone access for desktop apps in Windows Privacy Settings."
                }
                (Desktop::Windows, MeetingPermissionKind::SystemAudio) => {
                    "Check Windows audio loopback availability and output device settings."
                }
                (Desktop::X11 | Desktop::Wayland, MeetingPermissionKind::Microphone) => {
                    "Check Linux microphone access and sound input in desktop or sandbox settings."
                }
                (Desktop::X11 | Desktop::Wayland, MeetingPermissionKind::SystemAudio) => {
                    "Check PipeWire/PulseAudio monitor source access in desktop or sandbox settings."
                }
            }
        }
    }
}

fn map_authorization(result: Result<Authorization, Unavailable>) -> MeetingPermissionStatus {
    match result {
        Ok(Authorization::Granted) => MeetingPermissionStatus::Granted,
        Ok(Authorization::NotDetermined) => MeetingPermissionStatus::NotDetermined,
        Ok(Authorization::Denied) | Err(Unavailable::PermissionRequired(_)) => {
            MeetingPermissionStatus::Denied
        }
        Ok(Authorization::Restricted) => MeetingPermissionStatus::Restricted,
        Err(Unavailable::Unsupported) => MeetingPermissionStatus::Unsupported,
        Err(Unavailable::TemporarilyUnavailable | Unavailable::ShortcutInUse) => {
            MeetingPermissionStatus::Unavailable
        }
    }
}

fn system_audio_reason(status: MeetingPermissionStatus) -> SystemAudioUnavailableReason {
    match status {
        MeetingPermissionStatus::NotDetermined => {
            SystemAudioUnavailableReason::PermissionNotDetermined
        }
        MeetingPermissionStatus::Denied => SystemAudioUnavailableReason::PermissionDenied,
        MeetingPermissionStatus::Restricted => SystemAudioUnavailableReason::PermissionRestricted,
        MeetingPermissionStatus::Unsupported => SystemAudioUnavailableReason::Unsupported,
        MeetingPermissionStatus::Unavailable | MeetingPermissionStatus::Granted => {
            SystemAudioUnavailableReason::DeviceUnavailable
        }
    }
}

/// Evaluate microphone and system-audio permissions before opening capture.
pub fn check_meeting_permissions<P: MeetingPermissions>(
    source: MeetingSource,
    fallback: SystemAudioFallbackPolicy,
    permissions: &P,
) -> Result<MeetingPermissionPlan, MeetingError> {
    let desktop = permissions.desktop();

    if source.uses_microphone() {
        let mic_status = map_authorization(permissions.microphone_authorization());
        if mic_status != MeetingPermissionStatus::Granted {
            return Err(MeetingError::PermissionRequired {
                kind: MeetingPermissionKind::Microphone,
                status: mic_status,
                remediation: meeting_permission_remediation(
                    desktop,
                    MeetingPermissionKind::Microphone,
                    mic_status,
                ),
            });
        }
    }

    if !source.uses_system_audio() {
        return Ok(MeetingPermissionPlan {
            requested: source,
            effective: source,
            degraded: None,
        });
    }

    let sys_status = map_authorization(permissions.system_audio_authorization());
    if sys_status == MeetingPermissionStatus::Granted {
        return Ok(MeetingPermissionPlan {
            requested: source,
            effective: source,
            degraded: None,
        });
    }

    let remediation =
        meeting_permission_remediation(desktop, MeetingPermissionKind::SystemAudio, sys_status);
    let reason = system_audio_reason(sys_status);

    match (source, fallback) {
        (
            MeetingSource::MicrophoneAndSystemAudio,
            SystemAudioFallbackPolicy::FallbackToMicrophone,
        ) => Ok(MeetingPermissionPlan {
            requested: source,
            effective: MeetingSource::MicrophoneOnly,
            degraded: Some(SystemAudioDegraded {
                reason,
                remediation,
            }),
        }),
        _ => match sys_status {
            MeetingPermissionStatus::Unsupported | MeetingPermissionStatus::Unavailable => {
                Err(MeetingError::SystemAudioUnavailable {
                    reason,
                    remediation,
                })
            }
            _ => Err(MeetingError::PermissionRequired {
                kind: MeetingPermissionKind::SystemAudio,
                status: sys_status,
                remediation,
            }),
        },
    }
}

/// Lifecycle status of a meeting record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeetingStatus {
    Recording,
    Transcribing,
    Completed,
    Interrupted,
    Cancelled,
    Failed,
}

impl MeetingStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Transcribing => "transcribing",
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "recording" => Some(Self::Recording),
            "transcribing" => Some(Self::Transcribing),
            "completed" => Some(Self::Completed),
            "interrupted" => Some(Self::Interrupted),
            "cancelled" => Some(Self::Cancelled),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Typed reason an active meeting was interrupted before normal stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InterruptionReason {
    MicrophoneDisconnected,
    SystemAudioDisconnected,
    CaptureOverflow,
    BackendFailed,
    RetentionLimitReached,
}

impl InterruptionReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::MicrophoneDisconnected => "microphone_disconnected",
            Self::SystemAudioDisconnected => "system_audio_disconnected",
            Self::CaptureOverflow => "capture_overflow",
            Self::BackendFailed => "backend_failed",
            Self::RetentionLimitReached => "retention_limit_reached",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "microphone_disconnected" => Some(Self::MicrophoneDisconnected),
            "system_audio_disconnected" => Some(Self::SystemAudioDisconnected),
            "capture_overflow" => Some(Self::CaptureOverflow),
            "backend_failed" => Some(Self::BackendFailed),
            "retention_limit_reached" => Some(Self::RetentionLimitReached),
            _ => None,
        }
    }
}

/// Audio retention policy for a meeting recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MeetingRetentionPolicy {
    /// Do not keep raw PCM on disk after transcription completes.
    #[default]
    DiscardAfterTranscription,
    /// Retain canonical mono 16 kHz PCM on disk up to `max_bytes` so the saved
    /// meeting can be reopened and re-transcribed later.
    RetainAudio { max_bytes: u64 },
}

/// Persistent session metadata for a meeting.
///
/// `Debug` output redacts the user-supplied `title`.
#[derive(Clone, PartialEq, Eq)]
pub struct MeetingMetadata {
    pub id: MeetingId,
    pub title: String,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub duration: Duration,
    pub requested_source: MeetingSource,
    pub effective_source: MeetingSource,
    pub status: MeetingStatus,
    pub model: ModelSelection,
    pub language: Option<String>,
    pub retention_policy: MeetingRetentionPolicy,
    pub retained_audio_bytes: u64,
    pub retained_audio_available: bool,
    pub audio_samples: u64,
    pub chunks_processed: u64,
    pub dropped_frames: u64,
    pub peak_buffer_samples: usize,
    pub interruption: Option<InterruptionReason>,
    pub degraded_system_audio: Option<SystemAudioUnavailableReason>,
}

impl fmt::Debug for MeetingMetadata {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingMetadata")
            .field("id", &self.id)
            .field("title", &"<redacted>")
            .field("created_at_unix_ms", &self.created_at_unix_ms)
            .field("updated_at_unix_ms", &self.updated_at_unix_ms)
            .field("duration", &self.duration)
            .field("requested_source", &self.requested_source)
            .field("effective_source", &self.effective_source)
            .field("status", &self.status)
            .field("model", &self.model)
            .field("language", &self.language)
            .field("retention_policy", &self.retention_policy)
            .field("retained_audio_bytes", &self.retained_audio_bytes)
            .field("retained_audio_available", &self.retained_audio_available)
            .field("audio_samples", &self.audio_samples)
            .field("chunks_processed", &self.chunks_processed)
            .field("dropped_frames", &self.dropped_frames)
            .field("peak_buffer_samples", &self.peak_buffer_samples)
            .field("interruption", &self.interruption)
            .field("degraded_system_audio", &self.degraded_system_audio)
            .finish()
    }
}

/// One transcribed turn within a meeting.
///
/// `Debug` output redacts the transcript text.
#[derive(Clone, PartialEq, Eq)]
pub struct MeetingTurn {
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub speaker: Option<usize>,
    pub text: String,
}

impl fmt::Debug for MeetingTurn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingTurn")
            .field("start_ms", &self.start_ms)
            .field("end_ms", &self.end_ms)
            .field("speaker", &self.speaker)
            .field("text", &"<redacted>")
            .finish()
    }
}

/// Explicit export format for a saved meeting transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingExportFormat {
    PlainText,
    Markdown,
    Json,
}

/// Saved meeting containing session metadata, ordered turns and local summary.
///
/// `Debug` output redacts transcript text, summary and title.
#[derive(Clone, PartialEq, Eq)]
pub struct SavedMeeting {
    pub metadata: MeetingMetadata,
    pub turns: Vec<MeetingTurn>,
    pub summary: String,
}

impl fmt::Debug for SavedMeeting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SavedMeeting")
            .field("metadata", &self.metadata)
            .field("turn_count", &self.turns.len())
            .field("summary", &"<redacted>")
            .finish()
    }
}

impl SavedMeeting {
    /// Join all turn texts with newlines.
    pub fn full_text(&self) -> String {
        self.turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Format the saved meeting for explicit user export.
    pub fn export(&self, format: MeetingExportFormat) -> String {
        match format {
            MeetingExportFormat::PlainText => {
                let mut lines = Vec::new();
                for turn in &self.turns {
                    let timestamp = format_timestamp_ms(turn.start_ms);
                    match turn.speaker {
                        Some(speaker) => {
                            lines.push(format!("[{timestamp}] Speaker {speaker}: {}", turn.text))
                        }
                        None => lines.push(format!("[{timestamp}] {}", turn.text)),
                    }
                }
                lines.join("\n")
            }
            MeetingExportFormat::Markdown => {
                let mut out = String::new();
                let title = if self.metadata.title.trim().is_empty() {
                    format!("Meeting {}", self.metadata.id.get())
                } else {
                    self.metadata.title.clone()
                };
                out.push_str(&format!("# {title}\n\n"));
                if !self.summary.is_empty() {
                    out.push_str("## Summary\n\n");
                    out.push_str(&self.summary);
                    out.push_str("\n\n");
                }
                out.push_str("## Transcript\n\n");
                for turn in &self.turns {
                    let timestamp = format_timestamp_ms(turn.start_ms);
                    match turn.speaker {
                        Some(speaker) => out.push_str(&format!(
                            "- **[{timestamp}] Speaker {speaker}:** {}\n",
                            turn.text
                        )),
                        None => out.push_str(&format!("- **[{timestamp}]** {}\n", turn.text)),
                    }
                }
                out
            }
            MeetingExportFormat::Json => serialize_saved_meeting(self),
        }
    }

    /// Write an explicit user export to `path`.
    pub fn save_export(
        &self,
        path: &Path,
        format: MeetingExportFormat,
    ) -> Result<(), MeetingError> {
        fs::write(path, self.export(format)).map_err(|_| MeetingError::Io)
    }
}

fn format_timestamp_ms(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// Local, offline extractive summary of meeting transcript text.
///
/// Groups unique sentences into `Highlights`, `Decisions` and `Follow-ups`
/// while preserving internal dots in decimals, email addresses and domain names.
pub fn summarize(text: &str) -> String {
    static DECISION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:we agreed|we decided|decisions?|approved|we chose|we will go with)\b",
        )
        .expect("valid decision regex")
    });
    static FOLLOW_UP: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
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
        let sentence = text[start..end].trim();
        start = end;
        if sentence.chars().count() < 4 || !seen.insert(sentence.to_lowercase()) {
            continue;
        }
        let kind = if DECISION.is_match(sentence) {
            1
        } else if FOLLOW_UP.is_match(sentence) {
            2
        } else {
            0
        };
        groups[kind].push(sentence);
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

/// Bounded mixer that combines microphone PCM with a bounded ring buffer of
/// remote/system audio (matching the 250 ms ring design of the macOS capture path).
///
/// The microphone clock drives output timing; remote audio never accumulates
/// beyond `capacity` samples and never leaks into the next recording once reset.
pub struct MeetingAudioMixer {
    remote: Vec<i16>,
    start: usize,
    count: usize,
}

impl fmt::Debug for MeetingAudioMixer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingAudioMixer")
            .field("capacity", &self.remote.len())
            .field("buffered_samples", &self.count)
            .finish()
    }
}

impl Default for MeetingAudioMixer {
    fn default() -> Self {
        Self::new(DEFAULT_REMOTE_RING_CAPACITY)
    }
}

impl MeetingAudioMixer {
    /// Create a mixer with a bounded remote ring buffer of `remote_capacity` samples.
    pub fn new(remote_capacity: usize) -> Self {
        let capacity = remote_capacity.max(1);
        Self {
            remote: vec![0; capacity],
            start: 0,
            count: 0,
        }
    }

    /// Number of remote samples currently buffered.
    pub const fn remote_buffered(&self) -> usize {
        self.count
    }

    /// Maximum remote samples retained before oldest samples are overwritten.
    pub fn remote_capacity(&self) -> usize {
        self.remote.len()
    }

    /// Clear and zero the remote ring buffer.
    pub fn reset_remote(&mut self) {
        self.start = 0;
        self.count = 0;
        self.remote.fill(0);
    }

    /// Append normalized floating-point remote samples (`-1.0..=1.0`).
    /// Non-finite values are converted to silence (`0`).
    pub fn push_remote_f32(&mut self, samples: &[f32]) {
        for &value in samples {
            let pcm = if value.is_finite() {
                (value.clamp(-1.0, 1.0) * 32_767.0) as i16
            } else {
                0
            };
            self.push_remote_sample(pcm);
        }
    }

    /// Append signed 16-bit remote samples.
    pub fn push_remote_i16(&mut self, samples: &[i16]) {
        for &sample in samples {
            self.push_remote_sample(sample);
        }
    }

    fn push_remote_sample(&mut self, sample: i16) {
        let capacity = self.remote.len();
        let write_index = (self.start + self.count) % capacity;
        self.remote[write_index] = sample;
        if self.count < capacity {
            self.count += 1;
        } else {
            self.start = (self.start + 1) % capacity;
        }
    }

    /// Mix `mic` samples with available buffered remote samples, saturating at
    /// `i16::MIN..=i16::MAX`, and append the result to `out`.
    pub fn mix_into(&mut self, mic: &[i16], out: &mut Vec<i16>) {
        out.reserve(mic.len());
        let capacity = self.remote.len();
        for &sample in mic {
            let mut mixed = i32::from(sample);
            if self.count > 0 {
                mixed += i32::from(self.remote[self.start]);
                self.start = (self.start + 1) % capacity;
                self.count -= 1;
            }
            out.push(mixed.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
        }
    }
}

/// Configuration for bounded chunking and quiet-point turn splitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeetingChunkConfig {
    pub max_chunk_samples: usize,
    pub quiet_search_start_samples: usize,
    pub quiet_window_samples: usize,
    pub min_turn_samples: usize,
    pub silence_threshold: u16,
    pub max_buffered_samples: usize,
}

impl Default for MeetingChunkConfig {
    fn default() -> Self {
        Self {
            max_chunk_samples: DEFAULT_MAX_CHUNK_SAMPLES,
            quiet_search_start_samples: DEFAULT_QUIET_SEARCH_START_SAMPLES,
            quiet_window_samples: DEFAULT_QUIET_WINDOW_SAMPLES,
            min_turn_samples: DEFAULT_MIN_TURN_SAMPLES,
            silence_threshold: DEFAULT_SILENCE_THRESHOLD,
            max_buffered_samples: DEFAULT_MAX_BUFFERED_SAMPLES,
        }
    }
}

impl MeetingChunkConfig {
    pub fn validate(&self) -> Result<(), MeetingError> {
        if self.max_chunk_samples == 0
            || self.quiet_window_samples == 0
            || self.min_turn_samples == 0
            || self.quiet_search_start_samples >= self.max_chunk_samples
            || self.max_chunk_samples - self.quiet_search_start_samples < self.quiet_window_samples
            || self.max_buffered_samples < self.max_chunk_samples
        {
            return Err(MeetingError::InvalidConfiguration);
        }
        Ok(())
    }
}

/// Optional speaker diarization span for turn segmentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeakerSpan {
    pub speaker_id: usize,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

/// Result of choosing a bounded turn cut in the rolling PCM buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnCut {
    /// Number of samples to consume from the front of the rolling buffer.
    pub len: usize,
    /// Dominant 1-based speaker ID within the cut, if diarization spans exist.
    pub speaker: Option<usize>,
    /// Sample offset within this cut where the dominant speaker starts.
    pub onset: Option<usize>,
}

/// Choose the next bounded turn boundary in `pcm`.
///
/// Speaker changes split turns when diarization spans are provided. Otherwise,
/// uninterrupted speech is capped at `config.max_chunk_samples` and cut at the
/// quietest window in `quiet_search_start_samples..max_chunk_samples`, keeping
/// the tail for the next pass.
pub fn find_turn_cut(
    pcm: &[i16],
    offset: usize,
    end: usize,
    segments: &[SpeakerSpan],
    final_block: bool,
    config: &MeetingChunkConfig,
) -> Option<TurnCut> {
    let max = end.saturating_sub(offset).min(pcm.len());
    if max == 0 {
        return None;
    }

    let samples_per_ms = (MEETING_SAMPLE_RATE_HZ / 1_000) as usize;
    let mut spans: Vec<(usize, usize, usize)> = segments
        .iter()
        .filter_map(|segment| {
            let a = (segment.start_ms as usize)
                .saturating_mul(samples_per_ms)
                .saturating_sub(offset);
            let b = match segment.end_ms {
                Some(end_ms) => (end_ms as usize)
                    .saturating_mul(samples_per_ms)
                    .saturating_sub(offset)
                    .min(max),
                None => max,
            };
            (b.saturating_sub(a) >= config.min_turn_samples).then_some((
                a,
                b,
                segment.speaker_id.saturating_add(1),
            ))
        })
        .collect();
    spans.sort_unstable();

    let mut boundary = max;
    if let Some(&(start, mut last, id)) = spans.first() {
        let min_change_gap = config.min_turn_samples.saturating_mul(3);
        for &(a, b, next) in &spans[1..] {
            if next != id && a >= start.saturating_add(min_change_gap) && b > last {
                boundary = if a >= last { (a + last) / 2 } else { a };
                break;
            }
            last = last.max(b);
        }
        let pause_threshold = config.min_turn_samples.saturating_mul(7) + 800;
        let pause_tail = pause_threshold / 2;
        if boundary == max && max > last.saturating_add(pause_threshold) {
            boundary = last.saturating_add(pause_tail);
        }
    }

    if boundary > config.max_chunk_samples {
        let search_slice = &pcm[config.quiet_search_start_samples..config.max_chunk_samples];
        let quiet_index = search_slice
            .chunks_exact(config.quiet_window_samples)
            .enumerate()
            .min_by_key(|(_, window)| {
                window
                    .iter()
                    .map(|sample| u64::from(sample.unsigned_abs()))
                    .sum::<u64>()
            })
            .map(|(index, _)| index)
            .unwrap_or(0);
        boundary = config.quiet_search_start_samples
            + quiet_index * config.quiet_window_samples
            + config.quiet_window_samples / 2;
    } else if boundary == max && !final_block {
        return None;
    }

    let speaker = spans
        .iter()
        .filter(|(a, _, _)| *a < boundary)
        .max_by_key(|(a, b, _)| (*b).min(boundary).saturating_sub(*a))
        .map(|span| span.2);
    let onset = speaker.and_then(|id| spans.iter().find(|span| span.2 == id).map(|span| span.0));
    Some(TurnCut {
        len: boundary,
        speaker,
        onset,
    })
}

/// One bounded packet yielded by a [`MeetingAudioSource`].
///
/// `Debug` output never prints audio samples.
#[derive(Clone, PartialEq, Eq)]
pub enum MeetingAudioPacket {
    /// Canonical mono 16 kHz signed 16-bit PCM samples.
    Audio {
        samples: Vec<i16>,
        dropped_frames: u64,
        speaker_spans: Vec<SpeakerSpan>,
    },
    /// System audio stopped or became unavailable mid-meeting.
    SystemAudioLost(SystemAudioUnavailableReason),
    /// Capture was interrupted mid-meeting (e.g., microphone disconnect).
    Interrupted(InterruptionReason),
}

impl fmt::Debug for MeetingAudioPacket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Audio {
                samples,
                dropped_frames,
                speaker_spans,
            } => formatter
                .debug_struct("Audio")
                .field("sample_count", &samples.len())
                .field("dropped_frames", dropped_frames)
                .field("speaker_spans", &speaker_spans.len())
                .finish(),
            Self::SystemAudioLost(reason) => formatter
                .debug_tuple("SystemAudioLost")
                .field(reason)
                .finish(),
            Self::Interrupted(reason) => {
                formatter.debug_tuple("Interrupted").field(reason).finish()
            }
        }
    }
}

/// Streaming meeting audio source.
///
/// Concrete capture adapters supply live mixed PCM; tests supply deterministic
/// packet streams without hardware.
pub trait MeetingAudioSource {
    /// Return the next bounded packet, or `Ok(None)` when recording ends normally.
    fn next_packet(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<MeetingAudioPacket>, MeetingError>;
}

/// Safe backend failure categories for meeting transcription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingBackendError {
    Unavailable,
    Disconnected,
    Timeout,
    Rejected,
    NoSpeechDetected,
    Cancelled,
}

/// Request metadata for one bounded meeting transcription chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingBackendRequest {
    pub meeting: MeetingId,
    pub chunk_index: u64,
    pub model: ModelSelection,
    pub language: Option<String>,
}

/// Service boundary for transcribing bounded meeting audio chunks.
pub trait MeetingTranscriptionBackend {
    fn begin_chunk(&mut self, request: MeetingBackendRequest) -> Result<(), MeetingBackendError>;
    fn send_audio(
        &mut self,
        meeting: MeetingId,
        samples: &[i16],
    ) -> Result<(), MeetingBackendError>;
    fn finish_chunk(
        &mut self,
        meeting: MeetingId,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, MeetingBackendError>;
    fn cancel_meeting(&mut self, meeting: MeetingId);
}

/// Observable events emitted while recording, transcribing or re-transcribing a meeting.
///
/// `Debug` output redacts transcript text through [`MeetingTurn`].
#[derive(Clone, PartialEq, Eq)]
pub enum MeetingEvent {
    Started {
        id: MeetingId,
        effective_source: MeetingSource,
    },
    SystemAudioDegraded {
        id: MeetingId,
        reason: SystemAudioUnavailableReason,
        remediation: &'static str,
    },
    Turn {
        id: MeetingId,
        turn: MeetingTurn,
    },
    Interrupted {
        id: MeetingId,
        reason: InterruptionReason,
        saved: bool,
    },
    Completed {
        id: MeetingId,
        turns: usize,
        duration: Duration,
    },
    Retranscribed {
        id: MeetingId,
        turns: usize,
        model: ModelSelection,
    },
}

impl fmt::Debug for MeetingEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started {
                id,
                effective_source,
            } => formatter
                .debug_struct("Started")
                .field("id", id)
                .field("effective_source", effective_source)
                .finish(),
            Self::SystemAudioDegraded {
                id,
                reason,
                remediation,
            } => formatter
                .debug_struct("SystemAudioDegraded")
                .field("id", id)
                .field("reason", reason)
                .field("remediation", remediation)
                .finish(),
            Self::Turn { id, turn } => formatter
                .debug_struct("Turn")
                .field("id", id)
                .field("turn", turn)
                .finish(),
            Self::Interrupted { id, reason, saved } => formatter
                .debug_struct("Interrupted")
                .field("id", id)
                .field("reason", reason)
                .field("saved", saved)
                .finish(),
            Self::Completed {
                id,
                turns,
                duration,
            } => formatter
                .debug_struct("Completed")
                .field("id", id)
                .field("turns", turns)
                .field("duration", duration)
                .finish(),
            Self::Retranscribed { id, turns, model } => formatter
                .debug_struct("Retranscribed")
                .field("id", id)
                .field("turns", turns)
                .field("model", model)
                .finish(),
        }
    }
}

/// Typed meeting error. Never contains transcript text, audio samples or paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingError {
    Cancelled,
    PermissionRequired {
        kind: MeetingPermissionKind,
        status: MeetingPermissionStatus,
        remediation: &'static str,
    },
    SystemAudioUnavailable {
        reason: SystemAudioUnavailableReason,
        remediation: &'static str,
    },
    InvalidConfiguration,
    NotFound(MeetingId),
    RetainedAudioUnavailable(MeetingId),
    CorruptData,
    Io,
    Backend(MeetingBackendError),
    BufferStalled,
    Exhausted,
}

impl fmt::Display for MeetingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("meeting recording was cancelled"),
            Self::PermissionRequired {
                kind,
                status,
                remediation,
            } => write!(
                formatter,
                "meeting permission {kind:?} is {status:?}: {remediation}"
            ),
            Self::SystemAudioUnavailable {
                reason,
                remediation,
            } => write!(
                formatter,
                "system audio is unavailable ({reason:?}): {remediation}"
            ),
            Self::InvalidConfiguration => formatter.write_str("invalid meeting configuration"),
            Self::NotFound(id) => write!(formatter, "saved meeting {} was not found", id.get()),
            Self::RetainedAudioUnavailable(id) => write!(
                formatter,
                "retained audio for meeting {} is unavailable",
                id.get()
            ),
            Self::CorruptData => formatter.write_str("saved meeting data is malformed"),
            Self::Io => formatter.write_str("meeting storage I/O failed"),
            Self::Backend(error) => {
                write!(formatter, "meeting transcription backend failed: {error:?}")
            }
            Self::BufferStalled => formatter.write_str("meeting audio processing stalled"),
            Self::Exhausted => formatter.write_str("meeting identifiers are exhausted"),
        }
    }
}

impl std::error::Error for MeetingError {}

/// Request to record and transcribe a new meeting.
///
/// `Debug` output redacts the user-supplied `title`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct MeetingRequest {
    pub title: String,
    pub source: MeetingSource,
    pub system_audio_fallback: SystemAudioFallbackPolicy,
    pub model: ModelSelection,
    pub language: Option<String>,
    pub retention_policy: MeetingRetentionPolicy,
    pub chunk_config: MeetingChunkConfig,
    pub created_at_unix_ms: u64,
}

impl fmt::Debug for MeetingRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingRequest")
            .field("title", &"<redacted>")
            .field("source", &self.source)
            .field("system_audio_fallback", &self.system_audio_fallback)
            .field("model", &self.model)
            .field("language", &self.language)
            .field("retention_policy", &self.retention_policy)
            .field("chunk_config", &self.chunk_config)
            .field("created_at_unix_ms", &self.created_at_unix_ms)
            .finish()
    }
}

/// Persistent atomic store for saved meeting metadata, transcripts and optional
/// retained canonical PCM audio.
///
/// `Debug` output never reveals filesystem paths.
#[derive(Clone)]
pub struct MeetingStore {
    root: PathBuf,
}

impl fmt::Debug for MeetingStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeetingStore")
            .finish_non_exhaustive()
    }
}

impl MeetingStore {
    /// Create a store backed by `root`. The directory is created on demand with
    /// owner-only permissions on Unix.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn ensure_root(&self) -> Result<(), MeetingError> {
        fs::create_dir_all(&self.root).map_err(|_| MeetingError::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))
                .map_err(|_| MeetingError::Io)?;
        }
        Ok(())
    }

    fn metadata_path(&self, id: MeetingId) -> PathBuf {
        self.root.join(format!("meeting-{}.json", id.get()))
    }

    fn audio_path(&self, id: MeetingId) -> PathBuf {
        self.root.join(format!("meeting-{}.pcm", id.get()))
    }

    fn temp_path(&self, prefix: &str, id: MeetingId) -> PathBuf {
        let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
        self.root
            .join(format!(".{prefix}-{}-{nonce}.tmp", id.get()))
    }

    /// Atomically persist a saved meeting's metadata and transcript.
    pub fn save(&self, meeting: &SavedMeeting) -> Result<(), MeetingError> {
        self.ensure_root()?;
        let encoded = serialize_saved_meeting(meeting);
        let temp_path = self.temp_path("meeting-json", meeting.metadata.id);
        let target_path = self.metadata_path(meeting.metadata.id);

        let write_result = (|| -> Result<(), MeetingError> {
            let mut file = create_private_file(&temp_path)?;
            file.write_all(encoded.as_bytes())
                .map_err(|_| MeetingError::Io)?;
            file.sync_all().map_err(|_| MeetingError::Io)?;
            drop(file);
            fs::rename(&temp_path, &target_path).map_err(|_| MeetingError::Io)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }

    /// Load a previously saved meeting from disk.
    pub fn load(&self, id: MeetingId) -> Result<SavedMeeting, MeetingError> {
        let path = self.metadata_path(id);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(MeetingError::NotFound(id));
            }
            Err(_) => return Err(MeetingError::Io),
        };
        let mut saved = deserialize_saved_meeting(&content)?;
        if saved.metadata.id != id {
            return Err(MeetingError::CorruptData);
        }
        let audio_bytes = self.retained_audio_bytes(id);
        saved.metadata.retained_audio_available = audio_bytes > 0;
        saved.metadata.retained_audio_bytes = audio_bytes;
        Ok(saved)
    }

    /// List metadata for all saved meetings, sorted newest-first.
    pub fn list(&self) -> Result<Vec<MeetingMetadata>, MeetingError> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(MeetingError::Io),
        };
        let mut items = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| MeetingError::Io)?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(id) = parse_meeting_filename(name) else {
                continue;
            };
            let saved = self.load(id)?;
            items.push(saved.metadata);
        }
        items.sort_by(|a, b| {
            b.created_at_unix_ms
                .cmp(&a.created_at_unix_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(items)
    }

    /// Remove a saved meeting's metadata/transcript and any retained audio.
    pub fn delete(&self, id: MeetingId) -> Result<(), MeetingError> {
        let meta_path = self.metadata_path(id);
        match fs::remove_file(&meta_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(MeetingError::NotFound(id));
            }
            Err(_) => return Err(MeetingError::Io),
        }
        let _ = fs::remove_file(self.audio_path(id));
        Ok(())
    }

    /// Return whether retained PCM exists on disk for `id`.
    pub fn retained_audio_exists(&self, id: MeetingId) -> bool {
        self.retained_audio_bytes(id) > 0
    }

    /// Return the byte length of retained PCM on disk for `id`, or `0` if absent.
    pub fn retained_audio_bytes(&self, id: MeetingId) -> u64 {
        fs::metadata(self.audio_path(id))
            .map(|meta| meta.len())
            .unwrap_or(0)
    }

    /// Open retained canonical PCM for streaming bounded re-transcription.
    pub fn open_retained_audio(
        &self,
        id: MeetingId,
    ) -> Result<RetainedMeetingAudioReader, MeetingError> {
        let path = self.audio_path(id);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(MeetingError::RetainedAudioUnavailable(id));
            }
            Err(_) => return Err(MeetingError::Io),
        };
        Ok(RetainedMeetingAudioReader {
            reader: BufReader::with_capacity(RETAINED_IO_BUFFER_BYTES, file),
            read_block_samples: 8_000,
        })
    }

    fn begin_audio_writer(
        &self,
        id: MeetingId,
        max_bytes: u64,
    ) -> Result<RetainedAudioWriter, MeetingError> {
        self.ensure_root()?;
        let temp_path = self.temp_path("meeting-pcm", id);
        let final_path = self.audio_path(id);
        let file = create_private_file(&temp_path)?;
        Ok(RetainedAudioWriter {
            writer: Some(BufWriter::with_capacity(RETAINED_IO_BUFFER_BYTES, file)),
            temp_path,
            final_path,
            bytes_written: 0,
            max_bytes,
            committed: false,
        })
    }

    fn remove_retained_audio(&self, id: MeetingId) {
        let _ = fs::remove_file(self.audio_path(id));
    }
}

fn create_private_file(path: &Path) -> Result<File, MeetingError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| MeetingError::Io)
}

fn parse_meeting_filename(name: &str) -> Option<MeetingId> {
    let rest = name.strip_prefix("meeting-")?.strip_suffix(".json")?;
    let numeric: u64 = rest.parse().ok()?;
    MeetingId::new(numeric)
}

struct RetainedAudioWriter {
    writer: Option<BufWriter<File>>,
    temp_path: PathBuf,
    final_path: PathBuf,
    bytes_written: u64,
    max_bytes: u64,
    committed: bool,
}

impl RetainedAudioWriter {
    fn append(&mut self, samples: &[i16]) -> Result<(), MeetingError> {
        let incoming_bytes = (samples.len() as u64).saturating_mul(2);
        if self.bytes_written.saturating_add(incoming_bytes) > self.max_bytes {
            return Err(MeetingError::Io);
        }
        let Some(writer) = self.writer.as_mut() else {
            return Err(MeetingError::Io);
        };
        let mut bytes = [0u8; 1024];
        for chunk in samples.chunks(bytes.len() / 2) {
            for (index, &sample) in chunk.iter().enumerate() {
                let le = sample.to_le_bytes();
                bytes[index * 2] = le[0];
                bytes[index * 2 + 1] = le[1];
            }
            writer
                .write_all(&bytes[..chunk.len() * 2])
                .map_err(|_| MeetingError::Io)?;
        }
        self.bytes_written = self.bytes_written.saturating_add(incoming_bytes);
        Ok(())
    }

    fn commit(mut self) -> Result<u64, MeetingError> {
        if let Some(mut writer) = self.writer.take() {
            writer.flush().map_err(|_| MeetingError::Io)?;
            let file = writer.into_inner().map_err(|_| MeetingError::Io)?;
            file.sync_all().map_err(|_| MeetingError::Io)?;
        }
        fs::rename(&self.temp_path, &self.final_path).map_err(|_| MeetingError::Io)?;
        self.committed = true;
        Ok(self.bytes_written)
    }

    fn discard(mut self) {
        self.writer = None;
        let _ = fs::remove_file(&self.temp_path);
        self.committed = true;
    }
}

impl Drop for RetainedAudioWriter {
    fn drop(&mut self) {
        if !self.committed {
            self.writer = None;
            let _ = fs::remove_file(&self.temp_path);
        }
    }
}

/// Bounded streaming reader over retained canonical PCM for re-transcription.
pub struct RetainedMeetingAudioReader {
    reader: BufReader<File>,
    read_block_samples: usize,
}

impl fmt::Debug for RetainedMeetingAudioReader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RetainedMeetingAudioReader")
            .field("read_block_samples", &self.read_block_samples)
            .finish()
    }
}

impl MeetingAudioSource for RetainedMeetingAudioReader {
    fn next_packet(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<MeetingAudioPacket>, MeetingError> {
        if cancelled() {
            return Err(MeetingError::Cancelled);
        }
        let mut raw = vec![0u8; self.read_block_samples * 2];
        let mut filled = 0;
        while filled < raw.len() {
            match self.reader.read(&mut raw[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => return Err(MeetingError::Io),
            }
        }
        if filled == 0 {
            return Ok(None);
        }
        let sample_count = filled / 2;
        let mut samples = Vec::with_capacity(sample_count);
        for pair in raw[..sample_count * 2].as_chunks::<2>().0 {
            samples.push(i16::from_le_bytes(*pair));
        }
        Ok(Some(MeetingAudioPacket::Audio {
            samples,
            dropped_frames: 0,
            speaker_spans: Vec::new(),
        }))
    }
}

/// Owns monotonic meeting IDs and drives recording, chunked transcription,
/// interruption recovery, persistence and re-transcription.
#[derive(Debug, Default)]
pub struct MeetingWorkflow {
    next_id: u64,
}

impl MeetingWorkflow {
    pub fn new() -> Self {
        Self::default()
    }

    /// Initialize a workflow whose next meeting ID is strictly greater than any
    /// meeting already persisted in `store`.
    pub fn from_store(store: &MeetingStore) -> Result<Self, MeetingError> {
        let max_id = store
            .list()?
            .into_iter()
            .map(|meta| meta.id.get())
            .max()
            .unwrap_or(0);
        Ok(Self { next_id: max_id })
    }

    fn allocate_id(&mut self) -> Result<MeetingId, MeetingError> {
        let next = self.next_id.checked_add(1).ok_or(MeetingError::Exhausted)?;
        self.next_id = next;
        Ok(MeetingId(next))
    }

    /// Record and transcribe a meeting, persisting metadata and transcript
    /// atomically to `store`.
    ///
    /// - Permissions are checked before opening audio or starting the backend.
    /// - Long meetings are processed in bounded windows so memory does not grow
    ///   with meeting duration.
    /// - Mid-meeting system-audio loss falls back to microphone-only capture
    ///   when [`SystemAudioFallbackPolicy::FallbackToMicrophone`] is selected.
    /// - Capture interruptions or mid-meeting backend failures flush and save a
    ///   recoverable [`MeetingStatus::Interrupted`] record rather than losing
    ///   earlier turns.
    /// - Cancellation aborts the backend and removes temporary audio without
    ///   saving a meeting.
    #[allow(clippy::too_many_arguments)]
    pub fn record_and_transcribe<P, S, B>(
        &mut self,
        store: &MeetingStore,
        permissions: &P,
        source: &mut S,
        backend: &mut B,
        request: MeetingRequest,
        cancelled: &dyn Fn() -> bool,
        observer: &mut dyn FnMut(MeetingEvent),
    ) -> Result<SavedMeeting, MeetingError>
    where
        P: MeetingPermissions,
        S: MeetingAudioSource,
        B: MeetingTranscriptionBackend,
    {
        request.chunk_config.validate()?;
        if cancelled() {
            return Err(MeetingError::Cancelled);
        }

        let plan =
            check_meeting_permissions(request.source, request.system_audio_fallback, permissions)?;
        let id = self.allocate_id()?;
        let desktop = permissions.desktop();

        let mut effective_source = plan.effective;
        let mut degraded_system_audio = plan.degraded.map(|item| item.reason);

        observer(MeetingEvent::Started {
            id,
            effective_source,
        });
        if let Some(degraded) = plan.degraded {
            observer(MeetingEvent::SystemAudioDegraded {
                id,
                reason: degraded.reason,
                remediation: degraded.remediation,
            });
        }

        let mut retention_writer = match request.retention_policy {
            MeetingRetentionPolicy::DiscardAfterTranscription => None,
            MeetingRetentionPolicy::RetainAudio { max_bytes } => {
                if max_bytes < 2 {
                    return Err(MeetingError::InvalidConfiguration);
                }
                Some(store.begin_audio_writer(id, max_bytes)?)
            }
        };

        let mut pcm: Vec<i16> = Vec::new();
        let mut turns: Vec<MeetingTurn> = Vec::new();
        let mut speaker_order: Vec<usize> = Vec::new();
        let mut active_spans: Vec<SpeakerSpan> = Vec::new();
        let mut offset: usize = 0;
        let mut total_samples: u64 = 0;
        let mut chunks_processed: u64 = 0;
        let mut dropped_frames: u64 = 0;
        let mut peak_buffer_samples: usize = 0;
        let mut interruption: Option<InterruptionReason> = None;

        loop {
            if cancelled() {
                backend.cancel_meeting(id);
                if let Some(writer) = retention_writer.take() {
                    writer.discard();
                }
                store.remove_retained_audio(id);
                return Err(MeetingError::Cancelled);
            }

            let packet = match source.next_packet(cancelled) {
                Ok(packet) => packet,
                Err(MeetingError::Cancelled) => {
                    backend.cancel_meeting(id);
                    if let Some(writer) = retention_writer.take() {
                        writer.discard();
                    }
                    store.remove_retained_audio(id);
                    return Err(MeetingError::Cancelled);
                }
                Err(other) => {
                    backend.cancel_meeting(id);
                    if let Some(writer) = retention_writer.take() {
                        writer.discard();
                    }
                    store.remove_retained_audio(id);
                    return Err(other);
                }
            };

            let mut done = false;
            match packet {
                None => {
                    done = true;
                }
                Some(MeetingAudioPacket::SystemAudioLost(reason)) => {
                    let remediation = meeting_permission_remediation(
                        desktop,
                        MeetingPermissionKind::SystemAudio,
                        MeetingPermissionStatus::Unavailable,
                    );
                    if effective_source == MeetingSource::MicrophoneAndSystemAudio
                        && request.system_audio_fallback
                            == SystemAudioFallbackPolicy::FallbackToMicrophone
                    {
                        effective_source = MeetingSource::MicrophoneOnly;
                        degraded_system_audio = Some(reason);
                        observer(MeetingEvent::SystemAudioDegraded {
                            id,
                            reason,
                            remediation,
                        });
                        continue;
                    } else {
                        degraded_system_audio = Some(reason);
                        interruption = Some(InterruptionReason::SystemAudioDisconnected);
                        done = true;
                    }
                }
                Some(MeetingAudioPacket::Interrupted(reason)) => {
                    interruption = Some(reason);
                    done = true;
                }
                Some(MeetingAudioPacket::Audio {
                    samples,
                    dropped_frames: dropped,
                    speaker_spans,
                }) => {
                    dropped_frames = dropped_frames.saturating_add(dropped);
                    if !speaker_spans.is_empty() {
                        active_spans.extend(speaker_spans);
                    }
                    if !samples.is_empty() {
                        if let Some(writer) = retention_writer.as_mut()
                            && writer.append(&samples).is_err()
                        {
                            // Retention limit reached: discard partial retained file so
                            // we never silently truncate retained audio, while keeping
                            // the live meeting running.
                            if let Some(writer) = retention_writer.take() {
                                writer.discard();
                            }
                        }
                        pcm.extend_from_slice(&samples);
                        total_samples = total_samples.saturating_add(samples.len() as u64);
                        peak_buffer_samples = peak_buffer_samples.max(pcm.len());
                    }
                }
            }

            let end = offset.saturating_add(pcm.len());
            let mut backend_failed = false;
            while let Some(cut) = find_turn_cut(
                &pcm,
                offset,
                end,
                &active_spans,
                done,
                &request.chunk_config,
            ) {
                if cancelled() {
                    backend.cancel_meeting(id);
                    if let Some(writer) = retention_writer.take() {
                        writer.discard();
                    }
                    store.remove_retained_audio(id);
                    return Err(MeetingError::Cancelled);
                }

                let n = cut.len;
                if n >= request.chunk_config.min_turn_samples
                    && let Some(active_sample) = pcm[..n]
                        .iter()
                        .position(|v| v.unsigned_abs() > request.chunk_config.silence_threshold)
                {
                    let chunk_request = MeetingBackendRequest {
                        meeting: id,
                        chunk_index: chunks_processed,
                        model: request.model,
                        language: request.language.clone(),
                    };
                    match transcribe_window(backend, chunk_request, &pcm[..n], cancelled) {
                        Ok(Some(text)) => {
                            let speaker = cut.speaker.map(|raw| {
                                if !speaker_order.contains(&raw) {
                                    speaker_order.push(raw);
                                }
                                speaker_order
                                    .iter()
                                    .position(|item| *item == raw)
                                    .expect("speaker just inserted")
                                    + 1
                            });
                            let start_samples =
                                offset.saturating_add(cut.onset.unwrap_or(active_sample));
                            let end_samples = offset.saturating_add(n);
                            let turn = MeetingTurn {
                                start_ms: samples_to_ms(start_samples as u64),
                                end_ms: Some(samples_to_ms(end_samples as u64)),
                                speaker,
                                text,
                            };
                            observer(MeetingEvent::Turn {
                                id,
                                turn: turn.clone(),
                            });
                            turns.push(turn);
                            chunks_processed = chunks_processed.saturating_add(1);
                        }
                        Ok(None) => {
                            chunks_processed = chunks_processed.saturating_add(1);
                        }
                        Err(MeetingBackendError::Cancelled) => {
                            backend.cancel_meeting(id);
                            if let Some(writer) = retention_writer.take() {
                                writer.discard();
                            }
                            store.remove_retained_audio(id);
                            return Err(MeetingError::Cancelled);
                        }
                        Err(_) => {
                            backend.cancel_meeting(id);
                            interruption = Some(InterruptionReason::BackendFailed);
                            backend_failed = true;
                            break;
                        }
                    }
                }

                pcm.drain(..n);
                offset = offset.saturating_add(n);
            }

            if backend_failed || done {
                break;
            }

            if pcm.len() > request.chunk_config.max_buffered_samples {
                backend.cancel_meeting(id);
                if let Some(writer) = retention_writer.take() {
                    writer.discard();
                }
                store.remove_retained_audio(id);
                return Err(MeetingError::BufferStalled);
            }
        }

        let (retained_audio_available, retained_audio_bytes) = match retention_writer.take() {
            Some(writer) if writer.bytes_written > 0 => match writer.commit() {
                Ok(bytes) => (true, bytes),
                Err(_) => (false, 0),
            },
            Some(writer) => {
                writer.discard();
                (false, 0)
            }
            None => (false, 0),
        };

        let duration = samples_to_duration(total_samples);
        let status = if interruption.is_some() {
            MeetingStatus::Interrupted
        } else {
            MeetingStatus::Completed
        };
        let joined = turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let summary = if joined.is_empty() {
            String::new()
        } else {
            summarize(&joined)
        };

        let saved = SavedMeeting {
            metadata: MeetingMetadata {
                id,
                title: request.title,
                created_at_unix_ms: request.created_at_unix_ms,
                updated_at_unix_ms: request.created_at_unix_ms,
                duration,
                requested_source: request.source,
                effective_source,
                status,
                model: request.model,
                language: request.language,
                retention_policy: request.retention_policy,
                retained_audio_bytes,
                retained_audio_available,
                audio_samples: total_samples,
                chunks_processed,
                dropped_frames,
                peak_buffer_samples,
                interruption,
                degraded_system_audio,
            },
            turns,
            summary,
        };

        store.save(&saved)?;

        match interruption {
            Some(reason) => observer(MeetingEvent::Interrupted {
                id,
                reason,
                saved: true,
            }),
            None => observer(MeetingEvent::Completed {
                id,
                turns: saved.turns.len(),
                duration,
            }),
        }

        Ok(saved)
    }

    /// Reopen a saved meeting and re-transcribe its retained canonical PCM with
    /// a new model or language, atomically updating the saved transcript on disk.
    #[allow(clippy::too_many_arguments)]
    pub fn retranscribe<B: MeetingTranscriptionBackend>(
        &mut self,
        store: &MeetingStore,
        id: MeetingId,
        model: ModelSelection,
        language: Option<String>,
        updated_at_unix_ms: u64,
        chunk_config: MeetingChunkConfig,
        backend: &mut B,
        cancelled: &dyn Fn() -> bool,
        observer: &mut dyn FnMut(MeetingEvent),
    ) -> Result<SavedMeeting, MeetingError> {
        chunk_config.validate()?;
        if cancelled() {
            return Err(MeetingError::Cancelled);
        }

        let mut existing = store.load(id)?;
        if !existing.metadata.retained_audio_available {
            return Err(MeetingError::RetainedAudioUnavailable(id));
        }

        let mut reader = store.open_retained_audio(id)?;
        let mut pcm: Vec<i16> = Vec::new();
        let mut turns: Vec<MeetingTurn> = Vec::new();
        let mut offset: usize = 0;
        let mut chunks_processed: u64 = 0;
        let mut peak_buffer_samples: usize = 0;

        loop {
            if cancelled() {
                backend.cancel_meeting(id);
                return Err(MeetingError::Cancelled);
            }
            let packet = reader.next_packet(cancelled)?;
            let done = match packet {
                None => true,
                Some(MeetingAudioPacket::Audio { samples, .. }) => {
                    pcm.extend_from_slice(&samples);
                    peak_buffer_samples = peak_buffer_samples.max(pcm.len());
                    false
                }
                Some(_) => false,
            };

            let end = offset.saturating_add(pcm.len());
            while let Some(cut) = find_turn_cut(&pcm, offset, end, &[], done, &chunk_config) {
                if cancelled() {
                    backend.cancel_meeting(id);
                    return Err(MeetingError::Cancelled);
                }
                let n = cut.len;
                if n >= chunk_config.min_turn_samples
                    && let Some(active_sample) = pcm[..n]
                        .iter()
                        .position(|v| v.unsigned_abs() > chunk_config.silence_threshold)
                {
                    let chunk_request = MeetingBackendRequest {
                        meeting: id,
                        chunk_index: chunks_processed,
                        model,
                        language: language.clone(),
                    };
                    match transcribe_window(backend, chunk_request, &pcm[..n], cancelled) {
                        Ok(Some(text)) => {
                            let turn = MeetingTurn {
                                start_ms: samples_to_ms(offset.saturating_add(active_sample) as u64),
                                end_ms: Some(samples_to_ms(offset.saturating_add(n) as u64)),
                                speaker: None,
                                text,
                            };
                            observer(MeetingEvent::Turn {
                                id,
                                turn: turn.clone(),
                            });
                            turns.push(turn);
                            chunks_processed = chunks_processed.saturating_add(1);
                        }
                        Ok(None) => {
                            chunks_processed = chunks_processed.saturating_add(1);
                        }
                        Err(MeetingBackendError::Cancelled) => {
                            backend.cancel_meeting(id);
                            return Err(MeetingError::Cancelled);
                        }
                        Err(error) => {
                            backend.cancel_meeting(id);
                            return Err(MeetingError::Backend(error));
                        }
                    }
                }
                pcm.drain(..n);
                offset = offset.saturating_add(n);
            }

            if done {
                break;
            }
        }

        let joined = turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        existing.summary = if joined.is_empty() {
            String::new()
        } else {
            summarize(&joined)
        };
        existing.turns = turns;
        existing.metadata.model = model;
        existing.metadata.language = language;
        existing.metadata.status = MeetingStatus::Completed;
        existing.metadata.interruption = None;
        existing.metadata.updated_at_unix_ms = updated_at_unix_ms;
        existing.metadata.chunks_processed = chunks_processed;
        existing.metadata.peak_buffer_samples = peak_buffer_samples;

        store.save(&existing)?;
        observer(MeetingEvent::Retranscribed {
            id,
            turns: existing.turns.len(),
            model,
        });
        Ok(existing)
    }
}

fn transcribe_window<B: MeetingTranscriptionBackend>(
    backend: &mut B,
    request: MeetingBackendRequest,
    samples: &[i16],
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<String>, MeetingBackendError> {
    let meeting = request.meeting;
    backend.begin_chunk(request)?;
    for part in samples.chunks(MEETING_AUDIO_WRITE_SAMPLES) {
        if cancelled() {
            return Err(MeetingBackendError::Cancelled);
        }
        backend.send_audio(meeting, part)?;
    }
    match backend.finish_chunk(meeting, cancelled) {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Err(MeetingBackendError::NoSpeechDetected) => Ok(None),
        Err(error) => Err(error),
    }
}

const fn samples_to_ms(samples: u64) -> u64 {
    samples.saturating_mul(1_000) / MEETING_SAMPLE_RATE_HZ as u64
}

const fn samples_to_duration(samples: u64) -> Duration {
    Duration::from_millis(samples_to_ms(samples))
}

fn model_to_str(model: ModelSelection) -> &'static str {
    match model {
        ModelSelection::ParakeetUnifiedEnglish => "parakeet_unified_english",
        ModelSelection::WhisperBase => "whisper_base",
        ModelSelection::WhisperSmall => "whisper_small",
        ModelSelection::Custom => "custom",
    }
}

fn model_from_str(value: &str) -> Option<ModelSelection> {
    match value {
        "parakeet_unified_english" => Some(ModelSelection::ParakeetUnifiedEnglish),
        "whisper_base" => Some(ModelSelection::WhisperBase),
        "whisper_small" => Some(ModelSelection::WhisperSmall),
        "custom" => Some(ModelSelection::Custom),
        _ => None,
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

fn json_string(value: &str) -> String {
    format!("\"{}\"", json_escape(value))
}

fn json_opt_string(value: Option<&str>) -> String {
    match value {
        Some(text) => json_string(text),
        None => "null".to_owned(),
    }
}

fn json_opt_u64(value: Option<u64>) -> String {
    match value {
        Some(number) => number.to_string(),
        None => "null".to_owned(),
    }
}

fn serialize_saved_meeting(meeting: &SavedMeeting) -> String {
    let meta = &meeting.metadata;
    let (retention_kind, retention_max_bytes) = match meta.retention_policy {
        MeetingRetentionPolicy::DiscardAfterTranscription => ("discard", 0u64),
        MeetingRetentionPolicy::RetainAudio { max_bytes } => ("retain", max_bytes),
    };
    let mut turns_json = String::from("[");
    for (index, turn) in meeting.turns.iter().enumerate() {
        if index > 0 {
            turns_json.push(',');
        }
        turns_json.push_str(&format!(
            "{{\"start_ms\":{},\"end_ms\":{},\"speaker\":{},\"text\":{}}}",
            turn.start_ms,
            json_opt_u64(turn.end_ms),
            json_opt_u64(turn.speaker.map(|s| s as u64)),
            json_string(&turn.text),
        ));
    }
    turns_json.push(']');

    format!(
        concat!(
            "{{\"schema_version\":{},\"metadata\":{{",
            "\"id\":{},\"title\":{},\"created_at_unix_ms\":{},\"updated_at_unix_ms\":{},",
            "\"duration_ms\":{},\"requested_source\":{},\"effective_source\":{},\"status\":{},",
            "\"model\":{},\"language\":{},\"retention_kind\":{},\"retention_max_bytes\":{},",
            "\"retained_audio_bytes\":{},\"retained_audio_available\":{},",
            "\"audio_samples\":{},\"chunks_processed\":{},\"dropped_frames\":{},",
            "\"peak_buffer_samples\":{},\"interruption\":{},\"degraded_system_audio\":{}",
            "}},\"turns\":{},\"summary\":{}}}"
        ),
        SCHEMA_VERSION,
        meta.id.get(),
        json_string(&meta.title),
        meta.created_at_unix_ms,
        meta.updated_at_unix_ms,
        meta.duration.as_millis() as u64,
        json_string(meta.requested_source.as_str()),
        json_string(meta.effective_source.as_str()),
        json_string(meta.status.as_str()),
        json_string(model_to_str(meta.model)),
        json_opt_string(meta.language.as_deref()),
        json_string(retention_kind),
        retention_max_bytes,
        meta.retained_audio_bytes,
        meta.retained_audio_available,
        meta.audio_samples,
        meta.chunks_processed,
        meta.dropped_frames,
        meta.peak_buffer_samples,
        json_opt_string(meta.interruption.map(InterruptionReason::as_str)),
        json_opt_string(
            meta.degraded_system_audio
                .map(SystemAudioUnavailableReason::as_str)
        ),
        turns_json,
        json_string(&meeting.summary),
    )
}

#[derive(Debug)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(u64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<JsonValue, MeetingError> {
        let value = self.parse_value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(MeetingError::CorruptData);
        }
        Ok(value)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\n' | b'\r' | b'\t' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, MeetingError> {
        if depth > MAX_JSON_DEPTH {
            return Err(MeetingError::CorruptData);
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => {
                self.expect_literal(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            Some(b'f') => {
                self.expect_literal(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            Some(b'n') => {
                self.expect_literal(b"null")?;
                Ok(JsonValue::Null)
            }
            Some(b'0'..=b'9') => self.parse_u64().map(JsonValue::Number),
            _ => Err(MeetingError::CorruptData),
        }
    }

    fn expect_literal(&mut self, literal: &[u8]) -> Result<(), MeetingError> {
        if self.bytes.get(self.pos..self.pos + literal.len()) == Some(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err(MeetingError::CorruptData)
        }
    }

    fn parse_u64(&mut self) -> Result<u64, MeetingError> {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| MeetingError::CorruptData)?;
        slice.parse::<u64>().map_err(|_| MeetingError::CorruptData)
    }

    fn parse_string(&mut self) -> Result<String, MeetingError> {
        if self.peek() != Some(b'"') {
            return Err(MeetingError::CorruptData);
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or(MeetingError::CorruptData)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                self.expect_literal(b"\\u")?;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(MeetingError::CorruptData);
                                }
                                let combined = 0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00);
                                let ch =
                                    char::from_u32(combined).ok_or(MeetingError::CorruptData)?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(u32::from(code))
                                    .ok_or(MeetingError::CorruptData)?;
                                out.push(ch);
                            }
                        }
                        _ => return Err(MeetingError::CorruptData),
                    }
                }
                0x00..=0x1F => return Err(MeetingError::CorruptData),
                _ => {
                    let rest = std::str::from_utf8(&self.bytes[self.pos..])
                        .map_err(|_| MeetingError::CorruptData)?;
                    let ch = rest.chars().next().ok_or(MeetingError::CorruptData)?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err(MeetingError::CorruptData)
    }

    fn parse_hex4(&mut self) -> Result<u16, MeetingError> {
        let hex = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or(MeetingError::CorruptData)?;
        let text = std::str::from_utf8(hex).map_err(|_| MeetingError::CorruptData)?;
        self.pos += 4;
        u16::from_str_radix(text, 16).map_err(|_| MeetingError::CorruptData)
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, MeetingError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(MeetingError::CorruptData),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, MeetingError> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(MeetingError::CorruptData);
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            map.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(MeetingError::CorruptData),
            }
        }
    }
}

fn expect_obj(value: &JsonValue) -> Result<&BTreeMap<String, JsonValue>, MeetingError> {
    match value {
        JsonValue::Object(map) => Ok(map),
        _ => Err(MeetingError::CorruptData),
    }
}

fn expect_str<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a str, MeetingError> {
    match map.get(key) {
        Some(JsonValue::String(s)) => Ok(s.as_str()),
        _ => Err(MeetingError::CorruptData),
    }
}

fn expect_opt_str<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<&'a str>, MeetingError> {
    match map.get(key) {
        Some(JsonValue::Null) | None => Ok(None),
        Some(JsonValue::String(s)) => Ok(Some(s.as_str())),
        _ => Err(MeetingError::CorruptData),
    }
}

fn expect_u64(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, MeetingError> {
    match map.get(key) {
        Some(JsonValue::Number(n)) => Ok(*n),
        _ => Err(MeetingError::CorruptData),
    }
}

fn expect_opt_u64(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<u64>, MeetingError> {
    match map.get(key) {
        Some(JsonValue::Null) | None => Ok(None),
        Some(JsonValue::Number(n)) => Ok(Some(*n)),
        _ => Err(MeetingError::CorruptData),
    }
}

fn expect_bool(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, MeetingError> {
    match map.get(key) {
        Some(JsonValue::Bool(b)) => Ok(*b),
        _ => Err(MeetingError::CorruptData),
    }
}

fn deserialize_saved_meeting(input: &str) -> Result<SavedMeeting, MeetingError> {
    let root = JsonParser::new(input).parse()?;
    let root_obj = expect_obj(&root)?;
    if expect_u64(root_obj, "schema_version")? != SCHEMA_VERSION {
        return Err(MeetingError::CorruptData);
    }

    let meta_obj = expect_obj(root_obj.get("metadata").ok_or(MeetingError::CorruptData)?)?;
    let id = MeetingId::new(expect_u64(meta_obj, "id")?).ok_or(MeetingError::CorruptData)?;
    let title = expect_str(meta_obj, "title")?.to_owned();
    let created_at_unix_ms = expect_u64(meta_obj, "created_at_unix_ms")?;
    let updated_at_unix_ms = expect_u64(meta_obj, "updated_at_unix_ms")?;
    let duration = Duration::from_millis(expect_u64(meta_obj, "duration_ms")?);
    let requested_source = MeetingSource::parse(expect_str(meta_obj, "requested_source")?)
        .ok_or(MeetingError::CorruptData)?;
    let effective_source = MeetingSource::parse(expect_str(meta_obj, "effective_source")?)
        .ok_or(MeetingError::CorruptData)?;
    let status =
        MeetingStatus::parse(expect_str(meta_obj, "status")?).ok_or(MeetingError::CorruptData)?;
    let model = model_from_str(expect_str(meta_obj, "model")?).ok_or(MeetingError::CorruptData)?;
    let language = expect_opt_str(meta_obj, "language")?.map(str::to_owned);
    let retention_policy = match expect_str(meta_obj, "retention_kind")? {
        "discard" => MeetingRetentionPolicy::DiscardAfterTranscription,
        "retain" => MeetingRetentionPolicy::RetainAudio {
            max_bytes: expect_u64(meta_obj, "retention_max_bytes")?,
        },
        _ => return Err(MeetingError::CorruptData),
    };
    let retained_audio_bytes = expect_u64(meta_obj, "retained_audio_bytes")?;
    let retained_audio_available = expect_bool(meta_obj, "retained_audio_available")?;
    let audio_samples = expect_u64(meta_obj, "audio_samples")?;
    let chunks_processed = expect_u64(meta_obj, "chunks_processed")?;
    let dropped_frames = expect_u64(meta_obj, "dropped_frames")?;
    let peak_buffer_samples = expect_u64(meta_obj, "peak_buffer_samples")? as usize;
    let interruption = match expect_opt_str(meta_obj, "interruption")? {
        Some(raw) => Some(InterruptionReason::parse(raw).ok_or(MeetingError::CorruptData)?),
        None => None,
    };
    let degraded_system_audio = match expect_opt_str(meta_obj, "degraded_system_audio")? {
        Some(raw) => {
            Some(SystemAudioUnavailableReason::parse(raw).ok_or(MeetingError::CorruptData)?)
        }
        None => None,
    };

    let turns_arr = match root_obj.get("turns") {
        Some(JsonValue::Array(arr)) => arr,
        _ => return Err(MeetingError::CorruptData),
    };
    let mut turns = Vec::with_capacity(turns_arr.len());
    for item in turns_arr {
        let turn_obj = expect_obj(item)?;
        let start_ms = expect_u64(turn_obj, "start_ms")?;
        let end_ms = expect_opt_u64(turn_obj, "end_ms")?;
        let speaker = expect_opt_u64(turn_obj, "speaker")?.map(|s| s as usize);
        let text = expect_str(turn_obj, "text")?.to_owned();
        turns.push(MeetingTurn {
            start_ms,
            end_ms,
            speaker,
            text,
        });
    }

    let summary = expect_str(root_obj, "summary")?.to_owned();

    Ok(SavedMeeting {
        metadata: MeetingMetadata {
            id,
            title,
            created_at_unix_ms,
            updated_at_unix_ms,
            duration,
            requested_source,
            effective_source,
            status,
            model,
            language,
            retention_policy,
            retained_audio_bytes,
            retained_audio_available,
            audio_samples,
            chunks_processed,
            dropped_frames,
            peak_buffer_samples,
            interruption,
            degraded_system_audio,
        },
        turns,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_preserves_decimals_and_classifies_decisions_and_follow_ups() {
        let summary = summarize("Planning. Planning. We decided to wait. I'll call tomorrow.");
        assert_eq!(summary.matches("Planning").count(), 1);
        assert!(summary.contains("Decisions") && summary.contains("Follow-ups"));
        assert_eq!(
            summarize("We approved $2.50. I will pay €12.75"),
            "Decisions\n• We approved $2.50.\nFollow-ups\n• I will pay €12.75"
        );
    }

    #[test]
    fn mixer_bounds_remote_ring_and_clamps_mixed_samples() {
        let mut mixer = MeetingAudioMixer::new(4);
        mixer.push_remote_i16(&[10, 20, 30, 40, 50, 60]);
        assert_eq!(mixer.remote_buffered(), 4);
        let mut out = Vec::new();
        mixer.mix_into(&[i16::MAX, -10, 0, 100, 5], &mut out);
        assert_eq!(out, vec![i16::MAX, 30, 50, 160, 5]);
        assert_eq!(mixer.remote_buffered(), 0);
    }

    #[test]
    fn turn_cut_splits_on_speaker_change_and_quiet_point() {
        let pcm = vec![1i16; 80_000];
        let a = SpeakerSpan {
            speaker_id: 0,
            start_ms: 0,
            end_ms: Some(2_000),
        };
        let b = SpeakerSpan {
            speaker_id: 1,
            start_ms: 2_200,
            end_ms: Some(4_700),
        };
        let config = MeetingChunkConfig::default();
        let first = find_turn_cut(&pcm, 0, 80_000, &[b, a], true, &config).unwrap();
        assert_eq!(
            (first.len, first.speaker, first.onset),
            (33_600, Some(1), Some(0))
        );
        let next =
            find_turn_cut(&pcm[first.len..], first.len, 80_000, &[b, a], true, &config).unwrap();
        assert_eq!((next.speaker, next.onset), (Some(2), Some(1_600)));
    }
}
