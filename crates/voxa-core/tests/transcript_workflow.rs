use std::{
    future::Future,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
};
use voxa_core::{
    AppCommand, AppError, AppEvent, AppState, CommandOutcome, DeliveryGate, ModelSelection,
    PendingDelivery, Preview, PreviewPublisher, RecordingState, SessionId, TranscriptOutcome,
    TranscriptWorkflow,
};

fn partial(session: SessionId, sequence: u64, text: &str) -> AppEvent {
    AppEvent::Partial {
        session,
        sequence,
        text: text.to_owned(),
    }
}

fn completed(session: SessionId, text: &str) -> AppEvent {
    AppEvent::Completed {
        session,
        text: text.to_owned(),
    }
}

fn next_session(state: &mut AppState) -> SessionId {
    let session = state.begin_recording().unwrap();
    state.cancel_recording(session).unwrap();
    session
}

struct Harness {
    state: AppState,
    workflow: TranscriptWorkflow,
    deliveries: usize,
}

impl Harness {
    fn new(live: bool) -> Self {
        let mut state = AppState::default();
        let mut workflow = TranscriptWorkflow::new();
        workflow
            .apply_command(&mut state, AppCommand::SetLiveTranscription(live))
            .unwrap();
        Self {
            state,
            workflow,
            deliveries: 0,
        }
    }

    fn start(&mut self) -> SessionId {
        let outcome = self
            .workflow
            .apply_command(&mut self.state, AppCommand::StartRecording)
            .unwrap();
        let CommandOutcome::RecordingStarted(session) = outcome else {
            panic!("expected a recording session");
        };
        assert_eq!(
            self.event(AppEvent::RecordingStarted(session)),
            TranscriptOutcome::Accepted
        );
        session
    }

    fn event(&mut self, event: AppEvent) -> TranscriptOutcome {
        let outcome = self.workflow.accept_event(&mut self.state, event);
        if matches!(outcome, TranscriptOutcome::Deliver(_)) {
            self.deliveries += 1;
        }
        outcome
    }

    fn stop_and_finalize(&mut self, session: SessionId) {
        self.workflow
            .apply_command(&mut self.state, AppCommand::StopRecording(session))
            .unwrap();
        assert_eq!(
            self.event(AppEvent::CaptureFinalized(session)),
            TranscriptOutcome::Accepted
        );
        assert_eq!(
            self.state.recording(),
            RecordingState::Inferring { session }
        );
    }

    fn complete(&mut self, session: SessionId, text: &str) -> PendingDelivery {
        match self.event(completed(session, text)) {
            TranscriptOutcome::Deliver(pending) => pending,
            other => panic!("expected one delivery, got {other:?}"),
        }
    }

    fn cancel(&mut self, session: SessionId) {
        self.workflow
            .apply_command(&mut self.state, AppCommand::CancelRecording(session))
            .unwrap();
    }
}

