//! Portable recovery workflow for failed dictation attempts.
//!
//! [`RecoveryWorkflow`] owns per-session retry state, a bounded retry policy
//! and fresh monotonic attempt IDs, and routes the one accepted final transcript
//! through [`TranscriptWorkflow`] and its delivery gate. Retained PCM lives
//! behind the small [`RetainedAudio`] interface so the concrete private
//! temporary-file store can be adapted without duplicating storage code here.
//!
//! The workflow never retains transcript text or audio in status or diagnostic
//! values. `Debug` output redacts transcript text.

use crate::{
    AppCommand, AppError, AppEvent, AppState, CommandError, CommandOutcome, ModelSelection,
    SessionId, TranscriptOutcome, TranscriptWorkflow,
    delivery::PendingDelivery,
    preview::{Preview, PreviewSource, PreviewSubscription},
    protection::{BlockedDelivery, DestinationState},
};
use std::fmt;

/// Default number of retries allowed after the initial transcription attempt.
pub const DEFAULT_MAX_RETRIES: u32 = 2;

/// Bounded retry policy for one dictation session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    max_retries: u32,
}

impl RetryPolicy {
    pub const fn new(max_retries: u32) -> Self {
        Self { max_retries }
    }

    pub const fn max_retries(self) -> u32 {
        self.max_retries
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
        }
    }
}

/// Failure to retain or replay PCM through [`RetainedAudio`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainError {
    /// Retained audio storage is not available for this session.
    Unavailable,
    /// The bounded retention capacity was exceeded.
    Full,
    /// No retained recording exists for the session.
    Missing,
    /// The underlying store failed without exposing paths or audio.
    Io,
}

/// Monotonic identifier for one worker transcription attempt.
///
/// Attempt IDs are allocated only by [`RecoveryWorkflow`], are never reused
/// across retries or sessions and are invalidated on cancellation, failure,
/// completion or expiry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AttemptId(u64);

impl AttemptId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Description of one transcription attempt passed to a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptRequest {
    pub attempt: AttemptId,
    pub session: SessionId,
    pub model: ModelSelection,
    pub live_preview: bool,
}

/// Typed backend failure with no audio, transcript or free-form text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendError {
    /// The worker is not ready to accept a new attempt.
    Unavailable,
    /// The worker connection was lost or the attempt was aborted.
    Disconnected,
    /// The attempt or a step exceeded its deadline.
    Timeout,
    /// The backend rejected or failed the attempt.
    Rejected,
}

/// Typed reason an active transcription attempt could not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptFailure {
    Unavailable,
    Disconnected,
    Timeout,
    WorkerError,
}

impl AttemptFailure {
    pub const fn app_error(self) -> AppError {
        match self {
            Self::Unavailable | Self::Disconnected => AppError::WorkerUnavailable,
            Self::Timeout | Self::WorkerError => AppError::TranscriptionFailed,
        }
    }
}

impl From<BackendError> for AttemptFailure {
    fn from(error: BackendError) -> Self {
        match error {
            BackendError::Unavailable => Self::Unavailable,
            BackendError::Disconnected => Self::Disconnected,
            BackendError::Timeout => Self::Timeout,
            BackendError::Rejected => Self::WorkerError,
        }
    }
}

/// Small injected boundary for bounded retained PCM.
///
/// The main process appends canonical PCM while a session records, replays it
/// into a fresh attempt after a worker failure and clears it when the session
/// succeeds, fails, is cancelled or expires. The concrete private temporary
/// store owns storage, capacity and filesystem cleanup.
pub trait RetainedAudio {
    /// Append canonical PCM for `session`.
    fn append(&mut self, session: SessionId, samples: &[i16]) -> Result<(), RetainError>;

    /// Replay retained PCM for `session` in bounded chunks, in order.
    fn replay(
        &mut self,
        session: SessionId,
        consumer: &mut dyn FnMut(&[i16]),
    ) -> Result<(), RetainError>;

    /// Remove and forget all retained PCM for `session`.
    fn clear(&mut self, session: SessionId);
}

