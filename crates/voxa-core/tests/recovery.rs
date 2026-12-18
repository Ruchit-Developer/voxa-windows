use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use voxa_core::{
    AppCommand, AppError, AppEvent, AppState, AttemptEvent, AttemptFailure, AttemptId,
    AttemptRequest, BackendError, CommandOutcome, RecoveryOutcome, RecoveryWorkflow, RetainError,
    RetainedAudio, RetryPolicy, SessionId, TranscriptionBackend,
};

#[derive(Default)]
struct RetentionState {
    sessions: HashMap<SessionId, Vec<i16>>,
    cleared: HashMap<SessionId, usize>,
    replay_calls: usize,
    fail_append: bool,
    fail_replay: bool,
}

#[derive(Clone, Default)]
struct FakeRetention {
    inner: Arc<Mutex<RetentionState>>,
}

impl FakeRetention {
    fn samples(&self, session: SessionId) -> Vec<i16> {
        self.inner
            .lock()
            .unwrap()
            .sessions
            .get(&session)
            .cloned()
            .unwrap_or_default()
    }

    fn clear_count(&self, session: SessionId) -> usize {
        self.inner
            .lock()
            .unwrap()
            .cleared
            .get(&session)
            .copied()
            .unwrap_or(0)
    }

    fn set_fail_append(&self, fail: bool) {
        self.inner.lock().unwrap().fail_append = fail;
    }

    fn set_fail_replay(&self, fail: bool) {
        self.inner.lock().unwrap().fail_replay = fail;
    }

    fn replay_calls(&self) -> usize {
        self.inner.lock().unwrap().replay_calls
    }
}

impl RetainedAudio for FakeRetention {
    fn append(&mut self, session: SessionId, samples: &[i16]) -> Result<(), RetainError> {
        let mut state = self.inner.lock().unwrap();
        if state.fail_append {
            return Err(RetainError::Unavailable);
        }
        state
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
        let samples = {
            let mut state = self.inner.lock().unwrap();
            if state.fail_replay {
                return Err(RetainError::Io);
            }
            let samples = state
                .sessions
                .get(&session)
                .cloned()
                .ok_or(RetainError::Missing)?;
            state.replay_calls += 1;
            samples
        };
        // Exercise bounded replay chunks rather than one monolithic buffer.
        for chunk in samples.chunks(3) {
            consumer(chunk);
        }
        Ok(())
    }

    fn clear(&mut self, session: SessionId) {
        let mut state = self.inner.lock().unwrap();
        state.sessions.remove(&session);
        *state.cleared.entry(session).or_default() += 1;
    }
}

#[derive(Default)]
struct FakeBackend {
    started: Vec<AttemptRequest>,
    chunks: HashMap<AttemptId, Vec<i16>>,
    ended: Vec<AttemptId>,
    cancelled: Vec<SessionId>,
    fail_begin: bool,
    fail_send: bool,
}

impl FakeBackend {
    fn samples(&self, attempt: AttemptId) -> &[i16] {
        self.chunks.get(&attempt).map_or(&[], Vec::as_slice)
    }
}

impl TranscriptionBackend for FakeBackend {
    fn begin_attempt(&mut self, request: AttemptRequest) -> Result<(), BackendError> {
        if self.fail_begin {
            return Err(BackendError::Unavailable);
        }
        self.started.push(request);
        self.chunks.entry(request.attempt).or_default();
        Ok(())
    }

    fn send_audio(&mut self, attempt: AttemptId, samples: &[i16]) -> Result<(), BackendError> {
        if self.fail_send {
            return Err(BackendError::Disconnected);
        }
        self.chunks
            .entry(attempt)
            .or_default()
            .extend_from_slice(samples);
        Ok(())
    }

    fn end_audio(&mut self, attempt: AttemptId) -> Result<(), BackendError> {
        self.ended.push(attempt);
        Ok(())
    }

    fn cancel_session(&mut self, session: SessionId) {
        self.cancelled.push(session);
    }
}

struct Harness {
    state: AppState,
    retention: FakeRetention,
    workflow: RecoveryWorkflow<FakeRetention>,
    backend: FakeBackend,
}

impl Harness {
    fn new(max_retries: u32) -> Self {
        let retention = FakeRetention::default();
        let mut state = AppState::default();
        let mut backend = FakeBackend::default();
        let mut workflow = RecoveryWorkflow::new(retention.clone(), RetryPolicy::new(max_retries));
        workflow
            .apply_command(
                &mut state,
                AppCommand::SetLiveTranscription(true),
                &mut backend,
            )
            .unwrap();
        Self {
            state,
            retention,
            workflow,
            backend,
        }
    }

