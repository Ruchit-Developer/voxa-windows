use std::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};
use voxa_core::{
    AppCommand, AppError, AppEvent, AppState, BlockedDelivery, CommandOutcome, DeliveryAccess,
    Preview, PreviewAccess, ProtectionPolicy, RecordingState, SessionId, TranscriptOutcome,
    TranscriptWorkflow, snapshot::UiSnapshot,
};
use voxa_platform::{
    Authorization, Capability, Clipboard, Fallback, Permission, Platform, Restoration, Shortcuts,
    SystemIntegration, Unavailable,
    insertion::{
        Blocked, DestinationState, InsertionOutcome, TextInsertion, copy_manually,
        finish_insertion, insert_text,
    },
};

fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected an immediate preview update"),
    }
}

fn made_sessions(count: usize) -> Vec<SessionId> {
    let mut state = AppState::default();
    let mut sessions = Vec::new();
    for _ in 0..count {
        let session = state.begin_recording().unwrap();
        state.cancel_recording(session).unwrap();
        sessions.push(session);
    }
    sessions
}

#[test]
fn protection_policy_handles_protected_changed_and_unknown_destinations_explicitly() {
    let [first, second, third, fourth] = made_sessions(4).try_into().unwrap();
    let mut policy = ProtectionPolicy::new();
    // A new policy fails closed until a destination is reported.
    assert_eq!(policy.session(), None);
    assert_eq!(policy.preview(), PreviewAccess::Suppressed);
    assert_eq!(
        policy.delivery(),
        DeliveryAccess::Blocked(Blocked::Unsupported)
    );

    for (session, state, preview, delivery) in [
        (
            first,
            DestinationState::Ready,
            PreviewAccess::Allowed,
            DeliveryAccess::Allowed,
        ),
        (
            second,
            DestinationState::Protected,
            PreviewAccess::Suppressed,
            DeliveryAccess::Blocked(Blocked::ProtectedDestination),
        ),
        (
            third,
            DestinationState::Changed,
            PreviewAccess::Suppressed,
            DeliveryAccess::Blocked(Blocked::ChangedDestination),
        ),
        (
            fourth,
            DestinationState::Unavailable,
            PreviewAccess::Suppressed,
            DeliveryAccess::Blocked(Blocked::Unsupported),
        ),
    ] {
        policy.begin_session(session, state);
        assert_eq!(policy.preview(), preview, "{state:?}");
        assert_eq!(policy.delivery(), delivery, "{state:?}");
    }
    assert_eq!(
        Blocked::ProtectedDestination.fallback(),
        Fallback::SelectTextManually
    );
    assert_eq!(
        Blocked::Unsupported.fallback(),
        Fallback::SelectTextManually
    );
    assert_eq!(
        Blocked::ChangedDestination.fallback(),
        Fallback::SelectTextManually
    );

    // A protected observation latches for the rest of the session: focus
    // returning to a ready field cannot re-enable previews or automatic
    // staging.
    policy.begin_session(first, DestinationState::Protected);
    assert!(!policy.observe(second, DestinationState::Ready));
    assert!(policy.observe(first, DestinationState::Ready));
    assert!(policy.protected_seen());
    assert_eq!(policy.preview(), PreviewAccess::Suppressed);
    assert_eq!(
        policy.delivery(),
        DeliveryAccess::Blocked(Blocked::ProtectedDestination)
    );
    assert!(policy.end_session(first));
    assert!(!policy.observe(first, DestinationState::Ready));

    // Non-protected suppression hides previews for the session, while a
    // later verified-ready check can still allow automatic delivery because
    // no protected target was ever observed.
    policy.begin_session(second, DestinationState::Unavailable);
    assert!(policy.observe(second, DestinationState::Ready));
    assert!(!policy.protected_seen());
    assert_eq!(policy.preview(), PreviewAccess::Suppressed);
    assert_eq!(policy.delivery(), DeliveryAccess::Allowed);
}

