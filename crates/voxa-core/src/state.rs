//! Platform-independent application state.
//!
//! [`AppState`] owns the session lifecycle, worker readiness, model selection
//! and the most recent typed error. It has no window-system or OS dependencies
//! and every transition is deterministic so it can be tested without a window.

/// A unique identifier for one recording session.
///
/// IDs are allocated only by [`AppState::begin_recording`] and are never
/// reused within one [`AppState`] owner, even after a session completes, fails
/// or is cancelled. Separate `AppState` instances allocate independent IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    /// Returns the monotonically increasing numeric value of this ID.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The dictation lifecycle for one recording session.
///
/// A session advances through [`RecordingState::Recording`],
/// [`RecordingState::Finalizing`], [`RecordingState::Inferring`] and
/// [`RecordingState::Delivering`] before returning to [`RecordingState::Idle`].
/// Failure or cancellation from any active phase is terminal for that session:
/// it returns to idle and, for a failure, retains the typed error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordingState {
    /// No recording or pending result is active.
    #[default]
    Idle,
    /// Audio capture is active for the given session.
    Recording { session: SessionId },
    /// Capture stopped and audio finalization or handoff is pending.
    Finalizing { session: SessionId },
    /// Audio was finalized and the final transcription result is pending.
    Inferring { session: SessionId },
    /// A final transcript was accepted and delivery is pending.
    Delivering { session: SessionId },
}

impl RecordingState {
    /// Returns the session associated with this state, if any.
    pub const fn session(self) -> Option<SessionId> {
        match self {
            Self::Idle => None,
            Self::Recording { session }
            | Self::Finalizing { session }
            | Self::Inferring { session }
            | Self::Delivering { session } => Some(session),
        }
    }
}

/// Readiness of the speech worker independent of the UI.
///
/// Readiness transitions carry no request or attempt token. A speech
/// supervisor must correlate callbacks with the current worker start and model
/// selection before applying them to [`AppState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkerReadiness {
    /// The worker has not been started yet.
    #[default]
    NotStarted,
    /// The worker is starting or loading the selected model.
    Starting,
    /// The worker is ready to accept requests.
    Ready,
    /// The worker failed or stopped and must be started again.
    Unavailable,
}

/// The speech model selected for the next session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModelSelection {
    /// Default English streaming model.
    #[default]
    ParakeetUnifiedEnglish,
    /// Multilingual batch model.
    WhisperBase,
    /// Larger multilingual batch model.
    WhisperSmall,
    /// User-provided external model.
    Custom,
}

/// Typed errors published in application state.
///
/// Variants intentionally carry no free-form text, audio, transcript or user
/// content so state snapshots remain safe to log or display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppError {
    WorkerUnavailable,
    ModelUnavailable,
    CaptureFailed,
    TranscriptionFailed,
    DeliveryBlocked,
}

/// A rejected state transition. Rejections never mutate [`AppState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateError {
    /// A session-scoped change referenced a different or already finished session.
    StaleSession {
        active: Option<SessionId>,
        received: SessionId,
    },
    /// The referenced session was active but in the wrong phase for this change.
    InvalidTransition {
        session: SessionId,
        state: RecordingState,
    },
    /// A new session or model change was requested while a session was active.
    SessionActive { active: SessionId },
    /// The worker readiness change is not allowed from its current state.
    InvalidWorkerTransition {
        from: WorkerReadiness,
        to: WorkerReadiness,
    },
    /// The monotonic session counter cannot allocate another ID.
    SessionIdsExhausted,
}

/// Centralized application state without any GPUI or platform dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppState {
    last_session_id: u64,
    // None until capture starts, then zero until the first preview.
    pub(crate) last_preview: Option<u64>,
    pub(crate) live_transcription: bool,
    pub(crate) idle_unload_minutes: Option<u16>,
    recording: RecordingState,
    worker: WorkerReadiness,
    model: ModelSelection,
    error: Option<AppError>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            last_session_id: 0,
            last_preview: None,
            live_transcription: false,
            idle_unload_minutes: None,
            recording: RecordingState::Idle,
            worker: WorkerReadiness::NotStarted,
            model: ModelSelection::default(),
            error: None,
        }
    }
}

impl AppState {
    /// Returns the current recording lifecycle state.
    pub const fn recording(&self) -> RecordingState {
        self.recording
    }

    /// Returns the active session ID, if any.
    pub const fn active_session(&self) -> Option<SessionId> {
        self.recording.session()
    }

    /// Returns the current worker readiness.
    pub const fn worker_readiness(&self) -> WorkerReadiness {
        self.worker
    }

    /// Returns the selected speech model.
    pub const fn selected_model(&self) -> ModelSelection {
        self.model
    }

    /// Returns the most recently reported error, if any.
    pub const fn error(&self) -> Option<AppError> {
        self.error
    }

    /// Starts a new recording session and returns its never-before-used ID.
    pub fn begin_recording(&mut self) -> Result<SessionId, StateError> {
        if let Some(active) = self.active_session() {
            return Err(StateError::SessionActive { active });
        }
        let next = self
            .last_session_id
            .checked_add(1)
            .ok_or(StateError::SessionIdsExhausted)?;
        self.last_session_id = next;
        let session = SessionId(next);
        self.recording = RecordingState::Recording { session };
        self.last_preview = None;
        self.error = None;
        Ok(session)
    }