/// Host boundary for starting, feeding and cancelling worker attempts.
///
/// The speech client and supervisor adapt to this interface without adding a
/// dependency from `voxa-core` to the worker crates.
pub trait TranscriptionBackend {
    fn begin_attempt(&mut self, request: AttemptRequest) -> Result<(), BackendError>;
    fn send_audio(&mut self, attempt: AttemptId, samples: &[i16]) -> Result<(), BackendError>;
    fn end_audio(&mut self, attempt: AttemptId) -> Result<(), BackendError>;
    fn cancel_session(&mut self, session: SessionId);
}

/// Late, current or duplicate result reported for a transcription attempt.
///
/// `Debug` output redacts preview and final transcript text.
pub enum AttemptEvent {
    Partial {
        attempt: AttemptId,
        session: SessionId,
        sequence: u64,
        text: String,
    },
    Final {
        attempt: AttemptId,
        session: SessionId,
        text: String,
    },
    Failed {
        attempt: AttemptId,
        session: SessionId,
        failure: AttemptFailure,
    },
}

impl fmt::Debug for AttemptEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Partial {
                attempt,
                session,
                sequence,
                ..
            } => formatter
                .debug_struct("Partial")
                .field("attempt", attempt)
                .field("session", session)
                .field("sequence", sequence)
                .field("text", &"<redacted>")
                .finish(),
            Self::Final {
                attempt, session, ..
            } => formatter
                .debug_struct("Final")
                .field("attempt", attempt)
                .field("session", session)
                .field("text", &"<redacted>")
                .finish(),
            Self::Failed {
                attempt,
                session,
                failure,
            } => formatter
                .debug_struct("Failed")
                .field("attempt", attempt)
                .field("session", session)
                .field("failure", failure)
                .finish(),
        }
    }
}

/// Safe snapshot of the recovery workflow for diagnostics and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryStatus {
    pub active_session: Option<SessionId>,
    pub current_attempt: Option<AttemptId>,
    pub retries_used: u32,
    pub retry_limit: u32,
    pub awaiting_retry: bool,
    pub retained_audio_available: bool,
    pub final_accepted: bool,
    pub last_failure: Option<AttemptFailure>,
}

/// Text-free counters describing recovery and cleanup behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryDiagnostics {
    pub retries_started: u32,
    pub stale_attempt_events: u64,
    pub duplicate_finals: u64,
    pub cancellations_cleaned: u64,
    pub failures_cleaned: u64,
    pub deliveries_confirmed: u64,
    pub retention_failures: u64,
}

/// Result of applying one command, service event or attempt event.
///
/// `Debug` output redacts pending transcript text through [`PendingDelivery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// Nothing was pending for this operation.
    Idle,
    /// The event was rejected or stale and changed no state.
    Rejected,
    /// The event was accepted without a delivery or attempt action.
    Accepted,
    /// Provisional preview text changed for display.
    Preview,
    /// A final transcript is ready for one host delivery attempt.
    Deliver(PendingDelivery),
    /// A final transcript was accepted but destination protection blocked
    /// automatic delivery. The host may offer an explicit manual fallback.
    Blocked(BlockedDelivery),
    /// Host-confirmed delivery completed the session.
    Delivered(SessionId),
    /// A fresh attempt was started for the active session.
    AttemptStarted {
        session: SessionId,
        attempt: AttemptId,
        retry: bool,
        retries_used: u32,
        retries_remaining: u32,
    },
    /// The active session failed and awaits worker readiness for one retry.
    RetryPending {
        session: SessionId,
        failure: AttemptFailure,
        retries_remaining: u32,
    },
    /// The session failed safely and will not retry.
    Failed { session: SessionId, error: AppError },
}

#[derive(Debug, Clone, Copy)]
struct LiveAttempt {
    id: AttemptId,
    last_preview: u64,
    ended: bool,
}

struct ActiveSession {
    session: SessionId,
    capture_finalized: bool,
    final_accepted: bool,
    retention_available: bool,
    has_audio: bool,
    retries_used: u32,
    preview_sequence: u64,
    live: Option<LiveAttempt>,
    pending_failure: Option<AttemptFailure>,
}

impl ActiveSession {
    fn new(session: SessionId) -> Self {
        Self {
            session,
            capture_finalized: false,
            final_accepted: false,
            retention_available: true,
            has_audio: false,
            retries_used: 0,
            preview_sequence: 0,
            live: None,
            pending_failure: None,
        }
    }
}