#[derive(Default)]
struct RecordingPlatform {
    clipboard: String,
    generation: u64,
    lease: Option<u64>,
    stage_calls: usize,
    copy_calls: usize,
    restore_calls: usize,
}

struct Lease {
    generation: u64,
    previous: String,
}

impl Platform for RecordingPlatform {
    fn probe(&self, _: Capability) -> Result<(), Unavailable> {
        Ok(())
    }
}

impl voxa_platform::Permissions for RecordingPlatform {
    fn authorization(&self, _: Permission) -> Result<Authorization, Unavailable> {
        Ok(Authorization::Granted)
    }
    fn request_permission(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
}

impl Shortcuts for RecordingPlatform {
    type Registration = ();
    fn register(&mut self, _: voxa_platform::Shortcut) -> Result<(), Unavailable> {
        Ok(())
    }
}

impl Clipboard for RecordingPlatform {
    type Lease = Lease;
    fn copy(&mut self, text: &str) -> Result<(), Unavailable> {
        self.copy_calls += 1;
        self.clipboard = text.to_owned();
        self.generation += 1;
        self.lease = None;
        Ok(())
    }
    fn stage_local(&mut self, text: &str) -> Result<Lease, Unavailable> {
        self.stage_calls += 1;
        if self.lease.is_some() {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        let previous = std::mem::replace(&mut self.clipboard, text.to_owned());
        self.generation += 1;
        self.lease = Some(self.generation);
        Ok(Lease {
            generation: self.generation,
            previous,
        })
    }
    fn is_current(&mut self, lease: &Lease) -> Result<bool, Unavailable> {
        Ok(self.lease == Some(lease.generation) && self.generation == lease.generation)
    }
    fn restore_if_current(&mut self, lease: Lease) -> Result<Restoration, Unavailable> {
        self.restore_calls += 1;
        self.lease = None;
        if self.generation != lease.generation {
            return Ok(Restoration::PreservedNewerCopy);
        }
        self.clipboard = lease.previous;
        self.generation += 1;
        Ok(Restoration::Restored)
    }
}

impl SystemIntegration for RecordingPlatform {
    fn open_permission_settings(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
    fn set_launch_at_login(&mut self, _: bool) -> Result<(), Unavailable> {
        Ok(())
    }
}

struct Field {
    state: DestinationState,
    checks: usize,
    posts: usize,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            state: DestinationState::Ready,
            checks: 0,
            posts: 0,
        }
    }
}

impl TextInsertion for Field {
    type Target = u8;

    fn capture(&mut self) -> Result<Self::Target, Unavailable> {
        Ok(1)
    }

    fn check(&mut self, _: &Self::Target) -> DestinationState {
        self.checks += 1;
        self.state
    }

    fn modifiers_down(&mut self) -> bool {
        false
    }

    fn insert(
        &mut self,
        _: &Self::Target,
        still_current: &mut dyn FnMut() -> Result<(), Blocked>,
    ) -> Result<(), Blocked> {
        still_current()?;
        self.posts += 1;
        Ok(())
    }
}

struct Harness {
    state: AppState,
    workflow: TranscriptWorkflow,
    platform: RecordingPlatform,
    field: Field,
    target: u8,
    clipboard_before: String,
}

impl Harness {
    fn new() -> Self {
        let mut state = AppState::default();
        let mut workflow = TranscriptWorkflow::new();
        workflow
            .apply_command(&mut state, AppCommand::SetLiveTranscription(true))
            .unwrap();
        let clipboard_before = "existing clipboard".to_owned();
        Self {
            state,
            workflow,
            platform: RecordingPlatform {
                clipboard: clipboard_before.clone(),
                ..RecordingPlatform::default()
            },
            field: Field::default(),
            target: 1,
            clipboard_before,
        }
    }

