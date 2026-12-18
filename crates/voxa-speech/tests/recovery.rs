#![cfg(unix)]
//! Exercise retained-audio recovery and cancellation against the real mock
//! worker process controlled by `WorkerSupervisor`. No microphone, model files
//! or network access are involved.

use std::{
    collections::HashMap,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use voxa_core::{
    AppCommand, AppEvent, AppState, AttemptEvent, AttemptFailure, AttemptId, AttemptRequest,
    BackendError, CommandOutcome, ModelSelection, RecordingState, RecoveryOutcome,
    RecoveryWorkflow, RetainError, RetainedAudio, RetryPolicy, SessionId, TranscriptionBackend,
    lifecycle::Service,
};
use voxa_speech_client::{ClientError, WorkerSupervisor};
use voxa_speech_protocol::{Event, ModelSpec, RecognitionOptions};

const LIMIT: Duration = Duration::from_secs(5);

fn worker_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_voxa-speech"))
}

fn timeout() -> ! {
    eprintln!("recovery integration test timed out");
    std::process::exit(2);
}

fn alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_dead(pid: u32) {
    let deadline = Instant::now() + LIMIT;
    while alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive(pid), "child {pid} was not reaped");
}

fn wait_for<F: Fn() -> bool>(condition: F) -> bool {
    let deadline = Instant::now() + LIMIT;
    while !condition() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    condition()
}

fn kill_worker(pid: u32) {
    let status = Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

#[derive(Default)]
struct RetentionState {
    sessions: HashMap<SessionId, Vec<i16>>,
    cleared: Vec<SessionId>,
}

#[derive(Clone, Default)]
struct TestRetention {
    inner: Arc<Mutex<RetentionState>>,
}

impl TestRetention {
    fn samples(&self, session: SessionId) -> Vec<i16> {
        self.inner
            .lock()
            .unwrap()
            .sessions
            .get(&session)
            .cloned()
            .unwrap_or_default()
    }

    fn was_cleared(&self, session: SessionId) -> bool {
        self.inner.lock().unwrap().cleared.contains(&session)
    }
}

impl RetainedAudio for TestRetention {
    fn append(&mut self, session: SessionId, samples: &[i16]) -> Result<(), RetainError> {
        self.inner
            .lock()
            .unwrap()
            .sessions
            .entry(session)
            .or_default()
            .extend_from_slice(samples);
        Ok(())
    }

    fn replay(
        &mut self,
        session: SessionId,
        consumer: &mut dyn FnMut(&[i16]),
    ) -> Result<(), RetainError> {
        let samples = self
            .inner
            .lock()
            .unwrap()
            .sessions
            .get(&session)
            .cloned()
            .ok_or(RetainError::Missing)?;
        for chunk in samples.chunks(320) {
            consumer(chunk);
        }
        Ok(())
    }

    fn clear(&mut self, session: SessionId) {
        let mut state = self.inner.lock().unwrap();
        state.sessions.remove(&session);
        state.cleared.push(session);
    }
}

struct SupervisedBackend<'a> {
    supervisor: &'a WorkerSupervisor,
    sessions: HashMap<AttemptId, SpeechAudioSession>,
    sent: HashMap<AttemptId, Vec<i16>>,
    request_ids: HashMap<AttemptId, u64>,
    cancelled: Vec<SessionId>,
}

type SpeechAudioSession = voxa_speech_client::AudioSession;

impl<'a> SupervisedBackend<'a> {
    fn new(supervisor: &'a WorkerSupervisor) -> Self {
        Self {
            supervisor,
            sessions: HashMap::new(),
            sent: HashMap::new(),
            request_ids: HashMap::new(),
            cancelled: Vec::new(),
        }
    }

    fn request_id(&self, attempt: AttemptId) -> Option<u64> {
        self.request_ids.get(&attempt).copied()
    }

    fn sent_samples(&self, attempt: AttemptId) -> usize {
        self.sent.get(&attempt).map_or(0, Vec::len)
    }

