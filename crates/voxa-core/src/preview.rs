//! Display-only provisional preview text.
//!
//! [`PreviewPublisher`] is owned by the core and publishes only the latest
//! provisional words for the active session. It is intentionally separate from
//! [`UiSnapshot`](crate::snapshot::UiSnapshot): snapshots never carry transcript
//! or preview text, and previews never feed delivery. Previews are ordered by
//! `(session, sequence)` and subscribers receive the latest value without
//! polling.

use crate::SessionId;
use std::{
    fmt,
    future::poll_fn,
    sync::{Arc, Mutex, Weak},
    task::{Poll, Waker},
};

/// Provisional text for one accepted preview update.
///
/// `Debug` output redacts the text so diagnostics and test artifacts cannot
/// retain private speech.
#[derive(Clone, PartialEq, Eq)]
pub struct PreviewText {
    session: SessionId,
    sequence: u64,
    text: String,
}

impl PreviewText {
    /// Session that produced these provisional words.
    pub fn session(&self) -> SessionId {
        self.session
    }

    /// Strictly increasing preview sequence within the session.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Exact provisional text for display only.
    pub fn text(&self) -> &str {
        &self.text
    }
}

impl fmt::Debug for PreviewText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreviewText")
            .field("session", &self.session)
            .field("sequence", &self.sequence)
            .field("text", &"<redacted>")
            .finish()
    }
}

/// Latest provisional display state.
///
/// `Debug` output redacts preview text.
#[derive(Clone, PartialEq, Eq)]
pub enum Preview {
    /// No provisional words are displayed.
    Empty,
    /// Provisional words for the active session.
    Text(PreviewText),
}

impl Preview {
    /// The provisional text, if any.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Empty => None,
            Self::Text(text) => Some(text.text()),
        }
    }

    /// Session associated with the displayed text, if any.
    pub fn session(&self) -> Option<SessionId> {
        match self {
            Self::Empty => None,
            Self::Text(text) => Some(text.session()),
        }
    }

    /// Sequence associated with the displayed text, if any.
    pub fn sequence(&self) -> Option<u64> {
        match self {
            Self::Empty => None,
            Self::Text(text) => Some(text.sequence()),
        }
    }

    /// True when no provisional words are displayed.
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

impl fmt::Debug for Preview {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => formatter.write_str("Empty"),
            Self::Text(text) => formatter.debug_tuple("Text").field(text).finish(),
        }
    }
}

struct Shared {
    latest: Preview,
    active_session: Option<SessionId>,
    last_session: Option<SessionId>,
    last_sequence: u64,
    closed: bool,
    waiters: Vec<(Arc<()>, Waker)>,
}

/// Owned by the core. Publishes provisional previews and wakes waiting views.
///
/// Dropping the publisher clears the latest preview and closes every
/// subscription after its final update.
pub struct PreviewPublisher(Arc<Mutex<Shared>>);

impl Default for PreviewPublisher {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewPublisher {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(Shared {
            latest: Preview::Empty,
            active_session: None,
            last_session: None,
            last_sequence: 0,
            closed: false,
            waiters: Vec::new(),
        })))
    }

    /// The first read returns the latest preview, including [`Preview::Empty`].
    pub fn subscribe(&self) -> PreviewSubscription {
        PreviewSubscription {
            shared: self.0.clone(),
            seen: None,
            key: Arc::new(()),
        }
    }

    /// A cloneable, non-owning handle for a UI bridge that must subscribe
    /// after the core owner has moved this publisher to its thread. Dropping
    /// every source never closes the publisher.
    pub fn source(&self) -> PreviewSource {
        PreviewSource {
            shared: Arc::downgrade(&self.0),
        }
    }

    /// Latest preview value. Late subscribers receive the same value.
    pub fn current(&self) -> Preview {
        self.0.lock().unwrap().latest.clone()
    }

    /// Begin accepting previews for a new session and clear any earlier text.
    /// Calling this again for the same active session is idempotent. Older or
    /// closed sessions are rejected.
    pub fn begin_session(&self, session: SessionId) -> bool {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            if shared.closed {
                return false;
            }
            if shared.active_session == Some(session) {
                return true;
            }
            if shared.last_session.is_some_and(|last| session <= last) {
                return false;
            }
            shared.active_session = Some(session);
            shared.last_session = Some(session);
            shared.last_sequence = 0;
            if clear_latest(&mut shared) {
                std::mem::take(&mut shared.waiters)
            } else {
                Vec::new()
            }
        };
        wake(waiters);
        true
    }

    /// Publish provisional text for the active session.
    ///
    /// Sequences start at one and must be strictly increasing within the
    /// session. Stale, reordered, duplicate, empty-sequence and wrong-session
    /// previews are ignored without changing the displayed text.
    pub fn publish(&self, session: SessionId, sequence: u64, text: impl Into<String>) -> bool {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            if shared.closed
                || shared.active_session != Some(session)
                || sequence == 0
                || sequence <= shared.last_sequence
            {
                return false;
            }
            shared.last_sequence = sequence;
            shared.latest = Preview::Text(PreviewText {
                session,
                sequence,
                text: text.into(),
            });
            std::mem::take(&mut shared.waiters)
        };
        wake(waiters);
        true
    }

    /// Clear the displayed preview for a session after a final, cancellation,
    /// failure or explicit end. Previews for that session are rejected until a
    /// newer session begins.
    pub fn end_session(&self, session: SessionId) -> bool {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            if shared.closed || shared.active_session != Some(session) {
                return false;
            }
            shared.active_session = None;
            shared.last_sequence = 0;
            if clear_latest(&mut shared) {
                std::mem::take(&mut shared.waiters)
            } else {
                Vec::new()
            }
        };
        wake(waiters);
        true
    }

    /// Clear the displayed preview without ending the active session. Later
    /// publishes for the active session with a higher sequence can display
    /// text again. No-op while no preview is displayed or after shutdown.
    pub fn hide(&self) {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            if shared.closed || !clear_latest(&mut shared) {
                return;
            }
            std::mem::take(&mut shared.waiters)
        };
        wake(waiters);
    }

    /// Clear the displayed preview and stop accepting previews for the
    /// current session. A later newer session can begin normally.
    pub fn clear(&self) {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            if shared.closed {
                return;
            }
            shared.active_session = None;
            shared.last_sequence = 0;
            if clear_latest(&mut shared) {
                std::mem::take(&mut shared.waiters)
            } else {
                Vec::new()
            }
        };
        wake(waiters);
    }

    /// Clear the displayed preview and close every subscription. Further
    /// publishes and session changes are rejected. Idempotent.
    pub fn shutdown(&self) {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            shared.closed = true;
            shared.active_session = None;
            shared.last_sequence = 0;
            shared.latest = Preview::Empty;
            std::mem::take(&mut shared.waiters)
        };
        wake(waiters);
    }
}