/// Per-session retry coordinator wired to retained audio and a transcription
/// backend.
pub struct RecoveryWorkflow<A: RetainedAudio> {
    audio: A,
    transcript: TranscriptWorkflow,
    policy: RetryPolicy,
    next_attempt: u64,
    active: Option<ActiveSession>,
    last_failure: Option<AttemptFailure>,
    diagnostics: RecoveryDiagnostics,
}

impl<A: RetainedAudio> RecoveryWorkflow<A> {
    pub fn new(audio: A, policy: RetryPolicy) -> Self {
        Self {
            audio,
            transcript: TranscriptWorkflow::new(),
            policy,
            next_attempt: 0,
            active: None,
            last_failure: None,
            diagnostics: RecoveryDiagnostics::default(),
        }
    }

    /// Latest provisional preview state.
    pub fn preview(&self) -> Preview {
        self.transcript.preview()
    }

    /// Subscribe a view to provisional preview changes without polling.
    pub fn subscribe_preview(&self) -> PreviewSubscription {
        self.transcript.subscribe_preview()
    }

    /// Cloneable non-owning handle for subscribing to preview changes.
    pub fn preview_source(&self) -> PreviewSource {
        self.transcript.preview_source()
    }

    /// Final transcript waiting for host confirmation, if any.
    pub fn pending_delivery(&self) -> Option<&PendingDelivery> {
        self.transcript.pending_delivery()
    }

    /// Read-only access to the wrapped transcript workflow.
    pub fn transcript(&self) -> &TranscriptWorkflow {
        &self.transcript
    }

    /// Report the destination state captured at recording start or rechecked
    /// before previews/final delivery. Protection applies to recovery retries
    /// and the single final delivery.
    pub fn observe_destination(
        &mut self,
        session: SessionId,
        destination: DestinationState,
    ) -> bool {
        self.transcript.observe_destination(session, destination)
    }

    /// Safe status snapshot with no audio or transcript contents.
    pub fn status(&self) -> RecoveryStatus {
        let (
            active_session,
            current_attempt,
            retries_used,
            awaiting_retry,
            retained_audio_available,
            final_accepted,
        ) = match &self.active {
            Some(active) => (
                Some(active.session),
                active.live.as_ref().map(|live| live.id),
                active.retries_used,
                active.pending_failure.is_some(),
                active.retention_available,
                active.final_accepted,
            ),
            None => (None, None, 0, false, false, false),
        };
        RecoveryStatus {
            active_session,
            current_attempt,
            retries_used,
            retry_limit: self.policy.max_retries,
            awaiting_retry,
            retained_audio_available,
            final_accepted,
            last_failure: self.last_failure,
        }
    }

    /// Text-free recovery counters.
    pub fn diagnostics(&self) -> RecoveryDiagnostics {
        self.diagnostics
    }

