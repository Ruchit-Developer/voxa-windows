//! Service notifications for the serial owner of AppState. The supervisor
//! must discard responses from obsolete worker attempts within a session.
//! No event performs delivery. Only an accepted completion may enter the
//! separate cleanup and destination verification path.

use crate::{AppError, AppState, RecordingState, SessionId};

/// Invalidate the device list without exposing device names or identifiers.
/// A disconnect that stops capture must also report a session-scoped failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputChange {
    Connected,
    Disconnected,
    DefaultChanged,
}

/// Deliberately omit Debug to keep transcript contents out of diagnostics.
pub enum AppEvent {
    /// Capture acknowledged the start command for this session.
    RecordingStarted(SessionId),
    /// Display only. Sequence numbers start at one and may skip values
    /// when the producer coalesces previews.
    Partial {
        session: SessionId,
        sequence: u64,
        text: String,
    },
    Completed {
        session: SessionId,
        text: String,
    },
    Failed {
        session: SessionId,
        error: AppError,
    },
    InputChanged(InputChange),
}

impl AppState {
    /// Apply before publishing. Obsolete or out-of-order notifications are
    /// dropped without changing state. Text is never retained in snapshots.
    pub fn accept_event(&mut self, event: AppEvent) -> Option<AppEvent> {
        match &event {
            AppEvent::RecordingStarted(session) => {
                if self.recording() != (RecordingState::Recording { session: *session })
                    || self.last_preview.is_some()
                {
                    return None;
                }
                self.last_preview = Some(0);
            }
            AppEvent::Partial {
                session, sequence, ..
            } => {
                if self.recording() != (RecordingState::Recording { session: *session })
                    || !self.live_transcription()
                    || *sequence <= self.last_preview?
                {
                    return None;
                }
                self.last_preview = Some(*sequence);
            }
            AppEvent::Completed { session, .. } => self.complete_recording(*session).ok()?,
            AppEvent::Failed { session, error } => self.fail_recording(*session, *error).ok()?,
            AppEvent::InputChanged(_) => {}
        }
        Some(event)
    }
}
