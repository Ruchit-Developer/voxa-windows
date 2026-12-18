//! One channel per AppState owner. UI producers only submit commands.
//! The core owner drains the receiver off the UI thread and forwards accepted
//! outcomes to services. Keep inference and other long work on service workers.

use crate::{AppCommand, AppState, CommandError, CommandOutcome};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, SyncSender, TrySendError},
};

/// Ordinary traffic is bounded. Stop and cancel have independent, coalescing
/// slots so a full queue never requires a UI caller to retry a release.
const CAPACITY: usize = 32;

#[derive(Default)]
struct Controls {
    stop: AtomicU64,
    cancel: AtomicU64,
    last_cancelled: AtomicU64,
}

enum Message {
    Command(AppCommand, u64),
    Wake,
}

#[derive(Clone)]
pub struct CommandSender {
    sender: SyncSender<Message>,
    controls: Arc<Controls>,
}

pub struct CommandReceiver {
    receiver: Receiver<Message>,
    controls: Arc<Controls>,
    pending: Option<(AppCommand, u64)>,
}

pub fn command_channel() -> (CommandSender, CommandReceiver) {
    let (sender, receiver) = mpsc::sync_channel(CAPACITY);
    let controls = Arc::new(Controls::default());
    (
        CommandSender {
            sender,
            controls: controls.clone(),
        },
        CommandReceiver {
            receiver,
            controls,
            pending: None,
        },
    )
}

impl CommandSender {
    /// Success means queued or coalesced, not yet applied. A disconnected
    /// receiver is reported even for stop and cancel.
    pub fn try_send(&self, command: AppCommand) -> Result<(), TrySendError<AppCommand>> {
        let (slot, id) = match command {
            AppCommand::StopRecording(id) => (&self.controls.stop, id),
            AppCommand::CancelRecording(id) => (&self.controls.cancel, id),
            _ => {
                return self
                    .sender
                    .try_send(Message::Command(
                        command,
                        self.controls.last_cancelled.load(Ordering::Acquire),
                    ))
                    .map_err(|err| match err {
                        TrySendError::Full(_) => TrySendError::Full(command),
                        TrySendError::Disconnected(_) => TrySendError::Disconnected(command),
                    });
            }
        };
        // IDs increase within one state owner. A late release from an older
        // session cannot overwrite a newer release. Zero means no request.
        slot.fetch_max(id.get(), Ordering::Release);
        match self.sender.try_send(Message::Wake) {
            // A full channel already guarantees a wakeup. The receiver checks
            // both slots after dequeueing, before processing ordinary traffic.
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err(TrySendError::Disconnected(command)),
        }
    }
}

impl CommandReceiver {
    /// Wait for one applicable command on the core thread. Only accepted
    /// transitions reach the service router. None means all producers have
    /// disconnected and queued work has drained. Stale controls are ignored.
    pub fn dispatch_next(
        &mut self,
        state: &mut AppState,
        route: impl FnOnce(CommandOutcome, &AppState),
    ) -> Option<Result<(), CommandError>> {
        self.dispatch_next_with(state, |state, command| state.apply_command(command), route)
    }

    /// Like [`Self::dispatch_next`], but lets the core owner route accepted
    /// commands through a session-scoped workflow such as
    /// `TranscriptWorkflow` before publishing state. The apply callback runs
    /// exactly once for the dequeued command.
    pub fn dispatch_next_with(
        &mut self,
        state: &mut AppState,
        mut apply: impl FnMut(&mut AppState, AppCommand) -> Result<CommandOutcome, CommandError>,
        route: impl FnOnce(CommandOutcome, &AppState),
    ) -> Option<Result<(), CommandError>> {
        let command = loop {
            if self.pending.is_none() {
                match self.receiver.recv().ok()? {
                    Message::Command(command, epoch) => self.pending = Some((command, epoch)),
                    Message::Wake => {}
                }
            }
            let cancel = self.controls.cancel.swap(0, Ordering::Acquire);
            let stop = self.controls.stop.swap(0, Ordering::Acquire);
            if let Some(id) = state.active_session() {
                if cancel == id.get() {
                    // Do not revive capture from a start queued before the
                    // priority cancellation overtook ordinary traffic.
                    self.controls
                        .last_cancelled
                        .store(cancel, Ordering::Release);
                    break AppCommand::CancelRecording(id);
                }
                if stop == id.get() {
                    break AppCommand::StopRecording(id);
                }
            }
            if let Some((command, epoch)) = self.pending.take() {
                if command == AppCommand::StartRecording
                    && epoch != self.controls.last_cancelled.load(Ordering::Acquire)
                {
                    continue;
                }
                break command;
            }
        };
        Some(apply(state, command).map(|outcome| route(outcome, state)))
    }
}
