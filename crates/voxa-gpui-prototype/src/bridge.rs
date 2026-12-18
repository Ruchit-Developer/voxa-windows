//! GPUI-facing bridge to the application core. UI code dispatches typed
//! actions into a bounded command channel and subscribes to latest-value
//! snapshots; the state owner runs off the UI thread.

use gpui::{App, Context, Task};
use std::sync::{Arc, Weak, mpsc::TrySendError};
use voxa_core::{
    AppCommand, AppEvent, AppState, CommandError, ModelSelection, Preview, PreviewSource,
    SessionId, TranscriptOutcome, TranscriptWorkflow,
    dispatch::{CommandReceiver, CommandSender, command_channel},
    snapshot::{SnapshotPublisher, UiSnapshot},
};

/// Typed GPUI actions map one-to-one onto [`AppCommand`] values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct StartRecording;

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct StopRecording(pub SessionId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct CancelRecording(pub SessionId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct SetLiveTranscription(pub bool);

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct SetIdleUnloadMinutes(pub Option<u16>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct SelectModel(pub ModelSelection);

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = voxa, no_json)]
pub struct LoadSelectedModel;

impl From<StartRecording> for AppCommand {
    fn from(_: StartRecording) -> Self {
        Self::StartRecording
    }
}

impl From<StopRecording> for AppCommand {
    fn from(action: StopRecording) -> Self {
        Self::StopRecording(action.0)
    }
}

impl From<CancelRecording> for AppCommand {
    fn from(action: CancelRecording) -> Self {
        Self::CancelRecording(action.0)
    }
}

impl From<SetLiveTranscription> for AppCommand {
    fn from(action: SetLiveTranscription) -> Self {
        Self::SetLiveTranscription(action.0)
    }
}

impl From<SetIdleUnloadMinutes> for AppCommand {
    fn from(action: SetIdleUnloadMinutes) -> Self {
        Self::SetIdleUnloadMinutes(action.0)
    }
}

impl From<SelectModel> for AppCommand {
    fn from(action: SelectModel) -> Self {
        Self::SelectModel(action.0)
    }
}

impl From<LoadSelectedModel> for AppCommand {
    fn from(_: LoadSelectedModel) -> Self {
        Self::LoadSelectedModel
    }
}

/// Result of trying to enqueue a command without waiting for the core owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchError {
    /// The bounded ordinary command queue is full.
    Full,
    /// The core owner is no longer receiving commands.
    Disconnected,
}

/// One update delivered to a subscribed view on the UI thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotUpdate {
    Snapshot(UiSnapshot),
    Disconnected,
}

/// Shared UI handle. Cloning is cheap and keeps the command channel alive;
/// subscriptions live in each view so closing a window releases its own.
#[derive(Clone)]
pub struct AppBridge {
    commands: CommandSender,
    publisher: Weak<SnapshotPublisher>,
    preview: PreviewSource,
}

impl AppBridge {
    /// Start the state owner on a dedicated thread and return its UI bridge.
    pub fn spawn() -> std::io::Result<Self> {
        let (owner, bridge) = AppOwner::create();
        owner.spawn()?;
        Ok(bridge)
    }