    fn start(&mut self, destination: DestinationState) -> SessionId {
        let CommandOutcome::RecordingStarted(session) = self
            .workflow
            .apply_command(&mut self.state, AppCommand::StartRecording)
            .unwrap()
        else {
            panic!("expected a recording session");
        };
        self.field.state = destination;
        let checked = self.field.check(&self.target);
        assert_eq!(
            self.workflow.accept_event_with_destination(
                &mut self.state,
                AppEvent::RecordingStarted(session),
                checked,
            ),
            TranscriptOutcome::Accepted
        );
        session
    }

    fn preview(
        &mut self,
        session: SessionId,
        sequence: u64,
        text: &str,
        destination: DestinationState,
    ) -> TranscriptOutcome {
        self.field.state = destination;
        let checked = self.field.check(&self.target);
        self.workflow.accept_event_with_destination(
            &mut self.state,
            AppEvent::Partial {
                session,
                sequence,
                text: text.to_owned(),
            },
            checked,
        )
    }

    fn finalize(
        &mut self,
        session: SessionId,
        text: &str,
        destination: DestinationState,
    ) -> TranscriptOutcome {
        self.workflow
            .apply_command(&mut self.state, AppCommand::StopRecording(session))
            .unwrap();
        assert_eq!(
            self.workflow
                .accept_event(&mut self.state, AppEvent::CaptureFinalized(session)),
            TranscriptOutcome::Accepted
        );
        self.field.state = destination;
        let checked = self.field.check(&self.target);
        self.workflow.accept_event_with_destination(
            &mut self.state,
            AppEvent::Completed {
                session,
                text: text.to_owned(),
            },
            checked,
        )
    }

    fn assert_clipboard_untouched(&self) {
        assert_eq!(self.platform.clipboard, self.clipboard_before);
        assert_eq!(self.platform.generation, 0);
        assert_eq!(self.platform.stage_calls, 0);
        assert_eq!(self.platform.copy_calls, 0);
        assert_eq!(self.platform.lease, None);
        assert_eq!(self.field.posts, 0);
    }
}

fn expect_blocked(outcome: TranscriptOutcome) -> BlockedDelivery {
    match outcome {
        TranscriptOutcome::Blocked(blocked) => blocked,
        other => panic!("expected blocked delivery, got {other:?}"),
    }
}

#[test]
fn protected_password_target_from_start_suppresses_previews_and_never_stages_text() {
    let mut harness = Harness::new();
    let session = harness.start(DestinationState::Protected);
    let mut subscription = harness.workflow.subscribe_preview();
    assert_eq!(ready(subscription.changed()), Some(Preview::Empty));

    assert_eq!(
        harness.preview(session, 1, "hunter2 password", DestinationState::Protected),
        TranscriptOutcome::Accepted
    );
    assert!(harness.workflow.preview().is_empty());

    let blocked =
        expect_blocked(harness.finalize(session, "hunter2 password", DestinationState::Protected));
    assert_eq!(blocked.session(), session);
    assert_eq!(blocked.reason(), Blocked::ProtectedDestination);
    assert_eq!(blocked.fallback(), Fallback::SelectTextManually);
    assert_eq!(blocked.text(), "hunter2 password");
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::DeliveryBlocked));
    assert!(harness.workflow.pending_delivery().is_none());
    assert!(harness.workflow.preview().is_empty());
    harness.assert_clipboard_untouched();

    // Even a host that incorrectly calls native insertion for the protected
    // field cannot stage the transcript on the clipboard or post a paste.
    assert!(matches!(
        insert_text(
            &mut harness.platform,
            &mut harness.field,
            &harness.target,
            blocked.text(),
        ),
        InsertionOutcome::Blocked(Blocked::ProtectedDestination)
    ));
    harness.assert_clipboard_untouched();

    // Manual copy remains an explicit user action: it uses ordinary copy,
    // never temporary staging or insertion.
    copy_manually(&mut harness.platform, blocked.text()).unwrap();
    assert_eq!(harness.platform.copy_calls, 1);
    assert_eq!(harness.platform.stage_calls, 0);
    assert_eq!(harness.platform.clipboard, "hunter2 password");
    assert_eq!(harness.field.posts, 0);
}

