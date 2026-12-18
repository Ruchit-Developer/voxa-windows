//! Per-session gate for accepted final transcripts.
//!
//! The gate accepts at most one final transcript for the active session and
//! keeps it pending until the host confirms that delivery succeeded or reports
//! a failure, cancellation or blocked destination. Provisional preview text
//! never enters this gate. Late, duplicate or out-of-order finals and commits
//! are rejected without mutating the pending delivery.

use crate::SessionId;
use std::fmt;

/// Final transcript awaiting one host delivery attempt.
///
/// `Debug` output redacts the transcript text.
#[derive(Clone, PartialEq, Eq)]
pub struct PendingDelivery {
    session: SessionId,
    text: String,
}

impl PendingDelivery {
    /// Session that produced this final transcript.
    pub fn session(&self) -> SessionId {
        self.session
    }

    /// Exact final transcript text, preserving Unicode and whitespace.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Consume the pending delivery and return its exact text.
    pub fn into_text(self) -> String {
        self.text
    }
}

impl fmt::Debug for PendingDelivery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingDelivery")
            .field("session", &self.session)
            .field("text", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatePhase {
    Idle,
    AwaitingFinal(SessionId),
    Pending(SessionId),
    Closed(SessionId),
}

/// Owns the single pending final transcript for the core owner.
#[derive(Debug)]
pub struct DeliveryGate {
    pending: Option<PendingDelivery>,
    phase: GatePhase,
    last_session: Option<SessionId>,
}

impl Default for DeliveryGate {
    fn default() -> Self {
        Self::new()
    }
}

impl DeliveryGate {
    pub fn new() -> Self {
        Self {
            pending: None,
            phase: GatePhase::Idle,
            last_session: None,
        }
    }

    /// Begin awaiting a final for a new session. Repeating this for the same
    /// active session is idempotent; stale or duplicated sessions are rejected.
    pub fn begin_session(&mut self, session: SessionId) -> bool {
        if self.phase == GatePhase::AwaitingFinal(session) {
            return true;
        }
        if self.last_session.is_some_and(|last| session <= last) {
            return false;
        }
        self.pending = None;
        self.phase = GatePhase::AwaitingFinal(session);
        self.last_session = Some(session);
        true
    }

    /// Accept the one final transcript for an active session. Duplicate,
    /// stale and out-of-order finals return `None` without replacing the
    /// existing pending delivery.
    pub fn accept_final(&mut self, session: SessionId, text: String) -> Option<&PendingDelivery> {
        if self.phase != GatePhase::AwaitingFinal(session) || self.pending.is_some() {
            return None;
        }
        self.pending = Some(PendingDelivery { session, text });
        self.phase = GatePhase::Pending(session);
        self.pending.as_ref()
    }

    /// The final transcript waiting for host confirmation, if any.
    pub fn pending(&self) -> Option<&PendingDelivery> {
        self.pending.as_ref()
    }

    /// True only while `session` has a pending unconfirmed delivery.
    pub fn has_pending(&self, session: SessionId) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.session == session)
    }

    /// Confirm that the host delivered the pending transcript. Succeeds at
    /// most once per session and clears the retained text. Duplicate or stale
    /// confirmations are rejected.
    pub fn confirm_delivery(&mut self, session: SessionId) -> bool {
        if self.phase != GatePhase::Pending(session) {
            return false;
        }
        let Some(pending) = self.pending.take() else {
            return false;
        };
        if pending.session != session {
            self.pending = Some(pending);
            return false;
        }
        self.phase = GatePhase::Closed(session);
        true
    }

    /// Fail, cancel or block delivery for `session`, discarding its pending
    /// text and rejecting later finals or confirmations for that session.
    pub fn abort(&mut self, session: SessionId) -> bool {
        match self.phase {
            GatePhase::AwaitingFinal(active) | GatePhase::Pending(active) if active == session => {
                self.pending = None;
                self.phase = GatePhase::Closed(session);
                true
            }
            _ => false,
        }
    }

    /// Drop any pending delivery and stop accepting events for it. The
    /// monotonic session history is retained so late finals remain rejected.
    pub fn clear(&mut self) {
        self.pending = None;
        self.phase = GatePhase::Idle;
    }
}