    /// Marks the active recording as stopped and awaiting audio finalization.
    ///
    /// Stopping is accepted exactly once while capture is active. A duplicate
    /// stop in any later phase is rejected without changing state.
    pub fn stop_recording(&mut self, session: SessionId) -> Result<(), StateError> {
        self.require_phase(session, |state| {
            matches!(state, RecordingState::Recording { .. })
        })?;
        self.recording = RecordingState::Finalizing { session };
        Ok(())
    }

    /// Marks finalized capture as handed off and awaiting inference.
    pub fn begin_inference(&mut self, session: SessionId) -> Result<(), StateError> {
        self.require_phase(session, |state| {
            matches!(state, RecordingState::Finalizing { .. })
        })?;
        self.recording = RecordingState::Inferring { session };
        Ok(())
    }

    /// Marks a final transcript as accepted and awaiting delivery.
    pub fn begin_delivery(&mut self, session: SessionId) -> Result<(), StateError> {
        self.require_phase(session, |state| {
            matches!(state, RecordingState::Inferring { .. })
        })?;
        self.recording = RecordingState::Delivering { session };
        Ok(())
    }

    /// Completes a delivery and returns the session to idle.
    pub fn complete_delivery(&mut self, session: SessionId) -> Result<(), StateError> {
        self.require_phase(session, |state| {
            matches!(state, RecordingState::Delivering { .. })
        })?;
        self.recording = RecordingState::Idle;
        self.last_preview = None;
        self.error = None;
        Ok(())
    }

    /// Completes the session after delivery. Alias for [`Self::complete_delivery`].
    pub fn complete_recording(&mut self, session: SessionId) -> Result<(), StateError> {
        self.complete_delivery(session)
    }

    /// Cancels an active recording at any phase and returns to idle.
    pub fn cancel_recording(&mut self, session: SessionId) -> Result<(), StateError> {
        self.require_active(session)?;
        self.recording = RecordingState::Idle;
        self.last_preview = None;
        self.error = None;
        Ok(())
    }

    /// Fails an active recording at any phase and records a typed error.
    pub fn fail_recording(
        &mut self,
        session: SessionId,
        error: AppError,
    ) -> Result<(), StateError> {
        self.require_active(session)?;
        self.recording = RecordingState::Idle;
        self.last_preview = None;
        self.error = Some(error);
        Ok(())
    }

    /// Selects the speech model for future sessions.
    ///
    /// Changing the model resets worker readiness because the worker must load
    /// the new model. Selecting the already selected model is idempotent.
    pub fn select_model(&mut self, model: ModelSelection) -> Result<(), StateError> {
        if let Some(active) = self.active_session() {
            return Err(StateError::SessionActive { active });
        }
        if self.model != model {
            self.model = model;
            self.worker = WorkerReadiness::NotStarted;
            self.error = None;
        }
        Ok(())
    }

    /// Transitions the worker to [`WorkerReadiness::Starting`].
    pub fn worker_starting(&mut self) -> Result<(), StateError> {
        if !matches!(
            self.worker,
            WorkerReadiness::NotStarted | WorkerReadiness::Unavailable
        ) {
            return Err(StateError::InvalidWorkerTransition {
                from: self.worker,
                to: WorkerReadiness::Starting,
            });
        }
        self.worker = WorkerReadiness::Starting;
        self.error = None;
        Ok(())
    }

    /// Transitions the worker from starting to [`WorkerReadiness::Ready`].
    pub fn worker_ready(&mut self) -> Result<(), StateError> {
        if self.worker != WorkerReadiness::Starting {
            return Err(StateError::InvalidWorkerTransition {
                from: self.worker,
                to: WorkerReadiness::Ready,
            });
        }
        self.worker = WorkerReadiness::Ready;
        self.error = None;
        Ok(())
    }

    /// Marks a starting or ready worker as unavailable and records the error.
    pub fn worker_unavailable(&mut self) -> Result<(), StateError> {
        if !matches!(
            self.worker,
            WorkerReadiness::Starting | WorkerReadiness::Ready
        ) {
            return Err(StateError::InvalidWorkerTransition {
                from: self.worker,
                to: WorkerReadiness::Unavailable,
            });
        }
        self.worker = WorkerReadiness::Unavailable;
        self.error = Some(AppError::WorkerUnavailable);
        Ok(())
    }

    /// Clears the most recent error without changing other state.
    pub fn clear_error(&mut self) {
        self.error = None;
    }

    fn require_active(&self, received: SessionId) -> Result<(), StateError> {
        match self.active_session() {
            Some(active) if active == received => Ok(()),
            active => Err(StateError::StaleSession { active, received }),
        }
    }

    fn require_phase(
        &self,
        received: SessionId,
        allowed: impl FnOnce(RecordingState) -> bool,
    ) -> Result<(), StateError> {
        self.require_active(received)?;
        if !allowed(self.recording) {
            return Err(StateError::InvalidTransition {
                session: received,
                state: self.recording,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_do_not_wrap_or_reset() {
        let mut state = AppState {
            last_session_id: u64::MAX,
            ..AppState::default()
        };
        assert_eq!(
            state.begin_recording(),
            Err(StateError::SessionIdsExhausted)
        );
        assert_eq!(state.recording(), RecordingState::Idle);
        assert_eq!(state.active_session(), None);
    }
}
