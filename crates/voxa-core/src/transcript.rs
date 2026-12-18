//! Portable transcript workflow: display provisional previews and commit the
//! accepted final transcript exactly once.
//!
//! [`TranscriptWorkflow`] wraps the preview publisher and delivery gate around
//! an [`AppState`] owned by the core thread. Commands and service events pass
//! through it in the same order they are applied to `AppState`, so rejected or
//! stale events never update the preview or request delivery. Preview text is
//! always display-only; only an accepted `Completed` final can request one
//! delivery attempt.

use crate::{
    AppCommand, AppError, AppEvent, AppState, CommandError, CommandOutcome, SessionId,
    delivery::{DeliveryGate, PendingDelivery},
    preview::{Preview, PreviewPublisher, PreviewSource, PreviewSubscription},
};
use std::fmt;

/// Observable result of routing one service event through the workflow.
///
/// `Debug` output redacts transcript and preview text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptOutcome {
    /// The event was rejected and changed no state.
    Rejected,
    /// The event was accepted without a transcript action.
    Accepted,
    /// Provisional preview text changed for display.
    Preview,
    /// A final transcript is ready for one host delivery attempt.
    Deliver(PendingDelivery),
    /// Host-confirmed delivery completed the session.
    Delivered(SessionId),
}

/// Owns preview display state and the delivery gate for one core state owner.
pub struct TranscriptWorkflow {
    previews: PreviewPublisher,
    delivery: DeliveryGate,
}

impl Default for TranscriptWorkflow {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptWorkflow {
    pub fn new() -> Self {
        Self {
            previews: PreviewPublisher::new(),
            delivery: DeliveryGate::new(),
        }
    }

    /// Latest provisional preview state.
    pub fn preview(&self) -> Preview {
        self.previews.current()
    }

    /// Subscribe a view to provisional preview changes without polling.
    pub fn subscribe_preview(&self) -> PreviewSubscription {
        self.previews.subscribe()
    }

    /// Cloneable non-owning handle for subscribing to preview changes after
    /// this workflow moves to the core owner thread.
    pub fn preview_source(&self) -> PreviewSource {
        self.previews.source()
    }

    /// Final transcript waiting for host confirmation, if any.
    pub fn pending_delivery(&self) -> Option<&PendingDelivery> {
        self.delivery.pending()
    }

    /// Apply a command through `AppState` and update session-scoped preview
    /// and delivery state only when the command was accepted.
    pub fn apply_command(
        &mut self,
        state: &mut AppState,
        command: AppCommand,
    ) -> Result<CommandOutcome, CommandError> {
        let outcome = state.apply_command(command)?;
        match outcome {
            CommandOutcome::RecordingStarted(session) => {
                self.previews.begin_session(session);
                self.delivery.begin_session(session);
            }
            CommandOutcome::Cancelled(session) => {
                self.previews.end_session(session);
                self.delivery.abort(session);
            }
            CommandOutcome::Finalizing(_)
            | CommandOutcome::SettingsUpdated
            | CommandOutcome::ModelSelected(_)
            | CommandOutcome::LoadRequested(_) => {}
        }
        Ok(outcome)
    }

    /// Route one service notification through `AppState`.
    ///
    /// Rejected events leave previews and the delivery gate unchanged. An
    /// accepted `Partial` updates display-only preview state. An accepted
    /// `Completed` clears previews and yields one pending delivery. A raw
    /// `Delivered` event is accepted only when the gate already holds a
    /// pending final for that session; hosts normally call
    /// [`Self::confirm_delivery`] after a successful delivery attempt.
    pub fn accept_event(&mut self, state: &mut AppState, event: AppEvent) -> TranscriptOutcome {
        match event {
            AppEvent::Delivered(session) => {
                if !self.delivery.has_pending(session) {
                    return TranscriptOutcome::Rejected;
                }
                if state.accept_event(AppEvent::Delivered(session)).is_none() {
                    return TranscriptOutcome::Rejected;
                }
                let confirmed = self.delivery.confirm_delivery(session);
                debug_assert!(confirmed);
                TranscriptOutcome::Delivered(session)
            }
            AppEvent::Failed { session, error } => {
                if state
                    .accept_event(AppEvent::Failed { session, error })
                    .is_none()
                {
                    return TranscriptOutcome::Rejected;
                }
                self.previews.end_session(session);
                self.delivery.abort(session);
                TranscriptOutcome::Accepted
            }
            other => {
                let Some(accepted) = state.accept_event(other) else {
                    return TranscriptOutcome::Rejected;
                };
                match accepted {
                    AppEvent::Partial {
                        session,
                        sequence,
                        text,
                    } => {
                        if self.previews.publish(session, sequence, text) {
                            TranscriptOutcome::Preview
                        } else {
                            TranscriptOutcome::Rejected
                        }
                    }
                    AppEvent::Completed { session, text } => {
                        self.previews.end_session(session);
                        if let Some(pending) = self.delivery.accept_final(session, text).cloned() {
                            TranscriptOutcome::Deliver(pending)
                        } else {
                            // Fail closed if the gate ever diverges from state:
                            // never keep the session stuck in delivering or
                            // allow a second automatic commit.
                            if state
                                .accept_event(AppEvent::Failed {
                                    session,
                                    error: AppError::DeliveryBlocked,
                                })
                                .is_some()
                            {
                                self.delivery.abort(session);
                            }
                            TranscriptOutcome::Rejected
                        }
                    }
                    AppEvent::RecordingStarted(session) => {
                        self.previews.begin_session(session);
                        self.delivery.begin_session(session);
                        TranscriptOutcome::Accepted
                    }
                    AppEvent::CaptureFinalized(_) | AppEvent::InputChanged(_) => {
                        TranscriptOutcome::Accepted
                    }
                    AppEvent::Delivered(_) | AppEvent::Failed { .. } => TranscriptOutcome::Rejected,
                }
            }
        }
    }

    /// Confirm that the host delivered the final transcript for `session`.
    /// Completes the session in `AppState` at most once and clears retained
    /// delivery text. Duplicate, stale or unpreceded confirmations return
    /// false without mutating state.
    pub fn confirm_delivery(&mut self, state: &mut AppState, session: SessionId) -> bool {
        matches!(
            self.accept_event(state, AppEvent::Delivered(session)),
            TranscriptOutcome::Delivered(id) if id == session
        )
    }

    /// Mark delivery as blocked for `session`, discarding the pending
    /// transcript and failing the session with [`AppError::DeliveryBlocked`].
    /// Later confirmations or duplicate finals cannot cause another commit.
    pub fn block_delivery(&mut self, state: &mut AppState, session: SessionId) -> bool {
        if !self.delivery.has_pending(session) {
            return false;
        }
        if state
            .accept_event(AppEvent::Failed {
                session,
                error: AppError::DeliveryBlocked,
            })
            .is_none()
        {
            return false;
        }
        self.previews.end_session(session);
        self.delivery.abort(session);
        true
    }

    /// Stop preview subscriptions and drop any pending delivery on shutdown.
    pub fn shutdown(&mut self) {
        self.previews.shutdown();
        self.delivery.clear();
    }
}

impl fmt::Debug for TranscriptWorkflow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TranscriptWorkflow")
            .field("preview", &self.previews.current())
            .field("pending", &self.delivery.pending())
            .finish()
    }
}
