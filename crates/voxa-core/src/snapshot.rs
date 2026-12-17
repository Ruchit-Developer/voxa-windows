//! Latest-value subscriptions for UI views. The core publishes after an
//! accepted transition. Views await changes without polling on every frame.

use crate::{AppError, AppState, ModelSelection, RecordingState, WorkerReadiness};
use std::{
    future::poll_fn,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
};

/// A read-only projection of one state transition. No transcript, audio,
/// session counter or mutable state owner is handed to the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiSnapshot {
    pub recording: RecordingState,
    pub worker: WorkerReadiness,
    pub model: ModelSelection,
    pub error: Option<AppError>,
    pub live_transcription: bool,
    pub idle_unload_minutes: Option<u16>,
}

impl From<&AppState> for UiSnapshot {
    fn from(state: &AppState) -> Self {
        Self {
            recording: state.recording(),
            worker: state.worker_readiness(),
            model: state.selected_model(),
            error: state.error(),
            live_transcription: state.live_transcription(),
            idle_unload_minutes: state.idle_unload_minutes(),
        }
    }
}

struct Shared {
    latest: UiSnapshot,
    closed: bool,
    waiters: Vec<(Arc<()>, Waker)>,
}

/// Owned by the core. Dropping it wakes all waiting subscribers.
pub struct SnapshotPublisher(Arc<Mutex<Shared>>);

pub struct Subscription {
    shared: Arc<Mutex<Shared>>,
    seen: Option<UiSnapshot>,
    key: Arc<()>,
}

impl SnapshotPublisher {
    pub fn new(state: &AppState) -> Self {
        Self(Arc::new(Mutex::new(Shared {
            latest: state.into(),
            closed: false,
            waiters: Vec::new(),
        })))
    }

    /// The first read returns the latest snapshot even if the app is idle.
    pub fn subscribe(&self) -> Subscription {
        Subscription {
            shared: self.0.clone(),
            seen: None,
            key: Arc::new(()),
        }
    }

    pub fn publish(&self, state: &AppState) {
        self.update(Some(state.into()));
    }

    fn update(&self, snapshot: Option<UiSnapshot>) {
        let waiters = {
            let mut shared = self.0.lock().unwrap();
            match snapshot {
                Some(next) if next == shared.latest => return,
                Some(next) => shared.latest = next,
                None => shared.closed = true,
            }
            std::mem::take(&mut shared.waiters)
        };
        // Executor callbacks can re-enter the publisher.
        for (_, waker) in waiters {
            waker.wake();
        }
    }
}

impl Drop for SnapshotPublisher {
    fn drop(&mut self) {
        self.update(None);
    }
}

impl Subscription {
    /// Wait for the latest state that differs from the last one observed.
    /// Intermediate states coalesce. None signals publisher shutdown after
    /// the final unread snapshot. Dropping the future unregisters the wait.
    pub async fn changed(&mut self) -> Option<UiSnapshot> {
        let wait = Wait {
            shared: &self.shared,
            key: &self.key,
        };
        poll_fn(|cx| {
            let waker = cx.waker().clone();
            let mut shared = wait.shared.lock().unwrap();
            if Some(shared.latest) != self.seen {
                self.seen = Some(shared.latest);
                return Poll::Ready(self.seen);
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