impl Drop for PreviewPublisher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl fmt::Debug for PreviewPublisher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shared = self.0.lock().unwrap();
        formatter
            .debug_struct("PreviewPublisher")
            .field("latest", &shared.latest)
            .field("closed", &shared.closed)
            .finish()
    }
}

/// Cloneable non-owning access to a [`PreviewPublisher`]. A source created
/// before the publisher is dropped still yields a closed, empty subscription.
#[derive(Clone, Default)]
pub struct PreviewSource {
    shared: Weak<Mutex<Shared>>,
}

impl PreviewSource {
    /// Latest preview value, or [`Preview::Empty`] after publisher shutdown.
    pub fn current(&self) -> Preview {
        self.shared
            .upgrade()
            .map(|shared| shared.lock().unwrap().latest.clone())
            .unwrap_or(Preview::Empty)
    }

    /// Subscribe to preview changes. If the publisher has already closed, the
    /// first wait returns `None` after observing the empty state.
    pub fn subscribe(&self) -> PreviewSubscription {
        let shared = self.shared.upgrade().unwrap_or_else(|| {
            Arc::new(Mutex::new(Shared {
                latest: Preview::Empty,
                active_session: None,
                last_session: None,
                last_sequence: 0,
                closed: true,
                waiters: Vec::new(),
            }))
        });
        PreviewSubscription {
            shared,
            seen: None,
            key: Arc::new(()),
        }
    }
}

fn clear_latest(shared: &mut Shared) -> bool {
    if matches!(shared.latest, Preview::Empty) {
        return false;
    }
    shared.latest = Preview::Empty;
    true
}

fn wake(waiters: Vec<(Arc<()>, Waker)>) {
    // Executor callbacks can re-enter the publisher.
    for (_, waker) in waiters {
        waker.wake();
    }
}

/// Latest-value subscription for a UI view. Intermediate previews coalesce and
/// rapid updates never require polling on every frame.
pub struct PreviewSubscription {
    shared: Arc<Mutex<Shared>>,
    seen: Option<Preview>,
    key: Arc<()>,
}

impl PreviewSubscription {
    /// Wait for the latest preview that differs from the last one observed.
    /// `None` signals publisher shutdown after any final cleared preview.
    /// Dropping the future unregisters the wait.
    pub async fn changed(&mut self) -> Option<Preview> {
        let wait = Wait {
            shared: &self.shared,
            key: &self.key,
        };
        poll_fn(|cx| {
            let waker = cx.waker().clone();
            let mut shared = wait.shared.lock().unwrap();
            if self.seen.as_ref() != Some(&shared.latest) {
                let latest = shared.latest.clone();
                self.seen = Some(latest.clone());
                return Poll::Ready(Some(latest));
            }
            if shared.closed {
                return Poll::Ready(None);
            }
            // Check and register under the same lock to avoid lost updates.
            let old = wait.remove(&mut shared);
            shared.waiters.push((wait.key.clone(), waker));
            drop(shared);
            drop(old);
            Poll::Pending
        })
        .await
    }
}

struct Wait<'a> {
    shared: &'a Mutex<Shared>,
    key: &'a Arc<()>,
}

impl Wait<'_> {
    fn remove(&self, shared: &mut Shared) -> Option<Waker> {
        let index = shared
            .waiters
            .iter()
            .position(|(key, _)| Arc::ptr_eq(key, self.key))?;
        Some(shared.waiters.swap_remove(index).1)
    }
}

impl Drop for Wait<'_> {
    fn drop(&mut self) {
        let removed = self.remove(&mut self.shared.lock().unwrap());
        drop(removed);
    }
}