#[test]
fn short_input_shows_provisional_words_and_commits_final_once() {
    let mut harness = Harness::new(true);
    let session = harness.start();
    assert!(harness.workflow.preview().is_empty());

    assert_eq!(
        harness.event(partial(session, 1, "Hi")),
        TranscriptOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("Hi"));
    assert_eq!(harness.workflow.preview().session(), Some(session));
    assert_eq!(harness.workflow.preview().sequence(), Some(1));

    assert_eq!(
        harness.event(partial(session, 2, "Hi there")),
        TranscriptOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("Hi there"));

    harness.stop_and_finalize(session);
    assert_eq!(harness.workflow.preview().text(), Some("Hi there"));

    let pending = harness.complete(session, "Hi there.");
    assert_eq!(pending.session(), session);
    assert_eq!(pending.text(), "Hi there.");
    assert_eq!(harness.deliveries, 1);
    assert_eq!(
        harness.state.recording(),
        RecordingState::Delivering { session }
    );
    // The final clears provisional words immediately.
    assert!(harness.workflow.preview().is_empty());

    // A duplicate final cannot request another delivery or replace the
    // pending transcript.
    assert_eq!(
        harness.event(completed(session, "duplicate final")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 1);
    assert_eq!(
        harness
            .workflow
            .pending_delivery()
            .map(PendingDelivery::text),
        Some("Hi there.")
    );
    assert_eq!(
        harness.state.recording(),
        RecordingState::Delivering { session }
    );

    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert!(harness.workflow.pending_delivery().is_none());
    assert!(
        !harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(
        harness.event(AppEvent::Delivered(session)),
        TranscriptOutcome::Rejected
    );
    assert_eq!(
        harness.event(completed(session, "late final")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 1);
    assert_eq!(harness.state.recording(), RecordingState::Idle);
}

#[test]
fn multilingual_unicode_previews_and_final_text_are_preserved_exactly() {
    let mut harness = Harness::new(true);
    let session = harness.start();

    let previews = [
        "こんにちは",
        "こんにちは、世界",
        "Grüße — café naïve",
        "e\u{301} 👩‍👩‍👧‍👦",
    ];
    for (index, text) in previews.iter().enumerate() {
        let sequence = index as u64 + 1;
        assert_eq!(
            harness.event(partial(session, sequence, text)),
            TranscriptOutcome::Preview
        );
        assert_eq!(harness.workflow.preview().text(), Some(*text));
    }

    let final_text = "こんにちは、世界。Grüße — café naïve e\u{301} 👩‍👩‍👧‍👦\n第二行\tend";
    harness.stop_and_finalize(session);
    let pending = harness.complete(session, final_text);
    assert_eq!(pending.text(), final_text);
    assert_eq!(harness.deliveries, 1);
    assert!(harness.workflow.preview().is_empty());
    assert_eq!(
        harness.event(completed(session, "replace text")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 1);

    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), None);
}

#[test]
fn reordered_duplicate_zero_and_stale_previews_are_ignored() {
    let mut harness = Harness::new(true);
    let session = harness.start();

    assert_eq!(
        harness.event(partial(session, 1, "one")),
        TranscriptOutcome::Preview
    );
    assert_eq!(
        harness.event(partial(session, 3, "three")),
        TranscriptOutcome::Preview
    );
    for event in [
        partial(session, 2, "two late"),
        partial(session, 3, "three duplicate"),
        partial(session, 0, "zero"),
    ] {
        assert_eq!(harness.event(event), TranscriptOutcome::Rejected);
        assert_eq!(harness.workflow.preview().text(), Some("three"));
        assert_eq!(harness.workflow.preview().sequence(), Some(3));
    }
    assert_eq!(
        harness.event(partial(session, 4, "four")),
        TranscriptOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("four"));
    assert_eq!(harness.workflow.preview().sequence(), Some(4));

    harness.stop_and_finalize(session);
    let pending = harness.complete(session, "final");
    assert_eq!(pending.text(), "final");
    assert_eq!(harness.deliveries, 1);
    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );

    let old = session;
    let current = harness.start();
    assert_eq!(
        harness.event(partial(old, 99, "old session")),
        TranscriptOutcome::Rejected
    );
    assert!(harness.workflow.preview().is_empty());
    assert_eq!(
        harness.event(partial(current, 1, "new session")),
        TranscriptOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("new session"));
    assert_eq!(
        harness.event(partial(old, 100, "old session again")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.workflow.preview().text(), Some("new session"));
}

#[test]
fn batch_only_engine_delivers_final_without_any_preview() {
    let mut harness = Harness::new(true);
    harness
        .workflow
        .apply_command(
            &mut harness.state,
            AppCommand::SelectModel(ModelSelection::WhisperBase),
        )
        .unwrap();
    let session = harness.start();
    assert!(harness.workflow.preview().is_empty());

    harness.stop_and_finalize(session);
    let pending = harness.complete(session, "multilingual batch result");
    assert_eq!(pending.text(), "multilingual batch result");
    assert_eq!(harness.deliveries, 1);
    assert!(harness.workflow.preview().is_empty());
    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), None);
}

