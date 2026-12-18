use std::{
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
};
use voxa_core::{AppError, lifecycle::Service};

/// Disposable lifecycle fixture for the GPUI prototype. The speech supervisor
/// lives in `voxa-speech-client`; this synthetic child carries no application
/// data or protocol.
pub struct ChildProcessService {
    command: Command,
    child: Option<Child>,
}

impl ChildProcessService {
    pub fn new(command: Command) -> Self {
        Self {
            command,
            child: None,
        }
    }
}

impl Service for ChildProcessService {
    fn start(&mut self) -> Result<(), AppError> {
        if self.child.is_none() {
            self.child = Some(
                self.command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .map_err(|_| AppError::WorkerUnavailable)?,
            );
        }
        Ok(())
    }

    fn request_stop(&mut self) -> Option<Receiver<()>> {
        let mut child = self.child.take()?;
        let _ = child.kill();
        let (done, finished) = mpsc::channel();
        // Signal completion only after reaping. A failed spawn or wait
        // disconnects the channel so the core reports a shutdown failure.
        let _ = thread::Builder::new()
            .name("voxa-reaper".into())
            .spawn(move || {
                if child.wait().is_ok() {
                    let _ = done.send(());
                }
            });
        Some(finished)
    }
}

impl Drop for ChildProcessService {
    fn drop(&mut self) {
        self.request_stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use voxa_core::{ApplicationLifecycle, ReopenAction, lifecycle::Services};

    #[test]
    fn failed_launch_leaves_nothing_to_stop() {
        let mut service = ChildProcessService::new(Command::new(""));
        assert_eq!(service.start(), Err(AppError::WorkerUnavailable));
        assert!(service.request_stop().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn reopen_preserves_child_and_quit_reaps_it() {
        let budget = Duration::from_secs(5);
        // cat waits on its private input pipe. Its PID is observed directly,
        // without shell scripts or shared temporary files.
        let mut service = ChildProcessService::new(Command::new("/bin/cat"));
        service.start().unwrap();
        let pid = service.child.as_ref().unwrap().id().to_string();
        let alive = || {
            Command::new("/bin/kill")
                .args(["-0", &pid])
                .output()
                .unwrap()
                .status
                .success()
        };
        let services = Services::start(vec![Box::new(service)], budget).unwrap();
        let mut lifecycle = ApplicationLifecycle::new(services);
        lifecycle.close_window();
        assert_eq!(lifecycle.reopen_window(), ReopenAction::CreateWindow);
        assert_eq!(lifecycle.reopen_window(), ReopenAction::FocusExisting);
        assert!(alive());
        let pending = lifecycle.begin_quit().unwrap();
        assert!(lifecycle.begin_quit().is_none());
        assert_eq!(lifecycle.reopen_window(), ReopenAction::Ignore);
        assert!(pending.wait(budget).is_empty());
        assert!(!alive());
    }
}