    fn start(&mut self) -> SessionId {
        let CommandOutcome::RecordingStarted(session) = self
            .workflow
            .apply_command(
                &mut self.state,
                AppCommand::StartRecording,
                &mut self.backend,
            )
            .unwrap()
        else {
            panic!("expected a recording session");
        };
        assert_eq!(
            self.event(AppEvent::RecordingStarted(session)),
            RecoveryOutcome::Accepted
        );
        session
    }

    fn event(&mut self, event: AppEvent) -> RecoveryOutcome {
        self.workflow
            .accept_event(&mut self.state, event, &mut self.backend)
    }

    fn attempt_event(&mut self, event: AttemptEvent) -> RecoveryOutcome {
        self.workflow
            .accept_attempt_event(&mut self.state, event, &mut self.backend)
    }

    fn start_attempt(&mut self, session: SessionId) -> AttemptId {
        match self
            .workflow
            .start_attempt(&mut self.state, session, &mut self.backend)
        {
            RecoveryOutcome::AttemptStarted {
                session: started,
                attempt,
                retry: false,
                ..
            } if started == session => attempt,
            other => panic!("expected initial attempt, got {other:?}"),
        }
    }

    fn append(&mut self, session: SessionId, samples: &[i16]) -> RecoveryOutcome {
        self.workflow
            .append_audio(&mut self.state, session, samples, &mut self.backend)
    }

    fn fail(
        &mut self,
        attempt: AttemptId,
        session: SessionId,
        failure: AttemptFailure,
    ) -> RecoveryOutcome {
        self.attempt_event(AttemptEvent::Failed {
            attempt,
            session,
            failure,
        })
    }

    fn final_event(
        &mut self,
        attempt: AttemptId,
        session: SessionId,
        text: &str,
    ) -> RecoveryOutcome {
        self.attempt_event(AttemptEvent::Final {
            attempt,
            session,
            text: text.to_owned(),
        })
    }

    fn partial(
        &mut self,
        attempt: AttemptId,
        session: SessionId,
        sequence: u64,
        text: &str,
    ) -> RecoveryOutcome {
        self.attempt_event(AttemptEvent::Partial {
            attempt,
            session,
            sequence,
            text: text.to_owned(),
        })
    }

    fn stop_and_finalize(&mut self, session: SessionId) {
        self.workflow
            .apply_command(
                &mut self.state,
                AppCommand::StopRecording(session),
                &mut self.backend,
            )
            .unwrap();
        assert_eq!(
            self.event(AppEvent::CaptureFinalized(session)),
            RecoveryOutcome::Accepted
        );
    }

    fn cancel(&mut self, session: SessionId) {
        assert_eq!(
            self.workflow
                .apply_command(
                    &mut self.state,
                    AppCommand::CancelRecording(session),
                    &mut self.backend,
                )
                .unwrap(),
            CommandOutcome::Cancelled(session)
        );
    }

    fn worker_ready(&mut self) -> RecoveryOutcome {
        self.workflow
            .worker_ready(&mut self.state, &mut self.backend)
    }

    fn confirm(&mut self, session: SessionId) -> bool {
        self.workflow.confirm_delivery(&mut self.state, session)
    }
}

fn samples(value: i16, count: usize) -> Vec<i16> {
    vec![value; count]
}

