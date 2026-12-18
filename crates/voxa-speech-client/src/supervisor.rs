//! Supervision of one standalone speech worker process.
//!
//! [`WorkerSupervisor`] implements [`voxa_core::lifecycle::Service`] so the
//! desktop lifecycle can start the child with other services and coordinate
//! termination on shutdown. It spawns one child, completes the protocol
//! handshake within a bounded timeout, confirms the command loop with a ping
//! and reaps the child after the parent closes its input pipe. Failed launch
//! and failed handshake paths always kill and reap the child before returning,
//! and the destructor initiates the same nonblocking cleanup as shutdown.

use crate::{PipeReader, PipeWriter, RequestDeadlines, RequestIdSource, SpeechClient};
use std::{
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use voxa_core::{AppError, lifecycle::Service};
use voxa_speech_protocol::Event;

const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_millis(200);
const REAPER_POLL: Duration = Duration::from_millis(5);

/// Coordinates one speech worker process and its protocol connection.
///
/// The supervisor never waits on the caller's thread inside `request_stop` or
/// `Drop`. Reaping runs on a dedicated thread and reports completion through
/// the receiver returned by `request_stop`.
pub struct WorkerSupervisor {
    command: Command,
    ids: RequestIdSource,
    client_version: String,
    deadlines: RequestDeadlines,
    ready_timeout: Duration,
    shutdown_grace: Duration,
    child: Option<Child>,
    client: Option<SpeechClient>,
    stopping: Option<Arc<StopSignal>>,
}

impl WorkerSupervisor {
    /// Build a dormant supervisor for `command`.
    ///
    /// Standard input and output are piped for the protocol; stderr is
    /// inherited so redacted worker diagnostics reach the parent's stderr.
    pub fn new(mut command: Command) -> Self {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        Self {
            command,
            ids: RequestIdSource::new(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            deadlines: RequestDeadlines::default(),
            ready_timeout: DEFAULT_READY_TIMEOUT,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            child: None,
            client: None,
            stopping: None,
        }
    }

    /// Share a request ID allocator across restarts. The allocator is kept by
    /// the supervisor and never reset when a child is replaced.
    pub fn with_request_ids(mut self, ids: RequestIdSource) -> Self {
        self.ids = ids;
        self
    }

    /// Maximum time to wait for the worker handshake and readiness ping.
    pub fn with_ready_timeout(mut self, timeout: Duration) -> Self {
        self.ready_timeout = timeout;
        self
    }

    /// Grace period for a worker to exit after its input pipe closes before
    /// the supervisor kills it.
    pub fn with_shutdown_grace(mut self, grace: Duration) -> Self {
        self.shutdown_grace = grace;
        self
    }

    /// Version string sent in `client_hello` for diagnostics only.
    pub fn with_client_version(mut self, version: impl Into<String>) -> Self {
        self.client_version = version.into();
        self
    }

    /// Configure the default deadlines applied to every client this
    /// supervisor starts.
    pub fn with_request_deadlines(mut self, deadlines: RequestDeadlines) -> Self {
        self.deadlines = deadlines;
        self
    }

    /// The running child's process ID, if a child is currently owned.
    pub fn child_id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// True while a child is running and its protocol connection is open.
    pub fn is_ready(&self) -> bool {
        self.child.is_some()
            && self
                .client
                .as_ref()
                .is_some_and(|client| !client.is_disconnected())
    }

    /// Clone the active protocol client for model and audio requests.
    pub fn client(&self) -> Option<SpeechClient> {
        self.client.clone()
    }

    /// The request ID allocator used by this supervisor and its clients.
    pub fn request_ids(&self) -> RequestIdSource {
        self.ids.clone()
    }

    /// True while the supervisor is still reaping a child it stopped.
    pub fn is_stopping(&self) -> bool {
        self.stopping
            .as_ref()
            .is_some_and(|signal| !signal.is_done())
    }

    /// Wait for a previous reaper to finish before spawning a replacement.
    fn wait_for_previous_stop(&mut self) -> Result<(), AppError> {
        let Some(signal) = self.stopping.take() else {
            return Ok(());
        };
        if signal.wait(self.ready_timeout) {
            Ok(())
        } else {
            self.stopping = Some(signal);
            Err(AppError::WorkerUnavailable)
        }
    }

    /// Spawn the child and complete the handshake plus readiness ping.
    fn spawn_ready(&mut self) -> Result<(Child, SpeechClient), AppError> {
        let mut child = self
            .command
            .spawn()
            .map_err(|_| AppError::WorkerUnavailable)?;
        let Some(stdin) = child.stdin.take() else {
            kill_and_reap(child);
            return Err(AppError::WorkerUnavailable);
        };
        let Some(stdout) = child.stdout.take() else {
            kill_and_reap(child);
            return Err(AppError::WorkerUnavailable);
        };

        let ids = self.ids.clone();
        let version = self.client_version.clone();
        let deadlines = self.deadlines;
        let (sender, receiver) = mpsc::sync_channel(1);
        let handshake = thread::Builder::new()
            .name("voxa-speech-handshake".into())
            .spawn(move || {
                let result = SpeechClient::connect_with_ids_and_deadlines(
                    PipeWriter::new(stdin),
                    PipeReader::new(stdout),
                    &version,
                    ids,
                    deadlines,
                );
                let _ = sender.send(result);
            });
        let handle = match handshake {
            Ok(handle) => handle,
            Err(_) => {
                kill_and_reap(child);
                return Err(AppError::WorkerUnavailable);
            }
        };

        let client = match receiver.recv_timeout(self.ready_timeout) {
            Ok(Ok(client)) => client,
            Ok(Err(_)) | Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                // Kill first so a handshake thread blocked on stdout observes
                // EOF and can be joined without leaking the child or thread.
                kill_and_reap(child);
                let _ = handle.join();
                return Err(AppError::WorkerUnavailable);
            }
        };
        let _ = handle.join();

        // The handshake only proves the peer spoke protocol version 1. A ping
        // confirms the command loop is live before the supervisor reports
        // readiness to the application.
        let ready = match client.ping() {
            Ok(request) => matches!(
                request.wait_timeout(self.ready_timeout),
                Ok(Event::Pong { .. })
            ),
            Err(_) => false,
        };
        if !ready {
            client.close();
            kill_and_reap(child);
            return Err(AppError::WorkerUnavailable);
        }

        match child.try_wait() {
            Ok(None) => Ok((child, client)),
            _ => {
                client.close();
                kill_and_reap(child);
                Err(AppError::WorkerUnavailable)
            }
        }
    }
}

impl Service for WorkerSupervisor {
    fn start(&mut self) -> Result<(), AppError> {
        // A supervisor owns at most one child. Starting again while it is
        // healthy is idempotent; a dead or disconnected child is cleaned up
        // and replaced.
        if self.child.is_some() {
            let running = match self.child.as_mut().map(Child::try_wait) {
                Some(Ok(None)) => true,
                Some(Ok(Some(_))) => false,
                Some(Err(_)) | None => {
                    // We cannot trust the child state; reclaim it before
                    // deciding whether a replacement can be spawned.
                    if let Some(child) = self.child.take() {
                        kill_and_reap(child);
                    }
                    false
                }
            };
            if running && self.is_ready() {
                return Ok(());
            }
            if running {
                let _ = self.request_stop();
            } else {
                // The child has already exited; close its connection so any
                // pending calls fail with the disconnect, then clear it.
                if let Some(client) = self.client.take() {
                    client.close();
                }
                self.child = None;
            }
        }
        self.wait_for_previous_stop()?;
        self.client = None;
        let (child, client) = self.spawn_ready()?;
        self.child = Some(child);
        self.client = Some(client);
        Ok(())
    }

    fn request_stop(&mut self) -> Option<Receiver<()>> {
        // Closing the client drops the shared writer pipe even if callers
        // still hold client clones. The worker exits cleanly on EOF; the
        // reaper kills it if it does not.
        if let Some(client) = self.client.take() {
            client.close();
        }
        let child = self.child.take()?;

        let (done, finished) = mpsc::channel();
        let sender = done.clone();
        let signal = Arc::new(StopSignal::default());
        self.stopping = Some(signal.clone());
        let grace = self.shutdown_grace;
        let child_slot = Arc::new(Mutex::new(Some(child)));
        let reaper_child = child_slot.clone();
        let reaper_signal = signal.clone();
        let spawned = thread::Builder::new()
            .name("voxa-speech-reaper".into())
            .spawn(move || {
                let mut child = reaper_child
                    .lock()
                    .unwrap()
                    .take()
                    .expect("reaper owns the child");
                reap(&mut child, grace);
                reaper_signal.mark_done();
                let _ = sender.send(());
            });
        if spawned.is_err() {
            // Thread creation failed; reclaim the child inline rather than
            // dropping it without a kill and wait.
            if let Some(child) = child_slot.lock().unwrap().take() {
                kill_and_reap(child);
            }
            signal.mark_done();
            let _ = done.send(());
        }
        Some(finished)
    }
}

impl Drop for WorkerSupervisor {
    fn drop(&mut self) {
        // Nonblocking: the reaper thread owns child cleanup after this returns.
        let _ = self.request_stop();
    }
}

#[derive(Default)]
struct StopSignal {
    done: Mutex<bool>,
    ready: Condvar,
}

impl StopSignal {
    fn mark_done(&self) {
        let mut done = self.done.lock().unwrap();
        *done = true;
        self.ready.notify_all();
    }

    fn is_done(&self) -> bool {
        *self.done.lock().unwrap()
    }

    fn wait(&self, timeout: Duration) -> bool {
        let done = self.done.lock().unwrap();
        let (done, _) = self
            .ready
            .wait_timeout_while(done, timeout, |done| !*done)
            .unwrap();
        *done
    }
}

fn kill_and_reap(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn reap(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => thread::sleep(REAPER_POLL),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}
