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

/// Holds only services whose startup has been attempted.
#[must_use = "dropping the owner immediately requests shutdown"]
pub struct Services(Vec<Box<dyn Service>>);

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
}

impl Drop for Services {
    fn drop(&mut self) {
        // Early returns and unwinding must still signal every live service.
        while let Some(mut service) = self.0.pop() {
            service.request_stop();
        }
    }
}
