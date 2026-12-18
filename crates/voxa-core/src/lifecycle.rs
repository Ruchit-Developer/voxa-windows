//! Ordered service ownership for the core thread. Startup and graceful
//! shutdown may wait and must run off the UI thread.

use crate::AppError;
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

/// Construct services dormant and list dependencies before their consumers.
pub trait Service: Send {
    fn start(&mut self) -> Result<(), AppError>;

    /// Invalidate callbacks, cancel owned tasks and initiate resource release.
    /// Called once even when start failed partway through. Return None when
    /// already stopped, otherwise send () when cleanup finishes. Neither this
    /// method nor the destructor may wait for workers or perform a blocking send.
    fn request_stop(&mut self) -> Option<Receiver<()>>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct ShutdownFailure {
    /// Zero-based position in the startup list.
    pub index: usize,
    pub reason: RecvTimeoutError,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StartupFailure {
    pub index: usize,
    pub cause: AppError,
    pub rollback_failures: Vec<ShutdownFailure>,
}

/// The window action required after the desktop asks to reopen the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReopenAction {
    /// A window is still open; bring it forward without creating another.
    FocusExisting,
    /// The window was closed; create one using the existing core services.
    CreateWindow,
    /// The app is quitting, so a late reopen request must do nothing.
    Ignore,
}

/// Owns the started service stack for the lifetime of the desktop session.
/// Closing and reopening windows never restarts services. Quitting takes the
/// services exactly once so callers can shut them down off the UI thread.
#[must_use = "dropping the lifecycle immediately requests service shutdown"]
pub struct ApplicationLifecycle {
    services: Option<Services>,
    window_open: bool,
}

impl ApplicationLifecycle {
    pub fn new(services: Services) -> Self {
        Self {
            services: Some(services),
            window_open: true,
        }
    }

    pub fn is_window_open(&self) -> bool {
        self.window_open && !self.is_quitting()
    }

    pub fn is_quitting(&self) -> bool {
        self.services.is_none()
    }

    /// Closing a window keeps the process and its services alive.
    pub fn close_window(&mut self) {
        if !self.is_quitting() {
            self.window_open = false;
        }
    }

    /// Reopening only recreates the window view. It never calls start again.
    pub fn reopen_window(&mut self) -> ReopenAction {
        if self.is_quitting() {
            return ReopenAction::Ignore;
        }
        if self.window_open {
            return ReopenAction::FocusExisting;
        }
        self.window_open = true;
        ReopenAction::CreateWindow
    }

    /// Remove the service stack once. Stop hooks are requested immediately
    /// but never waited for on this thread; return None after the first quit.
    pub fn begin_quit(&mut self) -> Option<PendingShutdown> {
        self.window_open = false;
        self.services.take().map(Services::request_shutdown)
    }
}

/// Holds only services whose startup has been attempted.
#[must_use = "dropping the owner immediately requests shutdown"]
pub struct Services(Vec<Box<dyn Service>>);

/// Services have already received their nonblocking stop request. Waiting for
/// completion can happen on a background thread using one shared budget.
#[must_use = "call wait to collect shutdown failures"]
pub struct PendingShutdown {
    started: Instant,
    pending: Vec<(usize, Receiver<()>)>,
}

impl PendingShutdown {
    pub fn wait(self, budget: Duration) -> Vec<ShutdownFailure> {
        let mut failures = Vec::new();
        for (index, done) in self.pending {
            if let Err(reason) = done.recv_timeout(budget.saturating_sub(self.started.elapsed())) {
                failures.push(ShutdownFailure { index, reason });
            }
        }
        failures
    }
}

impl Services {
    /// On failure, unwind the partially started service and its dependencies
    /// before returning the original error. Later services remain dormant.
    pub fn start(
        services: Vec<Box<dyn Service>>,
        rollback_budget: Duration,
    ) -> Result<Self, StartupFailure> {
        let mut owner = Self(Vec::with_capacity(services.len()));
        for (index, service) in services.into_iter().enumerate() {
            owner.0.push(service);
            if let Err(cause) = owner.0[index].start() {
                return Err(StartupFailure {
                    index,
                    cause,
                    rollback_failures: owner.shutdown(rollback_budget),
                });
            }
        }
        Ok(owner)
    }

    /// Release in reverse order. One wait budget covers the entire stack.
    /// Even after expiry every remaining service receives a stop request.
    pub fn shutdown(mut self, budget: Duration) -> Vec<ShutdownFailure> {
        let started = Instant::now();
        let mut failures = Vec::new();
        while let Some(mut service) = self.0.pop() {
            if let Some(done) = service.request_stop()
                && let Err(reason) = done.recv_timeout(budget.saturating_sub(started.elapsed()))
            {
                failures.push(ShutdownFailure {
                    index: self.0.len(),
                    reason,
                });
            }
        }
        failures
    }

    /// Ask every service to stop immediately without waiting. Stop hooks must
    /// return promptly. Send the result to a background thread for `wait`.
    fn request_shutdown(mut self) -> PendingShutdown {
        let started = Instant::now();
        let mut pending = Vec::with_capacity(self.0.len());
        while let Some(mut service) = self.0.pop() {
            let index = self.0.len();
            if let Some(done) = service.request_stop() {
                pending.push((index, done));
            }
        }
        PendingShutdown { started, pending }
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        // Early returns and unwinding must still signal every live service.
        while let Some(mut service) = self.0.pop() {
            service.request_stop();
        }
    }
}