    fn attempt_count(&self) -> usize {
        self.request_ids.len()
    }

    fn wait_terminal(&mut self, attempt: AttemptId) -> Result<Event, ClientError> {
        let Some(audio) = self.sessions.remove(&attempt) else {
            return Err(ClientError::RequestFinished);
        };
        audio.wait_terminal_timeout(LIMIT)
    }
}

fn map_client_error(error: ClientError) -> BackendError {
    match error {
        ClientError::Disconnected
        | ClientError::WorkerShutdown { .. }
        | ClientError::Transport(_) => BackendError::Disconnected,
        ClientError::Timeout => BackendError::Timeout,
        _ => BackendError::Rejected,
    }
}

impl TranscriptionBackend for SupervisedBackend<'_> {
    fn begin_attempt(&mut self, request: AttemptRequest) -> Result<(), BackendError> {
        let model = match request.model {
            ModelSelection::ParakeetUnifiedEnglish => ModelSpec::ParakeetUnifiedEnglish,
            ModelSelection::WhisperBase => ModelSpec::WhisperBase,
            ModelSelection::WhisperSmall => ModelSpec::WhisperSmall,
            ModelSelection::Custom => return Err(BackendError::Rejected),
        };
        let client = self.supervisor.client().ok_or(BackendError::Unavailable)?;
        let options = RecognitionOptions {
            live_preview: request.live_preview,
            ..RecognitionOptions::default()
        };
        let mut audio = client
            .begin_audio(model, request.session.get(), options)
            .map_err(map_client_error)?;
        audio
            .wait_accepted_timeout(LIMIT)
            .map_err(map_client_error)?;
        self.request_ids
            .insert(request.attempt, audio.request_id().get());
        self.sent.entry(request.attempt).or_default();
        self.sessions.insert(request.attempt, audio);
        Ok(())
    }

    fn send_audio(&mut self, attempt: AttemptId, samples: &[i16]) -> Result<(), BackendError> {
        let result = match self.sessions.get_mut(&attempt) {
            Some(audio) => audio.send_audio(samples),
            None => return Err(BackendError::Rejected),
        };
        match result {
            Ok(_) => {
                self.sent
                    .entry(attempt)
                    .or_default()
                    .extend_from_slice(samples);
                Ok(())
            }
            Err(error) => {
                self.sessions.remove(&attempt);
                Err(map_client_error(error))
            }
        }
    }

    fn end_audio(&mut self, attempt: AttemptId) -> Result<(), BackendError> {
        let result = match self.sessions.get_mut(&attempt) {
            Some(audio) => audio.end_audio(),
            None => return Err(BackendError::Rejected),
        };
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.sessions.remove(&attempt);
                Err(map_client_error(error))
            }
        }
    }

    fn cancel_session(&mut self, session: SessionId) {
        self.cancelled.push(session);
        let attempts: Vec<AttemptId> = self
            .sessions
            .iter()
            .filter(|(_, audio)| audio.session_id() == session.get())
            .map(|(attempt, _)| *attempt)
            .collect();
        for attempt in attempts {
            if let Some(mut audio) = self.sessions.remove(&attempt) {
                let _ = audio.cancel();
            }
        }
        if let Some(client) = self.supervisor.client() {
            let _ = client.cancel_session(session.get());
        }
    }
}

fn crash_restart_supervisor(backoff: Duration) -> WorkerSupervisor {
    WorkerSupervisor::new(worker_command())
        .with_max_restarts(2)
        .with_restart_backoff(backoff, backoff.max(Duration::from_millis(20)))
        .with_health_interval(Duration::from_millis(20))
        .with_health_timeout(Duration::from_millis(200))
}