#[test]
fn focus_change_to_protected_target_mid_recognition_clears_preview_and_blocks_delivery() {
    let mut harness = Harness::new();
    let session = harness.start(DestinationState::Ready);
    let mut subscription = harness.workflow.subscribe_preview();
    assert_eq!(ready(subscription.changed()), Some(Preview::Empty));

    assert_eq!(
        harness.preview(session, 1, "normal field words", DestinationState::Ready),
        TranscriptOutcome::Preview
    );
    assert_eq!(
        harness.workflow.preview().text(),
        Some("normal field words")
    );
    assert!(matches!(
        ready(subscription.changed()),
        Some(Preview::Text(text)) if text.text() == "normal field words"
    ));

    // Focus moves to a password field before the next provisional result.
    assert_eq!(
        harness.preview(session, 2, "password words", DestinationState::Protected),
        TranscriptOutcome::Accepted
    );
    assert!(harness.workflow.preview().is_empty());
    assert_eq!(
        ready(subscription.changed()),
        Some(Preview::Empty),
        "a displayed preview is cleared when focus moves to a protected field"
    );

    // Returning focus to a normal field does not revive previews or automatic
    // delivery for a session that observed a protected target.
    assert_eq!(
        harness.preview(session, 3, "more words", DestinationState::Ready),
        TranscriptOutcome::Accepted
    );
    assert!(harness.workflow.preview().is_empty());
    let blocked =
        expect_blocked(harness.finalize(session, "final password words", DestinationState::Ready));
    assert_eq!(blocked.reason(), Blocked::ProtectedDestination);
    assert_eq!(blocked.fallback(), Fallback::SelectTextManually);
    assert_eq!(blocked.text(), "final password words");
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::DeliveryBlocked));
    assert!(harness.workflow.pending_delivery().is_none());
    assert!(harness.workflow.preview().is_empty());
    assert!(harness.field.checks >= 4);
    harness.assert_clipboard_untouched();
}

#[test]
fn focus_change_to_another_unprotected_destination_blocks_delivery_without_clipboard_write() {
    let mut harness = Harness::new();
    let session = harness.start(DestinationState::Ready);
    assert_eq!(
        harness.preview(session, 1, "first field words", DestinationState::Ready),
        TranscriptOutcome::Preview
    );
    assert_eq!(
        harness.preview(session, 2, "second field words", DestinationState::Changed),
        TranscriptOutcome::Accepted
    );
    assert!(harness.workflow.preview().is_empty());

    let blocked =
        expect_blocked(harness.finalize(session, "second field words", DestinationState::Changed));
    assert_eq!(blocked.reason(), Blocked::ChangedDestination);
    assert_eq!(blocked.fallback(), Fallback::SelectTextManually);
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::DeliveryBlocked));
    assert!(harness.workflow.pending_delivery().is_none());
    harness.assert_clipboard_untouched();
}

#[test]
fn unknown_target_capability_suppresses_previews_and_returns_explicit_fallback() {
    let mut harness = Harness::new();
    let session = harness.start(DestinationState::Unavailable);
    assert_eq!(
        harness.preview(
            session,
            1,
            "unverified words",
            DestinationState::Unavailable
        ),
        TranscriptOutcome::Accepted
    );
    assert!(harness.workflow.preview().is_empty());

    let blocked = expect_blocked(harness.finalize(
        session,
        "unverified final",
        DestinationState::Unavailable,
    ));
    assert_eq!(blocked.reason(), Blocked::Unsupported);
    assert_eq!(blocked.fallback(), Fallback::SelectTextManually);
    assert_eq!(blocked.text(), "unverified final");
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), Some(AppError::DeliveryBlocked));
    assert!(harness.workflow.pending_delivery().is_none());
    harness.assert_clipboard_untouched();
}