    /// Enqueue a command without waiting. A full or closed channel is
    /// returned to the caller instead of blocking the UI thread.
    pub fn dispatch_command(&self, command: AppCommand) -> Result<(), DispatchError> {
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => DispatchError::Full,
                TrySendError::Disconnected(_) => DispatchError::Disconnected,
            })
    }

    pub fn dispatch_action<A>(&self, action: A) -> Result<(), DispatchError>
    where
        A: Into<AppCommand>,
    {
        self.dispatch_command(action.into())
    }

    /// Subscribe a view and keep it updated on the GPUI foreground thread.
    /// The first update is the current snapshot immediately; later snapshots
    /// coalesce to the latest value. Dropping the returned handle cancels the
    /// task and unregisters its pending snapshot wait.
    pub fn subscribe<T: 'static>(
        &self,
        cx: &mut Context<T>,
        mut on_update: impl FnMut(&mut T, SnapshotUpdate, &mut Context<T>) + 'static,
    ) -> BridgeSubscription {
        let publisher = self.publisher.clone();
        let task = cx.spawn(async move |view, cx| {
            // Do not keep the upgraded Arc alive across awaits: the owner
            // mutates and later drops the publisher to close subscriptions.
            let Some(mut subscription) = publisher.upgrade().map(|publisher| publisher.subscribe())
            else {
                view.update(cx, |this, cx| {
                    on_update(this, SnapshotUpdate::Disconnected, cx);
                    cx.notify();
                })
                .ok();
                return;
            };
            while let Some(snapshot) = subscription.changed().await {
                let updated = view
                    .update(cx, |this, cx| {
                        on_update(this, SnapshotUpdate::Snapshot(snapshot), cx);
                        cx.notify();
                    })
                    .is_ok();
                if !updated {
                    return;
                }
            }
            view.update(cx, |this, cx| {
                on_update(this, SnapshotUpdate::Disconnected, cx);
                cx.notify();
            })
            .ok();
        });
        BridgeSubscription { _task: task }
    }

    /// Subscribe at the application level, for controllers that own windows
    /// outside any one view. The callback runs on the GPUI foreground thread.
    pub fn subscribe_app(
        &self,
        cx: &App,
        mut on_update: impl FnMut(&mut App, SnapshotUpdate) + 'static,
    ) -> BridgeSubscription {
        let publisher = self.publisher.clone();
        let task = cx.spawn(async move |cx| {
            let subscriber = publisher.upgrade().map(|publisher| publisher.subscribe());
            let Some(mut subscription) = subscriber else {
                let _ = cx.update(|cx| on_update(cx, SnapshotUpdate::Disconnected));
                return;
            };
            while let Some(snapshot) = subscription.changed().await {
                if cx
                    .update(|cx| on_update(cx, SnapshotUpdate::Snapshot(snapshot)))
                    .is_err()
                {
                    return;
                }
            }
            let _ = cx.update(|cx| on_update(cx, SnapshotUpdate::Disconnected));
        });
        BridgeSubscription { _task: task }
    }

    /// Subscribe at the application level to display-only preview updates.
    /// The callback runs on the GPUI foreground thread and stops on shutdown.
    pub fn subscribe_preview_app(
        &self,
        cx: &App,
        mut on_update: impl FnMut(&mut App, Preview) + 'static,
    ) -> BridgeSubscription {
        let mut subscription = self.preview.subscribe();
        let task = cx.spawn(async move |cx| {
            while let Some(preview) = subscription.changed().await {
                if cx.update(|cx| on_update(cx, preview)).is_err() {
                    return;
                }
            }
        });
        BridgeSubscription { _task: task }
    }
}

/// Keeps one view's snapshot listener alive. Dropping it cancels the
/// foreground task and unregisters its pending wait.
pub struct BridgeSubscription {
    _task: Task<()>,
}

impl BridgeSubscription {
    /// Keep the foreground listener running for the rest of the app session.
    pub fn detach(self) {
        self._task.detach();
    }
}

/// Owns [`AppState`] and publishes a snapshot after every applied command.
/// Run it off the UI thread, or drive it directly in tests for deterministic
/// ordering.
pub struct AppOwner {
    receiver: CommandReceiver,
    state: AppState,
    workflow: TranscriptWorkflow,
    publisher: Arc<SnapshotPublisher>,
}

impl AppOwner {
    /// Create a state owner and its shared UI bridge. The owner is not started
    /// until [`AppOwner::spawn`] or [`AppOwner::run`] is called.
    pub fn create() -> (Self, AppBridge) {
        let (commands, receiver) = command_channel();
        let state = AppState::default();
        let workflow = TranscriptWorkflow::new();
        let publisher = Arc::new(SnapshotPublisher::new(&state));
        let bridge = AppBridge {
            commands,
            publisher: Arc::downgrade(&publisher),
            preview: workflow.preview_source(),
        };
        (
            Self {
                receiver,
                state,
                workflow,
                publisher,
            },
            bridge,
        )
    }