#[test]
fn duplicate_and_late_finals_are_rejected_so_delivery_happens_once() {
    let mut harness = Harness::new(true);
    let first = harness.start();
    assert_eq!(
        harness.event(partial(first, 1, "first preview")),
        TranscriptOutcome::Preview
    );
    harness.stop_and_finalize(first);

    let pending = harness.complete(first, "first final");
    assert_eq!(pending.text(), "first final");
    assert_eq!(harness.deliveries, 1);
    assert_eq!(
        harness.event(completed(first, "duplicate")),
        TranscriptOutcome::Rejected
    );
    assert!(harness.workflow.confirm_delivery(&mut harness.state, first));
    assert_eq!(
        harness.event(completed(first, "late")),
        TranscriptOutcome::Rejected
    );

    let second = harness.start();
    harness.stop_and_finalize(second);
    assert_eq!(
        harness.event(completed(first, "stale session final")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 1);
    let pending = harness.complete(second, "second final");
    assert_eq!(pending.text(), "second final");
    assert_eq!(harness.deliveries, 2);
    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, second)
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
}

#[test]
fn cancellation_and_failure_before_final_prevent_delivery() {
    let mut harness = Harness::new(true);
    let cancelled = harness.start();
    assert_eq!(
        harness.event(partial(cancelled, 1, "provisional words")),
        TranscriptOutcome::Preview
    );
    harness.cancel(cancelled);
    assert!(harness.workflow.preview().is_empty());
    assert!(harness.workflow.pending_delivery().is_none());
    assert_eq!(
        harness.event(completed(cancelled, "late final")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 0);
    assert_eq!(harness.state.recording(), RecordingState::Idle);

    let failed = harness.start();
    assert_eq!(
        harness.event(partial(failed, 1, "more provisional words")),
        TranscriptOutcome::Preview
    );
    harness.stop_and_finalize(failed);
    assert_eq!(
        harness.event(AppEvent::Failed {
            session: failed,
            error: AppError::TranscriptionFailed,
        }),
        TranscriptOutcome::Accepted
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::TranscriptionFailed));
    assert!(harness.workflow.preview().is_empty());
    assert!(harness.workflow.pending_delivery().is_none());
    assert_eq!(
        harness.event(completed(failed, "late final after failure")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 0);

    // Cancellation after a final was accepted clears the pending delivery and
    // prevents the host from confirming a commit for that session.
    let pending_cancel = harness.start();
    harness.stop_and_finalize(pending_cancel);
    let pending = harness.complete(pending_cancel, "should not be committed");
    assert_eq!(pending.text(), "should not be committed");
    assert_eq!(harness.deliveries, 1);
    harness.cancel(pending_cancel);
    assert!(harness.workflow.pending_delivery().is_none());
    assert!(
        !harness
            .workflow
            .confirm_delivery(&mut harness.state, pending_cancel)
    );
    assert_eq!(
        harness.state.recording(),
        RecordingState::Idle,
        "cancelled delivery cannot be revived"
    );
    assert_eq!(
        harness.event(completed(pending_cancel, "duplicate after cancel")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.deliveries, 1);
}

#[test]
fn preview_text_is_never_used_for_delivery() {
    let mut harness = Harness::new(true);
    let session = harness.start();
    assert_eq!(
        harness.event(partial(session, 1, "PRIVATE PREVIEW WORDS")),
        TranscriptOutcome::Preview
    );
    assert_eq!(
        harness.workflow.preview().text(),
        Some("PRIVATE PREVIEW WORDS")
    );
    harness.stop_and_finalize(session);

    let pending = harness.complete(session, "final words only");
    assert_eq!(pending.text(), "final words only");
    assert!(!pending.text().contains("PRIVATE PREVIEW"));
    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );

    // A cancelled session with previews must not fall back to preview text.
    let cancelled = harness.start();
    assert_eq!(
        harness.event(partial(cancelled, 1, "cancelled preview")),
        TranscriptOutcome::Preview
    );
    harness.cancel(cancelled);
    assert!(harness.workflow.pending_delivery().is_none());
    assert_eq!(
        harness.event(completed(cancelled, "late final")),
        TranscriptOutcome::Rejected
    );
    assert!(harness.workflow.pending_delivery().is_none());
    assert_eq!(harness.deliveries, 1);
}

#[test]
fn live_preview_disabled_hides_provisional_words_but_delivers_final() {
    let mut harness = Harness::new(false);
    let session = harness.start();

    assert_eq!(
        harness.event(partial(session, 1, "hidden provisional")),
        TranscriptOutcome::Rejected
    );
    assert!(harness.workflow.preview().is_empty());
    let mut subscription = harness.workflow.subscribe_preview();
    assert_eq!(ready(subscription.changed()), Some(Preview::Empty));

    harness.stop_and_finalize(session);
    let pending = harness.complete(session, "visible final");
    assert_eq!(pending.text(), "visible final");
    assert_eq!(harness.deliveries, 1);
    assert!(harness.workflow.preview().is_empty());
    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
}

#[test]
fn blocked_delivery_clears_pending_and_cannot_commit_a_second_time() {
    let mut harness = Harness::new(true);
    let session = harness.start();
    assert_eq!(
        harness.event(partial(session, 1, "provisional")),
        TranscriptOutcome::Preview
    );
    harness.stop_and_finalize(session);
    let pending = harness.complete(session, "final to block");
    assert_eq!(pending.text(), "final to block");
    assert_eq!(harness.deliveries, 1);

    assert!(harness.workflow.block_delivery(&mut harness.state, session));
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::DeliveryBlocked));
    assert!(harness.workflow.pending_delivery().is_none());
    assert!(harness.workflow.preview().is_empty());
    assert!(!harness.workflow.block_delivery(&mut harness.state, session));
    assert!(
        !harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(
        harness.event(AppEvent::Delivered(session)),
        TranscriptOutcome::Rejected
    );
    assert_eq!(
        harness.event(completed(session, "late final after block")),
        TranscriptOutcome::Rejected
    );
    assert_eq!(
        harness.state.recording(),
        RecordingState::Idle,
        "blocked delivery cannot be revived"
    );

    let next = harness.start();
    assert_eq!(harness.state.error(), None);
    assert_eq!(
        harness.event(partial(next, 1, "next provisional")),
        TranscriptOutcome::Preview
    );
    harness.stop_and_finalize(next);
    assert_eq!(
        harness.event(completed(session, "stale final")),
        TranscriptOutcome::Rejected
    );
    let pending = harness.complete(next, "next final");
    assert_eq!(pending.text(), "next final");
    assert_eq!(harness.deliveries, 2);
    assert!(harness.workflow.confirm_delivery(&mut harness.state, next));
    assert_eq!(harness.state.recording(), RecordingState::Idle);
}