#[test]
fn normal_destination_previews_and_delivers_once_through_insertion() {
    let mut harness = Harness::new();
    let session = harness.start(DestinationState::Ready);
    let mut subscription = harness.workflow.subscribe_preview();
    assert_eq!(ready(subscription.changed()), Some(Preview::Empty));

    assert_eq!(
        harness.preview(session, 1, "hel", DestinationState::Ready),
        TranscriptOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("hel"));
    assert_eq!(
        harness.preview(session, 2, "hello", DestinationState::Ready),
        TranscriptOutcome::Preview
    );
    assert_eq!(harness.workflow.preview().text(), Some("hello"));
    assert!(matches!(
        ready(subscription.changed()),
        Some(Preview::Text(text)) if text.text() == "hello"
    ));

    let TranscriptOutcome::Deliver(pending) =
        harness.finalize(session, "Hello, world.", DestinationState::Ready)
    else {
        panic!("expected one pending delivery");
    };
    assert_eq!(pending.session(), session);
    assert_eq!(pending.text(), "Hello, world.");
    assert!(harness.workflow.preview().is_empty());
    assert_eq!(
        ready(subscription.changed()),
        Some(Preview::Empty),
        "the final clears provisional preview"
    );
    // Accepting the final only requests delivery; the host performs the one
    // insertion after its own fresh checks.
    assert_eq!(harness.platform.stage_calls, 0);
    assert_eq!(harness.field.posts, 0);

    let InsertionOutcome::Inserted(lease) = insert_text(
        &mut harness.platform,
        &mut harness.field,
        &harness.target,
        pending.text(),
    ) else {
        panic!("expected one insertion");
    };
    assert_eq!(harness.platform.stage_calls, 1);
    assert_eq!(harness.field.posts, 1);
    assert_eq!(harness.platform.clipboard, "Hello, world.");
    assert_eq!(
        finish_insertion(&mut harness.platform, lease),
        Ok(Restoration::Restored)
    );
    assert_eq!(harness.platform.clipboard, harness.clipboard_before);
    assert_eq!(harness.platform.restore_calls, 1);

    assert!(
        harness
            .workflow
            .confirm_delivery(&mut harness.state, session)
    );
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.state.error(), None);
    assert!(harness.workflow.pending_delivery().is_none());
    assert_eq!(
        harness.workflow.accept_event(
            &mut harness.state,
            AppEvent::Completed {
                session,
                text: "duplicate".to_owned(),
            }
        ),
        TranscriptOutcome::Rejected
    );
    assert_eq!(harness.platform.stage_calls, 1);
    assert_eq!(harness.field.posts, 1);
}

#[test]
fn blocked_and_workflow_debug_output_redacts_transcript_text() {
    const SECRET: &str = "SUPER_SECRET_BLOCKED_PHRASE";
    let mut harness = Harness::new();
    let session = harness.start(DestinationState::Protected);
    assert_eq!(
        harness.preview(session, 1, SECRET, DestinationState::Protected),
        TranscriptOutcome::Accepted
    );
    let blocked = expect_blocked(harness.finalize(session, SECRET, DestinationState::Protected));
    assert_eq!(blocked.text(), SECRET);

    let blocked_debug = format!("{blocked:?}");
    let outcome_debug = format!("{:?}", TranscriptOutcome::Blocked(blocked));
    assert!(blocked_debug.contains("<redacted>"));
    assert!(outcome_debug.contains("<redacted>"));
    for debug in [
        blocked_debug,
        outcome_debug,
        format!("{:?}", harness.workflow),
        format!("{:?}", UiSnapshot::from(&harness.state)),
    ] {
        assert!(!debug.contains(SECRET), "debug leaked transcript: {debug}");
    }
    assert_eq!(harness.platform.stage_calls, 0);
    assert_eq!(harness.platform.copy_calls, 0);
}