    /// Run the owner on a dedicated thread. Dropping every bridge sender lets
    /// it drain and exit cleanly.
    pub fn spawn(self) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("voxa-state-owner".into())
            .spawn(move || self.run())
            .map(|_| ())
    }

    /// The active recording session, if any. Used to correlate service
    /// notifications with the session allocated by the core.
    #[allow(dead_code)] // Wired to speech/capture services in subsequent issues.
    pub fn active_session(&self) -> Option<SessionId> {
        self.state.active_session()
    }

    /// Apply one queued command and publish its snapshot. None means every
    /// command sender disconnected and queued work has drained.
    pub fn dispatch_next(&mut self) -> Option<Result<(), CommandError>> {
        let Self {
            receiver,
            state,
            workflow,
            publisher,
        } = self;
        let publisher = publisher.as_ref();
        receiver.dispatch_next_with(
            state,
            |state, command| workflow.apply_command(state, command),
            |_outcome, state| publisher.publish(state),
        )
    }

    /// Route one service notification through `AppState`, preview and the
    /// delivery gate, then publish the resulting snapshot.
    #[allow(dead_code)] // Wired to speech/capture services in subsequent issues.
    pub fn accept_event(&mut self, event: AppEvent) -> TranscriptOutcome {
        let outcome = self.workflow.accept_event(&mut self.state, event);
        self.publisher.publish(&self.state);
        outcome
    }

    /// Confirm that the host delivered the pending final transcript for
    /// `session`, completing the session at most once.
    #[allow(dead_code)] // Wired to platform delivery in subsequent issues.
    pub fn confirm_delivery(&mut self, session: SessionId) -> bool {
        let confirmed = self.workflow.confirm_delivery(&mut self.state, session);
        self.publisher.publish(&self.state);
        confirmed
    }

    pub fn run(mut self) {
        while let Some(result) = self.dispatch_next() {
            let _ = result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext, Entity, TestAppContext};
    use std::{
        cell::Cell,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    use voxa_core::RecordingState;

    struct TestView {
        snapshot: Option<UiSnapshot>,
        connected: bool,
        snapshot_updates: usize,
        disconnect_updates: usize,
        subscription: Option<BridgeSubscription>,
    }

    impl TestView {
        fn new(bridge: &AppBridge, cx: &mut Context<Self>) -> Self {
            Self::with_marker(bridge, Arc::new(AtomicUsize::new(0)), cx)
        }

        fn with_marker(
            bridge: &AppBridge,
            marker: Arc<AtomicUsize>,
            cx: &mut Context<Self>,
        ) -> Self {
            let subscription = bridge.subscribe(cx, move |this: &mut Self, update, _| {
                marker.fetch_add(1, Ordering::Relaxed);
                match update {
                    SnapshotUpdate::Snapshot(snapshot) => {
                        this.snapshot = Some(snapshot);
                        this.connected = true;
                        this.snapshot_updates += 1;
                    }
                    SnapshotUpdate::Disconnected => {
                        this.connected = false;
                        this.disconnect_updates += 1;
                    }
                }
            });
            Self {
                snapshot: None,
                connected: false,
                snapshot_updates: 0,
                disconnect_updates: 0,
                subscription: Some(subscription),
            }
        }
    }

    fn notifications(cx: &mut TestAppContext, view: &Entity<TestView>) -> Rc<Cell<usize>> {
        let count = Rc::new(Cell::new(0));
        let counted = count.clone();
        cx.update(|cx| {
            cx.observe(view, move |_, _| {
                counted.set(counted.get() + 1);
            })
        })
        .detach();
        count
    }

    #[gpui::test]
    fn typed_action_dispatches_and_updates_view_asynchronously(cx: &mut TestAppContext) {
        let (mut owner, bridge) = AppOwner::create();
        let view = cx.new(|cx| TestView::new(&bridge, cx));
        let notified = notifications(cx, &view);
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert!(view.connected);
            assert_eq!(view.snapshot_updates, 1);
            assert_eq!(view.snapshot.unwrap().recording, RecordingState::Idle);
        });
        assert_eq!(notified.get(), 1);

        assert_eq!(bridge.dispatch_action(StartRecording), Ok(()));
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert_eq!(view.snapshot_updates, 1);
            assert_eq!(view.snapshot.unwrap().recording, RecordingState::Idle);
        });

        assert_eq!(owner.dispatch_next().unwrap(), Ok(()));
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert!(view.connected);
            assert_eq!(view.snapshot_updates, 2);
            assert!(matches!(
                view.snapshot.unwrap().recording,
                RecordingState::Recording { .. }
            ));
        });
        assert_eq!(notified.get(), 2);
    }

    #[gpui::test]
    fn rapid_changes_coalesce_without_per_command_ui_updates(cx: &mut TestAppContext) {
        let (mut owner, bridge) = AppOwner::create();
        let view = cx.new(|cx| TestView::new(&bridge, cx));
        cx.run_until_parked();
        assert_eq!(view.update(cx, |view, _| view.snapshot_updates), 1);

        let mut final_state = false;
        for i in 0..10_001 {
            final_state = i % 2 == 0;
            bridge
                .dispatch_action(SetLiveTranscription(final_state))
                .unwrap();
            owner.dispatch_next().unwrap().unwrap();
        }
        assert!(final_state);

        // The foreground task has not run while commands were applied.
        view.update(cx, |view, _| {
            assert_eq!(view.snapshot_updates, 1);
            assert!(!view.snapshot.unwrap().live_transcription);
        });
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert!(view.connected);
            assert_eq!(view.snapshot_updates, 2);
            assert_eq!(view.snapshot.unwrap().live_transcription, final_state);
        });
    }

    #[gpui::test]
    fn second_view_receives_current_state_and_updates_independently(cx: &mut TestAppContext) {
        let (mut owner, bridge) = AppOwner::create();
        let first = cx.new(|cx| TestView::new(&bridge, cx));
        cx.run_until_parked();
        bridge.dispatch_action(SetLiveTranscription(true)).unwrap();
        owner.dispatch_next().unwrap().unwrap();
        cx.run_until_parked();
        assert_eq!(first.update(cx, |view, _| view.snapshot_updates), 2);

        let second = cx.new(|cx| TestView::new(&bridge, cx));
        cx.run_until_parked();
        second.update(cx, |view, _| {
            assert!(view.connected);
            assert_eq!(view.snapshot_updates, 1);
            assert!(view.snapshot.unwrap().live_transcription);
        });

        bridge
            .dispatch_action(SetIdleUnloadMinutes(Some(5)))
            .unwrap();
        owner.dispatch_next().unwrap().unwrap();
        cx.run_until_parked();
        first.update(cx, |view, _| {
            assert_eq!(view.snapshot_updates, 3);
            assert_eq!(view.snapshot.unwrap().idle_unload_minutes, Some(5));
        });
        second.update(cx, |view, _| {
            assert_eq!(view.snapshot_updates, 2);
            assert_eq!(view.snapshot.unwrap().idle_unload_minutes, Some(5));
        });

        // Closing one view drops only its own subscription.
        second.update(cx, |view, _| view.subscription = None);
        bridge
            .dispatch_action(SelectModel(ModelSelection::WhisperBase))
            .unwrap();
        owner.dispatch_next().unwrap().unwrap();
        cx.run_until_parked();
        first.update(cx, |view, _| {
            assert_eq!(view.snapshot.unwrap().model, ModelSelection::WhisperBase);
            assert_eq!(view.snapshot_updates, 4);
        });
        second.update(cx, |view, _| {
            assert_eq!(
                view.snapshot.unwrap().model,
                ModelSelection::ParakeetUnifiedEnglish
            );
            assert_eq!(view.snapshot_updates, 2);
        });
    }

    #[gpui::test]
    fn dropping_view_unregisters_listener_and_closed_publisher_disconnects_views(
        cx: &mut TestAppContext,
    ) {
        let (owner, bridge) = AppOwner::create();
        let marker = Arc::new(AtomicUsize::new(0));
        let marker_weak = Arc::downgrade(&marker);
        let disposable = cx.new(|cx| TestView::with_marker(&bridge, marker.clone(), cx));
        drop(marker);
        let disposable_weak = disposable.downgrade();
        cx.run_until_parked();
        disposable.update(cx, |view, _| assert_eq!(view.snapshot_updates, 1));

        drop(disposable);
        cx.update(|_| {});
        cx.run_until_parked();
        assert!(disposable_weak.upgrade().is_none());
        assert!(marker_weak.upgrade().is_none());

        let live = cx.new(|cx| TestView::new(&bridge, cx));
        cx.run_until_parked();
        let last_snapshot = live.update(cx, |view, _| {
            assert!(view.connected);
            assert_eq!(view.snapshot_updates, 1);
            view.snapshot.unwrap()
        });
        drop(owner);
        cx.run_until_parked();
        live.update(cx, |view, _| {
            assert!(!view.connected);
            assert_eq!(view.disconnect_updates, 1);
            assert_eq!(view.snapshot_updates, 1);
            assert_eq!(view.snapshot, Some(last_snapshot));
        });
        assert_eq!(
            bridge.dispatch_action(StartRecording),
            Err(DispatchError::Disconnected)
        );
    }

    #[gpui::test]
    fn saturated_and_disconnected_command_channels_do_not_block(_cx: &mut TestAppContext) {
        let (owner, bridge) = AppOwner::create();
        let mut queued = 0;
        loop {
            match bridge.dispatch_action(SetLiveTranscription(queued % 2 == 0)) {
                Ok(()) => {
                    queued += 1;
                    assert!(queued <= 1024);
                }
                Err(DispatchError::Full) => break,
                Err(DispatchError::Disconnected) => panic!("owner unexpectedly disconnected"),
            }
        }
        assert!(queued > 0);
        assert_eq!(
            bridge.dispatch_action(StartRecording),
            Err(DispatchError::Full)
        );
        drop(owner);
        assert_eq!(
            bridge.dispatch_action(StartRecording),
            Err(DispatchError::Disconnected)
        );
    }
}