#[test]
fn failed_attempt_replays_retained_audio_and_delivers_once() {
    let mut harness = Harness::new(2);
    let session = harness.start();
    let first = harness.start_attempt(session);
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        harness.append(session, &samples(2, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(harness.backend.samples(first).len(), 320);

    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending {
            session,
            failure: AttemptFailure::Disconnected,
            retries_remaining: 2,
        }
    );
    let status = harness.workflow.status();
    assert!(status.awaiting_retry);
    assert_eq!(status.current_attempt, None);
    assert_eq!(status.retries_used, 0);
    assert_eq!(status.last_failure, Some(AttemptFailure::Disconnected));
    assert_eq!(harness.retention.samples(session).len(), 320);

    // Audio captured while the worker is down is retained and replayed later.
    assert_eq!(
        harness.append(session, &samples(3, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(harness.backend.samples(first).len(), 320);
    assert_eq!(harness.retention.samples(session).len(), 480);

    let retry = match harness.worker_ready() {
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
    assert!(retry > first);
    assert_eq!(harness.backend.started.len(), 2);
    assert_eq!(harness.backend.started[1].attempt, retry);
    assert_eq!(harness.backend.samples(retry).len(), 480);
    assert_eq!(harness.workflow.status().current_attempt, Some(retry));
    assert!(!harness.workflow.status().awaiting_retry);

    // A late failure from the abandoned attempt cannot kill the retry.
    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.workflow.status().current_attempt, Some(retry));

    assert_eq!(
        harness.append(session, &samples(4, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(harness.backend.samples(retry).len(), 640);
    harness.stop_and_finalize(session);
    assert_eq!(harness.backend.ended, vec![retry]);

    assert_eq!(
        harness.final_event(first, session, "stale final"),
        RecoveryOutcome::Rejected
    );
    let RecoveryOutcome::Deliver(pending) = harness.final_event(retry, session, "final text")
    else {
        panic!("expected one delivery");
    };
    assert_eq!(pending.text(), "final text");
    assert!(harness.retention.samples(session).is_empty());
    assert!(harness.workflow.status().final_accepted);

    // Duplicate and late results after the accepted final never deliver again.
    assert_eq!(
        harness.final_event(retry, session, "duplicate final"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        harness.fail(retry, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.worker_ready(), RecoveryOutcome::Idle);
    assert_eq!(harness.backend.started.len(), 2);
    assert_eq!(
        harness.workflow.pending_delivery().map(|p| p.text()),
        Some("final text")
    );
    assert!(harness.workflow.diagnostics().duplicate_finals >= 1);

    assert!(harness.confirm(session));
    assert!(!harness.confirm(session));
    assert_eq!(
        harness.final_event(retry, session, "late final"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.state.error(), None);
}

#[test]
fn cancellation_clears_retained_audio_and_blocks_late_results_or_restart() {
    let mut harness = Harness::new(1);
    let session = harness.start();
    let first = harness.start_attempt(session);
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending {
            session,
            failure: AttemptFailure::Disconnected,
            retries_remaining: 1,
        }
    );

    // Cancelling while waiting for restart removes retry data and abandons the
    // session's pending retry.
    harness.cancel(session);
    assert!(harness.retention.samples(session).is_empty());
    assert!(harness.retention.clear_count(session) >= 1);
    assert!(harness.backend.cancelled.contains(&session));
    assert_eq!(harness.workflow.status().active_session, None);
    assert!(!harness.workflow.status().awaiting_retry);

    // A worker restart and late attempt results cannot revive the session.
    assert_eq!(harness.worker_ready(), RecoveryOutcome::Idle);
    assert_eq!(harness.backend.started.len(), 1);
    assert_eq!(
        harness.final_event(first, session, "late final"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        harness.partial(first, session, 1, "late preview"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.state.recording(), voxa_core::RecordingState::Idle);
    assert!(harness.workflow.pending_delivery().is_none());

    // A new session works with fresh session and attempt IDs.
    let next = harness.start();
    assert!(next > session);
    let next_attempt = harness.start_attempt(next);
    assert!(next_attempt > first);
    assert_eq!(
        harness.append(next, &samples(2, 320)),
        RecoveryOutcome::Accepted
    );
    harness.stop_and_finalize(next);
    let RecoveryOutcome::Deliver(pending) = harness.final_event(next_attempt, next, "next final")
    else {
        panic!("expected delivery for the new session");
    };
    assert_eq!(pending.text(), "next final");
    assert!(harness.confirm(next));

    // Cancelling during a live retry clears retained audio and rejects finals.
    let retrying = harness.start();
    let initial = harness.start_attempt(retrying);
    assert_eq!(
        harness.append(retrying, &samples(3, 160)),
        RecoveryOutcome::Accepted
    );
    assert!(matches!(
        harness.fail(initial, retrying, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending { .. }
    ));
    let second = match harness.worker_ready() {
        RecoveryOutcome::AttemptStarted {
            attempt,
            retry: true,
            ..
        } => attempt,
        other => panic!("expected retry, got {other:?}"),
    };
    assert!(second > next_attempt);
    assert_eq!(
        harness.append(retrying, &samples(4, 160)),
        RecoveryOutcome::Accepted
    );
    harness.cancel(retrying);
    assert!(harness.retention.samples(retrying).is_empty());
    assert_eq!(
        harness.final_event(second, retrying, "late retry final"),
        RecoveryOutcome::Rejected
    );

    // Cancelling an active first attempt also clears retry data and late
    // results.
    let active = harness.start();
    let active_attempt = harness.start_attempt(active);
    assert_eq!(
        harness.append(active, &samples(5, 160)),
        RecoveryOutcome::Accepted
    );
    harness.cancel(active);
    assert!(harness.retention.samples(active).is_empty());
    assert_eq!(
        harness.final_event(active_attempt, active, "late active final"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.state.recording(), voxa_core::RecordingState::Idle);
}

#[test]
fn retry_budget_exhaustion_fails_safely_and_launch_failures_are_bounded() {
    let mut harness = Harness::new(1);
    let session = harness.start();
    let first = harness.start_attempt(session);
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    assert!(matches!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending {
            retries_remaining: 1,
            ..
        }
    ));
    let second = match harness.worker_ready() {
        RecoveryOutcome::AttemptStarted {
            attempt,
            retry: true,
            retries_used: 1,
            retries_remaining: 0,
            ..
        } => attempt,
        other => panic!("expected retry, got {other:?}"),
    };
    assert_eq!(
        harness.fail(second, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Failed {
            session,
            error: AppError::WorkerUnavailable,
        }
    );
    assert_eq!(harness.state.recording(), voxa_core::RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::WorkerUnavailable));
    assert!(harness.retention.samples(session).is_empty());
    assert!(harness.backend.cancelled.contains(&session));
    assert!(harness.workflow.status().active_session.is_none());
    assert_eq!(harness.worker_ready(), RecoveryOutcome::Idle);
    assert_eq!(harness.backend.started.len(), 2);
    assert_eq!(
        harness.final_event(second, session, "late final"),
        RecoveryOutcome::Rejected
    );

    // A backend that cannot start a replacement consumes the retry budget
    // instead of retrying forever.
    let next = harness.start();
    let next_attempt = harness.start_attempt(next);
    assert_eq!(
        harness.append(next, &samples(2, 160)),
        RecoveryOutcome::Accepted
    );
    assert!(matches!(
        harness.fail(next_attempt, next, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending { .. }
    ));
    harness.backend.fail_begin = true;
    assert_eq!(
        harness.worker_ready(),
        RecoveryOutcome::Failed {
            session: next,
            error: AppError::WorkerUnavailable,
        }
    );
    assert_eq!(harness.state.recording(), voxa_core::RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::WorkerUnavailable));
    assert!(harness.retention.samples(next).is_empty());
    assert_eq!(harness.backend.started.len(), 3);
    assert_eq!(harness.worker_ready(), RecoveryOutcome::Idle);
}

#[test]
fn no_retry_after_final_accepted_or_delivered_and_early_final_is_rejected() {
    let mut harness = Harness::new(2);
    let session = harness.start();
    let first = harness.start_attempt(session);
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    harness.stop_and_finalize(session);
    let RecoveryOutcome::Deliver(pending) = harness.final_event(first, session, "exact final")
    else {
        panic!("expected delivery");
    };
    assert_eq!(pending.text(), "exact final");
    assert!(harness.retention.samples(session).is_empty());

    // Awaiting confirm, a failure or worker restart cannot start a retry.
    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.worker_ready(), RecoveryOutcome::Idle);
    assert_eq!(harness.backend.started.len(), 1);
    assert_eq!(
        harness.workflow.pending_delivery().map(|p| p.text()),
        Some("exact final")
    );
    assert_eq!(
        harness.final_event(first, session, "duplicate"),
        RecoveryOutcome::Rejected
    );
    assert!(harness.confirm(session));
    assert_eq!(
        harness.final_event(first, session, "after delivery"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.backend.started.len(), 1);

    // A final cannot complete before explicit capture finalization.
    let early = harness.start();
    let early_attempt = harness.start_attempt(early);
    assert_eq!(
        harness.append(early, &samples(2, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        harness.final_event(early_attempt, early, "too early"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        harness.state.recording(),
        voxa_core::RecordingState::Recording { session: early }
    );
    assert_eq!(harness.retention.samples(early).len(), 160);
    assert!(harness.workflow.pending_delivery().is_none());
    harness.stop_and_finalize(early);
    let RecoveryOutcome::Deliver(pending) =
        harness.final_event(early_attempt, early, "accepted final")
    else {
        panic!("expected delivery after finalization");
    };
    assert_eq!(pending.text(), "accepted final");
    assert!(harness.retention.samples(early).is_empty());
}

#[test]
fn preview_sequences_resume_after_retry_and_stale_previews_are_rejected() {
    let mut harness = Harness::new(2);
    let session = harness.start();
    let first = harness.start_attempt(session);
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        harness.partial(first, session, 1, "hello"),
        RecoveryOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("hello"));
    assert_eq!(
        harness.partial(first, session, 1, "duplicate"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(
        harness.partial(first, session, 2, "hello there"),
        RecoveryOutcome::Preview
    );

    assert!(matches!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending { .. }
    ));
    let second = match harness.worker_ready() {
        RecoveryOutcome::AttemptStarted {
            attempt,
            retry: true,
            ..
        } => attempt,
        other => panic!("expected retry, got {other:?}"),
    };
    assert_eq!(
        harness.partial(first, session, 3, "stale preview"),
        RecoveryOutcome::Rejected
    );
    assert_eq!(harness.workflow.preview().text(), Some("hello there"));

    // The new attempt restarts local preview sequences at one; the workflow
    // maps that to the next session-global preview sequence.
    assert_eq!(
        harness.partial(second, session, 1, "retry preview"),
        RecoveryOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("retry preview"));
    assert_eq!(
        harness.partial(second, session, 2, "retry preview two"),
        RecoveryOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("retry preview two"));

    harness.stop_and_finalize(session);
    assert!(matches!(
        harness.final_event(second, session, "final"),
        RecoveryOutcome::Deliver(_)
    ));
    assert!(harness.workflow.preview().is_empty());
    assert_eq!(harness.backend.ended, vec![second]);
}

#[test]
fn append_failure_expiry_and_send_failure_fail_closed_or_retry_safely() {
    let mut harness = Harness::new(2);
    let session = harness.start();
    let first = harness.start_attempt(session);
    harness.retention.set_fail_append(true);
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    assert!(!harness.workflow.status().retained_audio_available);
    assert_eq!(harness.backend.samples(first).len(), 160);
    assert_eq!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::Failed {
            session,
            error: AppError::WorkerUnavailable,
        }
    );
    assert!(harness.retention.samples(session).is_empty());
    assert_eq!(harness.workflow.diagnostics().retention_failures, 1);

    // Expiring retained data while a retry is pending fails safely.
    harness.retention.set_fail_append(false);
    let retrying = harness.start();
    let attempt = harness.start_attempt(retrying);
    assert_eq!(
        harness.append(retrying, &samples(2, 160)),
        RecoveryOutcome::Accepted
    );
    assert!(matches!(
        harness.fail(attempt, retrying, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending { .. }
    ));
    assert_eq!(
        harness
            .workflow
            .expire_retained(&mut harness.state, retrying, &mut harness.backend),
        RecoveryOutcome::Failed {
            session: retrying,
            error: AppError::WorkerUnavailable,
        }
    );
    assert!(harness.retention.samples(retrying).is_empty());
    assert_eq!(harness.worker_ready(), RecoveryOutcome::Idle);

    // Expiry during a live attempt prevents a future retry but lets the
    // current attempt finish and deliver.
    let live = harness.start();
    let live_attempt = harness.start_attempt(live);
    assert_eq!(
        harness.append(live, &samples(3, 160)),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        harness
            .workflow
            .expire_retained(&mut harness.state, live, &mut harness.backend),
        RecoveryOutcome::Accepted
    );
    assert!(!harness.workflow.status().retained_audio_available);
    harness.stop_and_finalize(live);
    let RecoveryOutcome::Deliver(pending) = harness.final_event(live_attempt, live, "live final")
    else {
        panic!("expected live attempt to finish");
    };
    assert_eq!(pending.text(), "live final");
    assert!(harness.confirm(live));

    // A live send failure invalidates only that attempt and replays all
    // retained PCM, including the chunk whose live send failed.
    let recovered = harness.start();
    let broken = harness.start_attempt(recovered);
    assert_eq!(
        harness.append(recovered, &samples(4, 160)),
        RecoveryOutcome::Accepted
    );
    harness.backend.fail_send = true;
    assert!(matches!(
        harness.append(recovered, &samples(5, 160)),
        RecoveryOutcome::RetryPending { .. }
    ));
    assert_eq!(harness.retention.samples(recovered).len(), 320);
    harness.backend.fail_send = false;
    let replacement = match harness.worker_ready() {
        RecoveryOutcome::AttemptStarted {
            attempt,
            retry: true,
            ..
        } => attempt,
        other => panic!("expected retry, got {other:?}"),
    };
    assert!(replacement > broken);
    assert_eq!(harness.backend.samples(replacement).len(), 320);
    harness.stop_and_finalize(recovered);
    assert!(matches!(
        harness.final_event(replacement, recovered, "recovered final"),
        RecoveryOutcome::Deliver(_)
    ));
    assert!(harness.retention.replay_calls() >= 1);
}

#[test]
fn replay_failure_fails_safely_and_attempt_debug_redacts_text() {
    const SECRET: &str = "SUPER_SECRET_RECOVERY_PHRASE";
    let mut harness = Harness::new(1);
    let session = harness.start();
    let first = harness.start_attempt(session);
    let partial_debug = format!(
        "{:?}",
        AttemptEvent::Partial {
            attempt: first,
            session,
            sequence: 1,
            text: SECRET.to_owned(),
        }
    );
    assert!(partial_debug.contains("<redacted>"));
    assert!(!partial_debug.contains(SECRET));
    let final_debug = format!(
        "{:?}",
        AttemptEvent::Final {
            attempt: first,
            session,
            text: SECRET.to_owned(),
        }
    );
    assert!(final_debug.contains("<redacted>"));
    assert!(!final_debug.contains(SECRET));
    assert_eq!(
        harness.append(session, &samples(1, 160)),
        RecoveryOutcome::Accepted
    );
    assert!(matches!(
        harness.fail(first, session, AttemptFailure::Disconnected),
        RecoveryOutcome::RetryPending { .. }
    ));
    harness.retention.set_fail_replay(true);
    assert_eq!(
        harness.worker_ready(),
        RecoveryOutcome::Failed {
            session,
            error: AppError::WorkerUnavailable,
        }
    );
    assert!(harness.retention.samples(session).is_empty());
    assert_eq!(harness.state.recording(), voxa_core::RecordingState::Idle);

    let next = harness.start();
    let next_attempt = harness.start_attempt(next);
    assert_eq!(
        harness.append(next, &samples(2, 160)),
        RecoveryOutcome::Accepted
    );
    harness.stop_and_finalize(next);
    let RecoveryOutcome::Deliver(pending) = harness.final_event(next_attempt, next, SECRET) else {
        panic!("expected delivery");
    };
    let delivery_debug = format!("{pending:?}");
    assert!(delivery_debug.contains("<redacted>"));
    assert!(!delivery_debug.contains(SECRET));
    let outcome_debug = format!("{:?}", RecoveryOutcome::Deliver(pending.clone()));
    assert!(!outcome_debug.contains(SECRET));
    let workflow_debug = format!("{:?}", harness.workflow);
    assert!(!workflow_debug.contains(SECRET));
    let status_debug = format!("{:?}", harness.workflow.status());
    assert!(!status_debug.contains(SECRET));
    let diagnostics_debug = format!("{:?}", harness.workflow.diagnostics());
    assert!(!diagnostics_debug.contains(SECRET));
}

#[test]
fn protected_destination_suppresses_recovery_previews_and_blocks_delivery() {
    use voxa_core::protection::DestinationState;

    let mut harness = Harness::new(1);
    let session = harness.start();
    assert!(
        harness
            .workflow
            .observe_destination(session, DestinationState::Protected)
    );
    let attempt = harness.start_attempt(session);
    assert_eq!(
        harness.workflow.append_audio(
            &mut harness.state,
            session,
            &[1, 2, 3],
            &mut harness.backend
        ),
        RecoveryOutcome::Accepted
    );
    assert_eq!(
        harness.attempt_event(AttemptEvent::Partial {
            attempt,
            session,
            sequence: 1,
            text: "secret provisional".into(),
        }),
        RecoveryOutcome::Accepted
    );
    assert!(harness.workflow.preview().is_empty());

    harness
        .workflow
        .apply_command(
            &mut harness.state,
            AppCommand::StopRecording(session),
            &mut harness.backend,
        )
        .unwrap();
    assert_eq!(
        harness.event(AppEvent::CaptureFinalized(session)),
        RecoveryOutcome::Accepted
    );
    let RecoveryOutcome::Blocked(blocked) = harness.attempt_event(AttemptEvent::Final {
        attempt,
        session,
        text: "protected final".into(),
    }) else {
        panic!("expected protected delivery to be blocked");
    };
    assert_eq!(
        blocked.fallback(),
        voxa_core::protection::Blocked::ProtectedDestination.fallback()
    );
    assert_eq!(blocked.text(), "protected final");
    assert!(harness.workflow.preview().is_empty());
    assert_eq!(harness.workflow.pending_delivery(), None);
    assert_eq!(harness.retention.samples(session), Vec::<i16>::new());
    assert!(
        !harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
}