#[test]
fn preview_publisher_enforces_session_and_sequence_order() {
    let mut state = AppState::default();
    let first = next_session(&mut state);
    let second = next_session(&mut state);
    let third = next_session(&mut state);
    let publisher = PreviewPublisher::new();
    assert!(publisher.current().is_empty());

    assert!(!publisher.publish(first, 1, "before session"));
    assert!(publisher.begin_session(first));
    assert!(publisher.begin_session(first));
    assert!(!publisher.publish(first, 0, "zero"));
    assert!(publisher.publish(first, 1, "one"));
    assert_eq!(publisher.current().text(), Some("one"));
    assert_eq!(publisher.current().sequence(), Some(1));
    assert!(!publisher.publish(first, 1, "duplicate"));
    assert!(publisher.publish(first, 2, "two"));
    assert_eq!(publisher.current().text(), Some("two"));
    assert!(publisher.publish(first, 3, "three"));
    assert_eq!(publisher.current().text(), Some("three"));
    assert_eq!(publisher.current().sequence(), Some(3));
    assert!(!publisher.publish(first, 2, "reordered"));
    assert!(!publisher.publish(second, 4, "wrong session"));
    assert_eq!(publisher.current().text(), Some("three"));

    assert!(publisher.end_session(first));
    assert!(publisher.current().is_empty());
    assert!(!publisher.end_session(first));
    assert!(!publisher.publish(first, 4, "late after end"));
    assert!(!publisher.begin_session(first));

    assert!(publisher.begin_session(second));
    assert!(publisher.publish(second, 1, "second"));
    assert!(publisher.begin_session(third));
    assert!(publisher.current().is_empty(), "new session clears preview");
    assert!(!publisher.publish(second, 2, "old session"));
    assert!(publisher.publish(third, u64::MAX, "maximum"));
    assert!(!publisher.publish(third, u64::MAX, "duplicate maximum"));
    assert_eq!(publisher.current().text(), Some("maximum"));
}