fn start_session(
    workflow: &mut RecoveryWorkflow<TestRetention>,
    state: &mut AppState,
    backend: &mut SupervisedBackend<'_>,
) -> SessionId {
    let CommandOutcome::RecordingStarted(session) = workflow
        .apply_command(state, AppCommand::StartRecording, backend)
        .unwrap()
    else {
        panic!("expected a recording session");
    };
    assert_eq!(
        workflow.accept_event(state, AppEvent::RecordingStarted(session), backend),
        RecoveryOutcome::Accepted
    );
    session
}

fn start_attempt(
    workflow: &mut RecoveryWorkflow<TestRetention>,
    state: &mut AppState,
    backend: &mut SupervisedBackend<'_>,
    session: SessionId,
) -> AttemptId {
    match workflow.start_attempt(state, session, backend) {
        RecoveryOutcome::AttemptStarted {
            session: started,
            attempt,
            retry: false,
            ..
        } if started == session => attempt,
        other => panic!("expected initial attempt, got {other:?}"),
    }
}

#[test]
fn worker_crash_mid_session_replays_retained_audio_and_delivers_once() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(20));
        timeout();
    });
    let mut supervisor = crash_restart_supervisor(Duration::from_millis(10));
    supervisor.start().unwrap();
    let first_pid = supervisor.child_id().unwrap();
    let ready = supervisor
        .client()
        .unwrap()
        .load_model(ModelSpec::ParakeetUnifiedEnglish, None)
        .unwrap()
        .wait_timeout(LIMIT)
        .unwrap();
    assert!(matches!(ready, Event::ModelReady { .. }));

    let retention = TestRetention::default();
    let mut workflow = RecoveryWorkflow::new(retention.clone(), RetryPolicy::new(2));
    let mut state = AppState::default();
    let mut backend = SupervisedBackend::new(&supervisor);
    workflow
        .apply_command(
            &mut state,
            AppCommand::SetLiveTranscription(true),
            &mut backend,
        )
        .unwrap();
    let session = start_session(&mut workflow, &mut state, &mut backend);
    let first = start_attempt(&mut workflow, &mut state, &mut backend, session);
    let first_request = backend.request_id(first).unwrap();
    assert_eq!(
        workflow.append_audio(&mut state, session, &[0; 160], &mut backend),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        workflow.append_audio(&mut state, session, &[1; 160], &mut backend),
        RecoveryOutcome::Accepted
    );
    assert_eq!(backend.sent_samples(first), 320);
    assert_eq!(retention.samples(session).len(), 320);

    // Terminate the worker while the stream is still open.
    kill_worker(first_pid);
    wait_dead(first_pid);
    assert_eq!(
        backend.wait_terminal(first).unwrap_err(),
        ClientError::Disconnected
    );
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Failed {
                attempt: first,
                session,
                failure: AttemptFailure::Disconnected,
            },
            &mut backend,
        ),
        RecoveryOutcome::RetryPending {
            session,
            failure: AttemptFailure::Disconnected,
            retries_remaining: 2,
        }
    );

    // Audio captured while the worker is down is retained for replay.
    assert_eq!(
        workflow.append_audio(&mut state, session, &[2; 160], &mut backend),
        RecoveryOutcome::Accepted
    );
    assert_eq!(retention.samples(session).len(), 480);

    assert!(wait_for(|| {
        supervisor.is_ready()
            && supervisor.child_id().is_some_and(|pid| pid != first_pid)
            && supervisor.loaded_model() == Some(ModelSpec::ParakeetUnifiedEnglish)
    }));
    let replacement_pid = supervisor.child_id().unwrap();
    let second = match workflow.worker_ready(&mut state, &mut backend) {
        RecoveryOutcome::AttemptStarted {
            session: started,
            attempt,
            retry: true,
            retries_used: 1,
            retries_remaining: 1,
        } => {
            assert_eq!(started, session);
            attempt
        }
        other => panic!("expected retry attempt, got {other:?}"),
    };
    assert!(second > first);
    let second_request = backend.request_id(second).unwrap();
    assert!(second_request > first_request);
    assert_eq!(backend.sent_samples(second), 480);

    // New audio after replay continues lively on the same retry attempt.
    assert_eq!(
        workflow.append_audio(&mut state, session, &[3; 160], &mut backend),
        RecoveryOutcome::Accepted
    );
    assert_eq!(retention.samples(session).len(), 640);
    workflow
        .apply_command(&mut state, AppCommand::StopRecording(session), &mut backend)
        .unwrap();
    assert_eq!(
        workflow.accept_event(
            &mut state,
            AppEvent::CaptureFinalized(session),
            &mut backend
        ),
        RecoveryOutcome::Accepted
    );
    let Event::Final { text, .. } = backend.wait_terminal(second).unwrap() else {
        panic!("expected final result from the replacement worker");
    };
    assert_eq!(text, "mock transcript: 640 samples");

    let RecoveryOutcome::Deliver(pending) = workflow.accept_attempt_event(
        &mut state,
        AttemptEvent::Final {
            attempt: second,
            session,
            text: text.clone(),
        },
        &mut backend,
    ) else {
        panic!("expected one delivery");
    };
    assert_eq!(pending.text(), text);
    assert!(retention.samples(session).is_empty());
    assert!(retention.was_cleared(session));

    // Late and duplicate results cannot deliver or retry again.
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Final {
                attempt: second,
                session,
                text: "duplicate".into(),
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Final {
                attempt: first,
                session,
                text: "late old attempt".into(),
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Failed {
                attempt: first,
                session,
                failure: AttemptFailure::Disconnected,
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        workflow.worker_ready(&mut state, &mut backend),
        RecoveryOutcome::Idle
    );
    assert_eq!(backend.attempt_count(), 2);
    assert!(workflow.confirm_delivery(&mut state, session));
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Final {
                attempt: second,
                session,
                text: "after delivery".into(),
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert!(workflow.pending_delivery().is_none());

    drop(backend);
    let done = supervisor.request_stop().unwrap();
    assert!(done.recv_timeout(LIMIT).is_ok());
    wait_dead(replacement_pid);
    assert!(!alive(first_pid));
}

#[test]
fn cancellation_during_restart_clears_retry_data_and_discards_late_result() {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(20));
        timeout();
    });
    let mut supervisor = crash_restart_supervisor(Duration::from_millis(150));
    supervisor.start().unwrap();
    let first_pid = supervisor.child_id().unwrap();
    let ready = supervisor
        .client()
        .unwrap()
        .load_model(ModelSpec::ParakeetUnifiedEnglish, None)
        .unwrap()
        .wait_timeout(LIMIT)
        .unwrap();
    assert!(matches!(ready, Event::ModelReady { .. }));

    let retention = TestRetention::default();
    let mut workflow = RecoveryWorkflow::new(retention.clone(), RetryPolicy::new(2));
    let mut state = AppState::default();
    let mut backend = SupervisedBackend::new(&supervisor);
    workflow
        .apply_command(
            &mut state,
            AppCommand::SetLiveTranscription(true),
            &mut backend,
        )
        .unwrap();
    let session = start_session(&mut workflow, &mut state, &mut backend);
    let first = start_attempt(&mut workflow, &mut state, &mut backend, session);
    let first_request = backend.request_id(first).unwrap();
    assert_eq!(
        workflow.append_audio(&mut state, session, &[0; 160], &mut backend),
        RecoveryOutcome::Accepted
    );

    kill_worker(first_pid);
    wait_dead(first_pid);
    assert_eq!(
        backend.wait_terminal(first).unwrap_err(),
        ClientError::Disconnected
    );
    assert!(matches!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Failed {
                attempt: first,
                session,
                failure: AttemptFailure::Disconnected,
            },
            &mut backend,
        ),
        RecoveryOutcome::RetryPending { .. }
    ));
    assert!(wait_for(|| {
        supervisor.status().state == voxa_speech_client::SupervisorState::Recovering
    }));

    // Cancel while the supervisor is restarting the worker.
    assert_eq!(
        workflow
            .apply_command(
                &mut state,
                AppCommand::CancelRecording(session),
                &mut backend,
            )
            .unwrap(),
        CommandOutcome::Cancelled(session)
    );
    assert!(retention.samples(session).is_empty());
    assert!(retention.was_cleared(session));
    assert!(backend.cancelled.contains(&session));
    let status = workflow.status();
    assert_eq!(status.active_session, None);
    assert!(!status.awaiting_retry);

    assert!(wait_for(|| {
        supervisor.is_ready()
            && supervisor.child_id().is_some_and(|pid| pid != first_pid)
            && supervisor.loaded_model() == Some(ModelSpec::ParakeetUnifiedEnglish)
    }));
    let replacement_pid = supervisor.child_id().unwrap();

    // A ready worker or late response cannot revive the cancelled session.
    assert_eq!(
        workflow.worker_ready(&mut state, &mut backend),
        RecoveryOutcome::Idle
    );
    assert_eq!(backend.attempt_count(), 1);
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Final {
                attempt: first,
                session,
                text: "late final for cancelled session".into(),
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Failed {
                attempt: first,
                session,
                failure: AttemptFailure::Disconnected,
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert!(workflow.pending_delivery().is_none());
    assert_eq!(state.recording(), RecordingState::Idle);

    // The replacement worker serves a new session with fresh IDs.
    let next = start_session(&mut workflow, &mut state, &mut backend);
    assert!(next > session);
    let second = start_attempt(&mut workflow, &mut state, &mut backend, next);
    assert!(second > first);
    let second_request = backend.request_id(second).unwrap();
    assert!(second_request > first_request);
    assert_eq!(
        workflow.append_audio(&mut state, next, &[1; 320], &mut backend),
        RecoveryOutcome::Accepted
    );
    workflow
        .apply_command(&mut state, AppCommand::StopRecording(next), &mut backend)
        .unwrap();
    assert_eq!(
        workflow.accept_event(&mut state, AppEvent::CaptureFinalized(next), &mut backend),
        RecoveryOutcome::Accepted
    );
    let Event::Final { text, .. } = backend.wait_terminal(second).unwrap() else {
        panic!("expected final result for the new session");
    };
    assert_eq!(text, "mock transcript: 320 samples");
    let RecoveryOutcome::Deliver(pending) = workflow.accept_attempt_event(
        &mut state,
        AttemptEvent::Final {
            attempt: second,
            session: next,
            text,
        },
        &mut backend,
    ) else {
        panic!("expected delivery for the new session");
    };
    assert_eq!(pending.text(), "mock transcript: 320 samples");
    assert!(retention.samples(next).is_empty());
    assert!(workflow.confirm_delivery(&mut state, next));
    assert_eq!(state.recording(), RecordingState::Idle);

    // Cancelling a live attempt also cleans retained audio and discards late
    // results.
    let active = start_session(&mut workflow, &mut state, &mut backend);
    let active_attempt = start_attempt(&mut workflow, &mut state, &mut backend, active);
    assert_eq!(
        workflow.append_audio(&mut state, active, &[2; 160], &mut backend),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        workflow
            .apply_command(
                &mut state,
                AppCommand::CancelRecording(active),
                &mut backend,
            )
            .unwrap(),
        CommandOutcome::Cancelled(active)
    );
    assert!(retention.samples(active).is_empty());
    assert!(backend.cancelled.contains(&active));
    assert_eq!(
        workflow.accept_attempt_event(
            &mut state,
            AttemptEvent::Final {
                attempt: active_attempt,
                session: active,
                text: "late active final".into(),
            },
            &mut backend,
        ),
        RecoveryOutcome::Rejected
    );
    assert!(workflow.pending_delivery().is_none());

    drop(backend);
    let done = supervisor.request_stop().unwrap();
    assert!(done.recv_timeout(LIMIT).is_ok());
    wait_dead(replacement_pid);
    assert!(!alive(first_pid));
}
