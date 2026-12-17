//! A diagnostic is an allowlisted projection of a typed failure. Format it
//! for a local log or present its user message. No logging sink is installed.

use crate::{AppError, AppEvent, CommandError, SessionId, StateError};
use std::fmt;

/// Session IDs correlate failures within one application state owner.
/// Global failures have no session. Private fields prevent callers from
/// attaching exception text, paths, PCM, transcripts or clipboard data.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Diagnostic {
    code: &'static str,
    session: Option<SessionId>,
    message: &'static str,
}

impl Diagnostic {
    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn session(&self) -> Option<SessionId> {
        self.session
    }

    pub fn user_message(&self) -> &'static str {
        self.message
    }

    pub fn failure(error: AppError, session: Option<SessionId>) -> Self {
        let (code, message) = match error {
            AppError::WorkerUnavailable => (
                "worker_unavailable",
                "The speech worker stopped. Reload the model and try again.",
            ),
            AppError::ModelUnavailable => (
                "model_unavailable",
                "The speech model is unavailable. Select an installed model in Models.",
            ),
            AppError::CaptureFailed => (
                "capture_failed",
                "Recording failed. Check microphone access and select a connected input.",
            ),
            AppError::TranscriptionFailed => (
                "transcription_failed",
                "Transcription failed. Check the selected language and record again.",
            ),
            AppError::DeliveryBlocked => (
                "delivery_blocked",
                "Text insertion was blocked. Check the destination before copying text manually.",
            ),
        };
        Self {
            code,
            session,
            message,
        }
    }
}

impl AppEvent {
    /// Call on events accepted by AppState. A failure carries the original
    /// session even after the core has cleared the active recording.
    pub fn diagnostic(&self) -> Option<Diagnostic> {
        match self {
            Self::Failed { session, error } => Some(Diagnostic::failure(*error, Some(*session))),
            _ => None,
        }
    }
}

impl From<CommandError> for Diagnostic {
    fn from(error: CommandError) -> Self {
        match error {
            CommandError::State(error) => error.into(),
            CommandError::InvalidIdleTimeout => Self {
                code: "invalid_idle_timeout",
                session: None,
                message: "Choose 1, 5 or 15 minutes, or keep the model loaded.",
            },
        }
    }
}

impl From<StateError> for Diagnostic {
    fn from(error: StateError) -> Self {
        let (code, session, message) = match error {
            StateError::StaleSession { received, .. } => (
                "stale_session",
                Some(received),
                "That recording has ended. Check the current recording before trying again.",
            ),
            StateError::InvalidTransition { session, .. } => (
                "invalid_transition",
                Some(session),
                "This action is unavailable at this stage. Check the recording status.",
            ),
            StateError::SessionActive { active } => (
                "session_active",
                Some(active),
                "Wait for the current recording to finish or cancel it first.",
            ),
            StateError::InvalidWorkerTransition { .. } => (
                "invalid_worker_transition",
                None,
                "Check the speech worker status before retrying the model action.",
            ),
            StateError::SessionIdsExhausted => (
                "session_ids_exhausted",
                None,
                "Restart Voxa to start a new recording.",
            ),
        };
        Self {
            code,
            session,
            message,
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failure code={}", self.code)?;
        if let Some(id) = self.session {
            write!(f, " session={}", id.get())?;
        }
        Ok(())
    }
}

impl fmt::Debug for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