#[test]
fn preview_publisher_clear_and_shutdown_semantics_are_safe() {
    let mut state = AppState::default();
    let first = next_session(&mut state);
    let second = next_session(&mut state);
    let publisher = PreviewPublisher::new();
    assert!(publisher.begin_session(first));
    assert!(publisher.publish(first, 1, "clear me"));

    publisher.clear();
    assert!(publisher.current().is_empty());
    assert!(!publisher.publish(first, 2, "after clear"));
    assert!(publisher.begin_session(second));
    assert!(publisher.publish(second, 1, "second preview"));

    let mut subscription = publisher.subscribe();
    assert_eq!(ready(subscription.changed()), Some(publisher.current()));
    publisher.shutdown();
    assert!(publisher.current().is_empty());
    assert!(!publisher.publish(second, 2, "after shutdown"));
    assert!(!publisher.begin_session(first));
    assert_eq!(ready(subscription.changed()), Some(Preview::Empty));
    assert_eq!(ready(subscription.changed()), None);
    // Shutdown is idempotent and does not wake or revive subscriptions.
    publisher.shutdown();
    assert_eq!(ready(subscription.changed()), None);

    // Dropping the publisher has the same clear-and-close behavior.
    let dropped = PreviewPublisher::new();
    assert!(dropped.begin_session(second));
    assert!(dropped.publish(second, 1, "dropped preview"));
    let mut dropped_subscription = dropped.subscribe();
    assert_eq!(
        ready(dropped_subscription.changed()),
        Some(dropped.current())
    );
    drop(dropped);
    assert_eq!(ready(dropped_subscription.changed()), Some(Preview::Empty));
    assert_eq!(ready(dropped_subscription.changed()), None);
}

#[derive(Default)]
struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected immediate preview or shutdown"),
    }
}

#[test]
fn preview_subscriptions_coalesce_rapid_updates_and_keep_latest_for_late_views() {
    let mut state = AppState::default();
    let session = next_session(&mut state);
    let publisher = PreviewPublisher::new();
    assert!(publisher.begin_session(session));
    let mut view = publisher.subscribe();
    assert_eq!(ready(view.changed()), Some(Preview::Empty));

    let counter = Arc::new(Counter::default());
    let waker = Waker::from(counter.clone());
    let mut cx = Context::from_waker(&waker);
    {
        let mut next = pin!(view.changed());
        assert!(next.as_mut().poll(&mut cx).is_pending());

        for sequence in 1..=1_000 {
            assert!(publisher.publish(session, sequence, format!("word {sequence}")));
        }
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        let latest = next.as_mut().poll(&mut cx);
        assert!(matches!(
            latest,
            Poll::Ready(Some(Preview::Text(ref text)))
                if text.sequence() == 1_000 && text.text() == "word 1000"
        ));
    }
    assert_eq!(publisher.current().text(), Some("word 1000"));

    let mut late = publisher.subscribe();
    assert_eq!(ready(late.changed()), Some(publisher.current()));

    // Clearing wakes a waiting view once with the empty state.
    {
        let mut next = pin!(view.changed());
        assert!(next.as_mut().poll(&mut cx).is_pending());
        publisher.clear();
        assert_eq!(counter.0.load(Ordering::Relaxed), 2);
        assert_eq!(
            next.as_mut().poll(&mut cx),
            Poll::Ready(Some(Preview::Empty))
        );
    }
    assert_eq!(ready(late.changed()), Some(Preview::Empty));
}