    /// Apply a command through [`TranscriptWorkflow`] and update recovery or
    /// retained-audio state. Cancellation clears retry audio immediately and
    /// cancels every backend attempt for that session.
    pub fn apply_command(
        &mut self,
        state: &mut AppState,
        command: AppCommand,
        backend: &mut dyn TranscriptionBackend,
    ) -> Result<CommandOutcome, CommandError> {
        let outcome = self.transcript.apply_command(state, command)?;
        match outcome {
            CommandOutcome::RecordingStarted(session) => {
                self.audio.clear(session);
                self.active = Some(ActiveSession::new(session));
                self.last_failure = None;
            }
            CommandOutcome::Cancelled(session) => {
                self.audio.clear(session);
                backend.cancel_session(session);
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.session == session)
                {
                    self.active = None;
                }
                self.diagnostics.cancellations_cleaned =
                    self.diagnostics.cancellations_cleaned.saturating_add(1);
            }
            CommandOutcome::Finalizing(_)
            | CommandOutcome::SettingsUpdated
            | CommandOutcome::ModelSelected(_)
            | CommandOutcome::LoadRequested(_) => {}
        }
        Ok(outcome)
    }

    /// Route a non-transcription service event through the workflow.
    ///
    /// Partial previews, finals and attempt failures must use
    /// [`Self::accept_attempt_event`] so stale attempts can be rejected by ID.
    pub fn accept_event(
        &mut self,
        state: &mut AppState,
        event: AppEvent,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        match event {
            AppEvent::RecordingStarted(_) | AppEvent::InputChanged(_) => {
                let outcome = self.transcript.accept_event(state, event);
                Self::map_transcript(outcome)
            }
            AppEvent::CaptureFinalized(session) => {
                let outcome = self.transcript.accept_event(state, event);
                if !matches!(outcome, TranscriptOutcome::Accepted) {
                    return RecoveryOutcome::Rejected;
                }
                let live = match self.active.as_mut() {
                    Some(active) if active.session == session => {
                        active.capture_finalized = true;
                        active
                            .live
                            .as_ref()
                            .filter(|live| !live.ended)
                            .map(|live| live.id)
                    }
                    _ => None,
                };
                if let Some(attempt) = live {
                    match backend.end_audio(attempt) {
                        Ok(()) => {
                            if let Some(active) = self.active.as_mut()
                                && let Some(live) = active.live.as_mut()
                            {
                                live.ended = true;
                            }
                        }
                        Err(error) => {
                            let failure = AttemptFailure::from(error);
                            return self
                                .on_attempt_failure(state, session, attempt, failure, backend);
                        }
                    }
                }
                RecoveryOutcome::Accepted
            }
            AppEvent::Failed { session, error } => {
                let outcome = self
                    .transcript
                    .accept_event(state, AppEvent::Failed { session, error });
                if matches!(outcome, TranscriptOutcome::Accepted) {
                    self.audio.clear(session);
                    backend.cancel_session(session);
                    if self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.session == session)
                    {
                        self.active = None;
                    }
                    self.diagnostics.failures_cleaned =
                        self.diagnostics.failures_cleaned.saturating_add(1);
                    RecoveryOutcome::Accepted
                } else {
                    RecoveryOutcome::Rejected
                }
            }
            AppEvent::Delivered(session) => {
                let outcome = self
                    .transcript
                    .accept_event(state, AppEvent::Delivered(session));
                match outcome {
                    TranscriptOutcome::Delivered(id) => {
                        self.finish_delivered(id);
                        RecoveryOutcome::Delivered(id)
                    }
                    _ => RecoveryOutcome::Rejected,
                }
            }
            AppEvent::Partial { .. } | AppEvent::Completed { .. } => {
                self.diagnostics.stale_attempt_events =
                    self.diagnostics.stale_attempt_events.saturating_add(1);
                RecoveryOutcome::Rejected
            }
        }
    }

    /// Keep canonical PCM in retained storage and forward it to the live
    /// attempt while recording. The same retained PCM is replayed after a
    /// retry so no audio is lost or truncated when a worker dies.
    pub fn append_audio(
        &mut self,
        state: &mut AppState,
        session: SessionId,
        samples: &[i16],
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        let valid = match self.active.as_ref() {
            Some(active) => {
                active.session == session
                    && !active.final_accepted
                    && !active.capture_finalized
                    && state.active_session() == Some(session)
            }
            None => false,
        };
        if !valid {
            return RecoveryOutcome::Rejected;
        }
        if samples.is_empty() {
            return RecoveryOutcome::Accepted;
        }

        if self.audio.append(session, samples).is_err() {
            if let Some(active) = self.active.as_mut() {
                active.retention_available = false;
            }
            self.audio.clear(session);
            self.diagnostics.retention_failures =
                self.diagnostics.retention_failures.saturating_add(1);
        } else if let Some(active) = self.active.as_mut() {
            active.has_audio = true;
        }

        let live = self
            .active
            .as_ref()
            .and_then(|active| active.live.as_ref())
            .filter(|live| !live.ended)
            .map(|live| live.id);
        if let Some(attempt) = live
            && let Err(error) = backend.send_audio(attempt, samples)
        {
            let failure = AttemptFailure::from(error);
            return self.on_attempt_failure(state, session, attempt, failure, backend);
        }
        RecoveryOutcome::Accepted
    }

    /// Start the initial transcription attempt for the active session,
    /// replaying any retained PCM recorded before the attempt began.
    pub fn start_attempt(
        &mut self,
        state: &mut AppState,
        session: SessionId,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        let Some(active) = self.active.as_ref() else {
            return RecoveryOutcome::Idle;
        };
        if active.session != session
            || active.final_accepted
            || active.live.is_some()
            || active.pending_failure.is_some()
            || state.active_session() != Some(session)
        {
            return RecoveryOutcome::Rejected;
        }
        let Some(attempt) = self.allocate_attempt() else {
            return self.fail_active(state, session, AppError::TranscriptionFailed, backend);
        };
        if let Some(active) = self.active.as_mut() {
            active.live = Some(LiveAttempt {
                id: attempt,
                last_preview: 0,
                ended: false,
            });
        }
        match self.begin_backend_attempt(state, attempt, session, backend) {
            Ok(()) => {
                let active = self
                    .active
                    .as_ref()
                    .expect("attempt belongs to active session");
                RecoveryOutcome::AttemptStarted {
                    session,
                    attempt,
                    retry: false,
                    retries_used: active.retries_used,
                    retries_remaining: self.policy.max_retries.saturating_sub(active.retries_used),
                }
            }
            Err(failure) => self.on_attempt_failure(state, session, attempt, failure, backend),
        }
    }

    /// Retry the active session after the supervisor reports a ready worker.
    ///
    /// A fresh attempt ID is allocated and the retained recording is replayed
    /// into it. Cancelled, delivered or already-finalized sessions are never
    /// revived.
    pub fn worker_ready(
        &mut self,
        state: &mut AppState,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        let Some(active) = self.active.as_ref() else {
            return RecoveryOutcome::Idle;
        };
        if active.final_accepted {
            return RecoveryOutcome::Idle;
        }
        let Some(failure) = active.pending_failure else {
            return RecoveryOutcome::Idle;
        };
        let session = active.session;
        if state.active_session() != Some(session) {
            self.audio.clear(session);
            self.active = None;
            return RecoveryOutcome::Idle;
        }
        let retries_used = active.retries_used;
        if retries_used >= self.policy.max_retries || !active.retention_available {
            return self.fail_active(state, session, failure.app_error(), backend);
        }
        let Some(attempt) = self.allocate_attempt() else {
            return self.fail_active(state, session, AppError::TranscriptionFailed, backend);
        };
        if let Some(active) = self.active.as_mut() {
            active.retries_used = active.retries_used.saturating_add(1);
            active.pending_failure = None;
            active.live = Some(LiveAttempt {
                id: attempt,
                last_preview: 0,
                ended: false,
            });
        }
        self.diagnostics.retries_started = self.diagnostics.retries_started.saturating_add(1);
        match self.begin_backend_attempt(state, attempt, session, backend) {
            Ok(()) => {
                let active = self
                    .active
                    .as_ref()
                    .expect("retry belongs to active session");
                RecoveryOutcome::AttemptStarted {
                    session,
                    attempt,
                    retry: true,
                    retries_used: active.retries_used,
                    retries_remaining: self.policy.max_retries.saturating_sub(active.retries_used),
                }
            }
            Err(failure) => self.on_attempt_failure(state, session, attempt, failure, backend),
        }
    }

    /// Route a late, current or duplicate attempt result. Only the active
    /// attempt for the active, non-cancelled session can update previews,
    /// request delivery or schedule a retry.
    pub fn accept_attempt_event(
        &mut self,
        state: &mut AppState,
        event: AttemptEvent,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        match event {
            AttemptEvent::Partial {
                attempt,
                session,
                sequence,
                text,
            } => {
                let next_sequence = match self.active.as_mut() {
                    Some(active) if active.session == session && !active.final_accepted => {
                        match active.live.as_mut() {
                            Some(live)
                                if live.id == attempt
                                    && sequence > 0
                                    && sequence > live.last_preview =>
                            {
                                live.last_preview = sequence;
                                match active.preview_sequence.checked_add(1) {
                                    Some(next) => {
                                        active.preview_sequence = next;
                                        Some(next)
                                    }
                                    None => None,
                                }
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let Some(next_sequence) = next_sequence else {
                    self.diagnostics.stale_attempt_events =
                        self.diagnostics.stale_attempt_events.saturating_add(1);
                    return RecoveryOutcome::Rejected;
                };
                let outcome = self.transcript.accept_event(
                    state,
                    AppEvent::Partial {
                        session,
                        sequence: next_sequence,
                        text,
                    },
                );
                match outcome {
                    TranscriptOutcome::Preview => RecoveryOutcome::Preview,
                    TranscriptOutcome::Accepted => RecoveryOutcome::Accepted,
                    TranscriptOutcome::Rejected => RecoveryOutcome::Rejected,
                    _ => RecoveryOutcome::Rejected,
                }
            }
            AttemptEvent::Final {
                attempt,
                session,
                text,
            } => {
                let accepted_attempt = match self.active.as_ref() {
                    Some(active) if active.session == session => {
                        if active.final_accepted {
                            self.diagnostics.duplicate_finals =
                                self.diagnostics.duplicate_finals.saturating_add(1);
                            false
                        } else {
                            active.capture_finalized
                                && active.live.as_ref().is_some_and(|live| live.id == attempt)
                        }
                    }
                    _ => false,
                };
                if !accepted_attempt {
                    let duplicate = self
                        .active
                        .as_ref()
                        .is_some_and(|active| active.final_accepted);
                    if !duplicate {
                        self.diagnostics.stale_attempt_events =
                            self.diagnostics.stale_attempt_events.saturating_add(1);
                    }
                    return RecoveryOutcome::Rejected;
                }
                if let Some(active) = self.active.as_mut() {
                    active.live = None;
                    active.final_accepted = true;
                    active.pending_failure = None;
                }
                self.audio.clear(session);
                let outcome = self
                    .transcript
                    .accept_event(state, AppEvent::Completed { session, text });
                match outcome {
                    TranscriptOutcome::Deliver(pending) => RecoveryOutcome::Deliver(pending),
                    TranscriptOutcome::Blocked(blocked) => {
                        if self
                            .active
                            .as_ref()
                            .is_some_and(|active| active.session == session)
                        {
                            self.active = None;
                        }
                        RecoveryOutcome::Blocked(blocked)
                    }
                    _ => RecoveryOutcome::Rejected,
                }
            }
            AttemptEvent::Failed {
                attempt,
                session,
                failure,
            } => {
                let matches = self.active.as_ref().is_some_and(|active| {
                    active.session == session
                        && !active.final_accepted
                        && active.live.as_ref().is_some_and(|live| live.id == attempt)
                });
                if !matches {
                    self.diagnostics.stale_attempt_events =
                        self.diagnostics.stale_attempt_events.saturating_add(1);
                    return RecoveryOutcome::Rejected;
                }
                self.on_attempt_failure(state, session, attempt, failure, backend)
            }
        }
    }

    /// Expire retained audio for `session`. An active session can finish its
    /// current attempt but cannot retry; a pending retry fails safely.
    pub fn expire_retained(
        &mut self,
        state: &mut AppState,
        session: SessionId,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        self.audio.clear(session);
        let Some(active) = self.active.as_ref() else {
            return RecoveryOutcome::Idle;
        };
        if active.session != session || active.final_accepted {
            return RecoveryOutcome::Idle;
        }
        let pending = active.pending_failure;
        if let Some(active) = self.active.as_mut() {
            active.retention_available = false;
        }
        if let Some(failure) = pending {
            return self.fail_active(state, session, failure.app_error(), backend);
        }
        RecoveryOutcome::Accepted
    }

    /// Confirm that the host delivered the final transcript for `session`.
    /// Completes the session at most once and clears retained recovery data.
    pub fn confirm_delivery(&mut self, state: &mut AppState, session: SessionId) -> bool {
        let confirmed = self.transcript.confirm_delivery(state, session);
        if confirmed {
            self.finish_delivered(session);
            self.diagnostics.deliveries_confirmed =
                self.diagnostics.deliveries_confirmed.saturating_add(1);
        }
        confirmed
    }

    /// Mark delivery as blocked for `session`, discarding pending text and
    /// retaining no audio. Later confirmations or duplicates cannot retry.
    pub fn block_delivery(&mut self, state: &mut AppState, session: SessionId) -> bool {
        let blocked = self.transcript.block_delivery(state, session);
        if blocked {
            self.audio.clear(session);
            if self
                .active
                .as_ref()
                .is_some_and(|active| active.session == session)
            {
                self.active = None;
            }
        }
        blocked
    }

    /// Stop preview subscriptions, clear retained audio and cancel the active
    /// attempt on shutdown.
    pub fn shutdown(&mut self, backend: &mut dyn TranscriptionBackend) {
        if let Some(active) = self.active.take() {
            self.audio.clear(active.session);
            backend.cancel_session(active.session);
        }
        self.transcript.shutdown();
    }

    fn allocate_attempt(&mut self) -> Option<AttemptId> {
        let next = self.next_attempt.checked_add(1)?;
        self.next_attempt = next;
        Some(AttemptId(next))
    }

    fn begin_backend_attempt(
        &mut self,
        state: &AppState,
        attempt: AttemptId,
        session: SessionId,
        backend: &mut dyn TranscriptionBackend,
    ) -> Result<(), AttemptFailure> {
        let request = AttemptRequest {
            attempt,
            session,
            model: state.selected_model(),
            live_preview: state.live_transcription(),
        };
        backend
            .begin_attempt(request)
            .map_err(AttemptFailure::from)?;
        let has_audio = self
            .active
            .as_ref()
            .is_some_and(|active| active.session == session && active.has_audio);
        if has_audio {
            let mut send_failure = None;
            let replay_result = self.audio.replay(session, &mut |chunk| {
                if send_failure.is_none()
                    && let Err(error) = backend.send_audio(attempt, chunk)
                {
                    send_failure = Some(AttemptFailure::from(error));
                }
            });
            if let Some(failure) = send_failure {
                return Err(failure);
            }
            replay_result.map_err(|_| AttemptFailure::Unavailable)?;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.session == session && active.capture_finalized)
        {
            backend.end_audio(attempt).map_err(AttemptFailure::from)?;
            if let Some(active) = self.active.as_mut()
                && let Some(live) = active.live.as_mut().filter(|live| live.id == attempt)
            {
                live.ended = true;
            }
        }
        Ok(())
    }

    fn on_attempt_failure(
        &mut self,
        state: &mut AppState,
        session: SessionId,
        attempt: AttemptId,
        failure: AttemptFailure,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        let Some(active) = self.active.as_mut() else {
            return RecoveryOutcome::Rejected;
        };
        if active.session != session || active.final_accepted {
            return RecoveryOutcome::Rejected;
        }
        if !active.live.as_ref().is_some_and(|live| live.id == attempt) {
            self.diagnostics.stale_attempt_events =
                self.diagnostics.stale_attempt_events.saturating_add(1);
            return RecoveryOutcome::Rejected;
        }
        active.live = None;
        self.last_failure = Some(failure);
        let retries_remaining = self.policy.max_retries.saturating_sub(active.retries_used);
        if active.retention_available && retries_remaining > 0 {
            active.pending_failure = Some(failure);
            return RecoveryOutcome::RetryPending {
                session,
                failure,
                retries_remaining,
            };
        }
        self.fail_active(state, session, failure.app_error(), backend)
    }

    fn fail_active(
        &mut self,
        state: &mut AppState,
        session: SessionId,
        error: AppError,
        backend: &mut dyn TranscriptionBackend,
    ) -> RecoveryOutcome {
        self.audio.clear(session);
        backend.cancel_session(session);
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.session == session)
        {
            self.active = None;
        }
        self.transcript
            .accept_event(state, AppEvent::Failed { session, error });
        self.diagnostics.failures_cleaned = self.diagnostics.failures_cleaned.saturating_add(1);
        RecoveryOutcome::Failed { session, error }
    }

    fn finish_delivered(&mut self, session: SessionId) {
        self.audio.clear(session);
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.session == session)
        {
            self.active = None;
        }
    }

    fn map_transcript(outcome: TranscriptOutcome) -> RecoveryOutcome {
        match outcome {
            TranscriptOutcome::Rejected => RecoveryOutcome::Rejected,
            TranscriptOutcome::Accepted => RecoveryOutcome::Accepted,
            TranscriptOutcome::Preview => RecoveryOutcome::Preview,
            TranscriptOutcome::Deliver(pending) => RecoveryOutcome::Deliver(pending),
            TranscriptOutcome::Blocked(blocked) => RecoveryOutcome::Blocked(blocked),
            TranscriptOutcome::Delivered(session) => RecoveryOutcome::Delivered(session),
        }
    }
}

impl<A: RetainedAudio> fmt::Debug for RecoveryWorkflow<A> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RecoveryWorkflow")
            .field("status", &self.status())
            .field("diagnostics", &self.diagnostics)
            .field("preview", &self.transcript.preview())
            .field("pending_delivery", &self.transcript.pending_delivery())
            .finish()
    }
}
