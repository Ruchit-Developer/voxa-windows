//! Owned, one-shot background work for a bounded service executor.
//!
//! Keep the task with the core state owner and enqueue the returned closure
//! on a service worker. Never give the work closure a UI handle. On a worker
//! wakeup, use [Task::try_apply] to update state on the owner thread. Session
//! events still go through [crate::AppState::accept_event] for ID validation.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

/// Read-only signal. Long operations should check it between bounded steps.
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    Applied,
    Cancelled,
    /// The executor discarded the job or its worker unwound before returning.
    WorkerStopped,
}

/// Sole authority to accept or discard the result. Cancelling and applying
/// both require exclusive access, so they cannot race on the owner thread.
pub struct Task<T> {
    cancelled: Arc<AtomicBool>,
    result: Option<Receiver<T>>,
    status: TaskStatus,
}

/// Prepare a single job without spawning a thread or waiting for capacity.
/// If scheduling fails, drop the closure so the owner observes WorkerStopped.
pub fn background_task<T: Send + 'static>(
    work: impl FnOnce(&Cancellation) -> T + Send + 'static,
) -> (Task<T>, impl FnOnce() + Send + 'static) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let token = Cancellation(cancelled.clone());
    let (sender, result) = mpsc::sync_channel(1);
    let job = move || {
        if !token.is_cancelled() {
            let value = work(&token);
            // Exactly one producer and one send. A disconnected owner has
            // already cancelled or dropped this task, so discard the value.
            let _ = sender.try_send(value);
        }
    };
    (
        Task {
            cancelled,
            result: Some(result),
            status: TaskStatus::Pending,
        },
        job,
    )
}

impl<T> Task<T> {
    /// Immediately invalidate even a queued result. Running work stops
    /// cooperatively. No thread join or UI callback occurs here.
    pub fn cancel(&mut self) {
        if self.status == TaskStatus::Pending {
            self.cancelled.store(true, Ordering::Release);
            self.status = TaskStatus::Cancelled;
            self.result = None;
        }
    }

    /// Apply a ready value once without blocking. Subsequent calls return
    /// the terminal status without invoking the callback again.
    pub fn try_apply(&mut self, apply: impl FnOnce(T)) -> TaskStatus {
        if let Some(result) = &self.result {
            match result.try_recv() {
                Ok(value) => {
                    self.status = TaskStatus::Applied;
                    self.result = None;
                    apply(value);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.status = TaskStatus::WorkerStopped;
                    self.result = None;
                }
            }
        }
        self.status
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}
