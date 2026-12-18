//! Portable destination-protection and delivery policy.
//!
//! [`ProtectionPolicy`] turns destination observations from
//! [`voxa_platform::insertion::DestinationState`] into preview and automatic
//! delivery decisions for one recording session. It carries no transcript,
//! audio or clipboard contents and its `Debug` output is safe for diagnostics.
//!
//! Legacy macOS behavior hid previews only for detected secure inputs. This
//! portable policy is deliberately fail-closed for every destination that is
//! not verified [`DestinationState::Ready`]: provisional words are hidden for
//! protected, changed and unverifiable targets, and once previews are
//! suppressed for a session they stay hidden until a new session starts.
//! Automatic delivery is blocked for any non-ready state with the typed
//! [`Blocked`] reason and explicit [`Blocked::fallback`] action. Observing a
//! protected target latches protection for the rest of the session so focus
//! returning to a normal field cannot cause transcript text to be staged on
//! the clipboard.

use crate::SessionId;
use std::fmt;
use voxa_platform::Fallback;
pub use voxa_platform::insertion::{Blocked, DestinationState};

/// Whether provisional preview text may be displayed for the active session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAccess {
    /// The destination is verified ready and previews have not been
    /// suppressed in this session.
    Allowed,
    /// Previews must be hidden and must not be published for this session.
    Suppressed,
}

/// Whether automatic insertion may proceed for the active session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryAccess {
    /// The destination is verified ready and automatic delivery may proceed.
    Allowed,
    /// Automatic delivery must not stage or paste transcript text. The host
    /// offers [`Blocked::fallback`] and never copies automatically.
    Blocked(Blocked),
}

/// Per-session destination state for preview and delivery decisions.
///
/// A new policy is fail-closed: previews are suppressed and automatic delivery
/// is blocked with [`Blocked::Unsupported`] until a destination state is
/// explicitly reported. Hosts that capture or verify a destination report it
/// with [`ProtectionPolicy::begin_session`] when recording starts and
/// [`ProtectionPolicy::observe`] before previews and final delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectionPolicy {
    session: Option<SessionId>,
    current: DestinationState,
    protected_seen: bool,
    previews_suppressed: bool,
}

impl Default for ProtectionPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl ProtectionPolicy {
    pub fn new() -> Self {
        Self {
            session: None,
            current: DestinationState::Unavailable,
            protected_seen: false,
            previews_suppressed: true,
        }
    }

    /// Active session tracked by this policy, if any.
    pub fn session(&self) -> Option<SessionId> {
        self.session
    }

    /// Latest observed destination state.
    pub fn current(&self) -> DestinationState {
        self.current
    }

    /// True once a protected target was observed during this session.
    pub fn protected_seen(&self) -> bool {
        self.protected_seen
    }

    /// Start tracking a new session with the destination state captured when
    /// recording starts.
    pub fn begin_session(&mut self, session: SessionId, state: DestinationState) {
        self.session = Some(session);
        self.current = state;
        self.protected_seen = matches!(state, DestinationState::Protected);
        self.previews_suppressed = !matches!(state, DestinationState::Ready) || self.protected_seen;
    }

    /// Recheck the destination for the active session.
    ///
    /// Stale observations are ignored. A protected observation latches for
    /// the rest of the session; any non-ready observation suppresses previews
    /// for the rest of the session. Returns false when `session` is not the
    /// tracked active session.
    pub fn observe(&mut self, session: SessionId, state: DestinationState) -> bool {
        if self.session != Some(session) {
            return false;
        }
        if matches!(state, DestinationState::Protected) {
            self.protected_seen = true;
        }
        self.current = state;
        if !matches!(state, DestinationState::Ready) || self.protected_seen {
            self.previews_suppressed = true;
        }
        true
    }

    /// Preview policy for the current session.
    pub fn preview(&self) -> PreviewAccess {
        if self.previews_suppressed {
            PreviewAccess::Suppressed
        } else {
            PreviewAccess::Allowed
        }
    }

    /// Automatic delivery policy for the current session.
    ///
    /// A protected observation blocks delivery for the rest of the session
    /// even if focus later returns to a ready destination.
    pub fn delivery(&self) -> DeliveryAccess {
        if self.protected_seen {
            return DeliveryAccess::Blocked(Blocked::ProtectedDestination);
        }
        match self.current {
            DestinationState::Ready => DeliveryAccess::Allowed,
            DestinationState::Changed => DeliveryAccess::Blocked(Blocked::ChangedDestination),
            DestinationState::Protected => DeliveryAccess::Blocked(Blocked::ProtectedDestination),
            DestinationState::Unavailable => DeliveryAccess::Blocked(Blocked::Unsupported),
        }
    }

    /// Stop tracking `session`. Returns false for a stale or inactive session.
    pub fn end_session(&mut self, session: SessionId) -> bool {
        if self.session != Some(session) {
            return false;
        }
        *self = Self::new();
        true
    }

    /// Clear session tracking and restore the default legacy state.
    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

/// A final transcript whose automatic delivery was blocked by the protection
/// policy. The host may offer this text for an explicit user copy action; it
/// must never stage or paste it automatically. `Debug` output redacts the
/// transcript text.
#[derive(Clone, PartialEq, Eq)]
pub struct BlockedDelivery {
    session: SessionId,
    reason: Blocked,
    text: String,
}

impl BlockedDelivery {
    pub(crate) fn new(session: SessionId, reason: Blocked, text: String) -> Self {
        Self {
            session,
            reason,
            text,
        }
    }

    /// Session that produced this final transcript.
    pub fn session(&self) -> SessionId {
        self.session
    }

    /// Typed reason automatic delivery was blocked.
    pub fn reason(&self) -> Blocked {
        self.reason
    }

    /// Explicit user action for the UI. It never copies or pastes on its own.
    pub fn fallback(&self) -> Fallback {
        self.reason.fallback()
    }

    /// Exact final transcript text for an explicit manual copy action.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Consume the blocked transcript and return its exact text.
    pub fn into_text(self) -> String {
        self.text
    }
}

impl fmt::Debug for BlockedDelivery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BlockedDelivery")
            .field("session", &self.session)
            .field("reason", &self.reason)
            .field("fallback", &self.reason.fallback())
            .field("text", &"<redacted>")
            .finish()
    }
}