#[test]
fn delivery_gate_accepts_one_final_per_session_and_requires_confirmation() {
    let mut state = AppState::default();
    let first = next_session(&mut state);
    let second = next_session(&mut state);
    let third = next_session(&mut state);
    let mut gate = DeliveryGate::new();

    assert!(gate.begin_session(first));
    assert!(gate.begin_session(first));
    let pending = gate.accept_final(first, "first exact".into()).unwrap();
    assert_eq!(pending.session(), first);
    assert_eq!(pending.text(), "first exact");
    assert!(gate.accept_final(first, "duplicate".into()).is_none());
    assert_eq!(gate.pending().unwrap().text(), "first exact");
    assert!(gate.accept_final(second, "wrong session".into()).is_none());
    assert!(!gate.confirm_delivery(second));
    assert!(gate.has_pending(first));
    assert!(gate.confirm_delivery(first));
    assert!(!gate.confirm_delivery(first));
    assert!(gate.pending().is_none());
    assert!(gate.accept_final(first, "late".into()).is_none());

    assert!(gate.begin_session(second));
    assert!(gate.accept_final(second, "second".into()).is_some());
    assert!(gate.abort(second));
    assert!(gate.pending().is_none());
    assert!(gate.accept_final(second, "after abort".into()).is_none());
    assert!(!gate.confirm_delivery(second));
    assert!(!gate.begin_session(first));
    assert!(!gate.begin_session(second));

    assert!(gate.begin_session(third));
    assert!(gate.accept_final(third, "third".into()).is_some());
    gate.clear();
    assert!(gate.pending().is_none());
    assert!(gate.accept_final(third, "after clear".into()).is_none());
}

#[test]
fn preview_and_pending_debug_redact_transcript_text() {
    const SECRET: &str = "SUPER_SECRET_SPOKEN_PHRASE";
    let mut harness = Harness::new(true);
    let session = harness.start();
    assert_eq!(
        harness.event(partial(session, 1, SECRET)),
        TranscriptOutcome::Preview
    );
    let preview_debug = format!("{:?}", harness.workflow.preview());
    assert!(preview_debug.contains("<redacted>"));
    assert!(!preview_debug.contains(SECRET));

    let publisher = PreviewPublisher::new();
    let mut state = AppState::default();
    let id = next_session(&mut state);
    assert!(publisher.begin_session(id));
    assert!(publisher.publish(id, 1, SECRET));
    let publisher_debug = format!("{publisher:?}");
    assert!(publisher_debug.contains("<redacted>"));
    assert!(!publisher_debug.contains(SECRET));
    let snapshot_debug = format!("{:?}", publisher.current());
    assert!(snapshot_debug.contains("<redacted>"));
    assert!(!snapshot_debug.contains(SECRET));

    harness.stop_and_finalize(session);
    let pending = harness.complete(session, SECRET);
    let pending_debug = format!("{pending:?}");
    assert!(pending_debug.contains("<redacted>"));
    assert!(!pending_debug.contains(SECRET));
    let outcome_debug = format!("{:?}", TranscriptOutcome::Deliver(pending));
    assert!(outcome_debug.contains("<redacted>"));
    assert!(!outcome_debug.contains(SECRET));
    let workflow_debug = format!("{:?}", harness.workflow);
    assert!(workflow_debug.contains("<redacted>"));
    assert!(!workflow_debug.contains(SECRET));
}
