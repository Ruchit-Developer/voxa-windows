//! Commands are applied serially by the owner of the application state.
//! They describe intent, without performing capture, persistence or model I/O.

use crate::{AppState, ModelSelection, SessionId, StateError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCommand {
    /// The core allocates the ID, never the caller.
    StartRecording,
    StopRecording(SessionId),
    CancelRecording(SessionId),
    SetLiveTranscription(bool),
    /// None keeps the model resident. The dashboard offers 1, 5 or 15 minutes.
    SetIdleUnloadMinutes(Option<u16>),
    SelectModel(ModelSelection),
    LoadSelectedModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutcome {
    RecordingStarted(SessionId),
    Finalizing(SessionId),
    Cancelled(SessionId),
    SettingsUpdated,
    ModelSelected(ModelSelection),
    LoadRequested(ModelSelection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandError {
    InvalidIdleTimeout,
    State(StateError),
}

impl From<StateError> for CommandError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

impl AppState {
    pub fn live_transcription(&self) -> bool {
        self.live_transcription
    }

    pub fn idle_unload_minutes(&self) -> Option<u16> {
        self.idle_unload_minutes
    }

    /// Recording can begin before worker startup completes. Stop and cancel
    /// must name that recording. Settings and model actions are global and
    /// require an idle session so they cannot redirect in-flight work.
    pub fn apply_command(&mut self, command: AppCommand) -> Result<CommandOutcome, CommandError> {
        use AppCommand::*;
        let require_idle = |state: &AppState| match state.active_session() {
            Some(active) => Err(StateError::SessionActive { active }),
            None => Ok(()),
        };
        let outcome = match command {
            StartRecording => CommandOutcome::RecordingStarted(self.begin_recording()?),
            StopRecording(id) => {
                self.stop_recording(id)?;
                CommandOutcome::Finalizing(id)
            }
            CancelRecording(id) => {
                self.cancel_recording(id)?;
                CommandOutcome::Cancelled(id)
            }
            SetLiveTranscription(enabled) => {
                require_idle(self)?;
                self.live_transcription = enabled;
                CommandOutcome::SettingsUpdated
            }
            SetIdleUnloadMinutes(timeout) => {
                require_idle(self)?;
                if !matches!(timeout, None | Some(1 | 5 | 15)) {
                    return Err(CommandError::InvalidIdleTimeout);
                }
                self.idle_unload_minutes = timeout;
                CommandOutcome::SettingsUpdated
            }
            SelectModel(model) => {
                self.select_model(model)?;
                CommandOutcome::ModelSelected(model)
            }
            LoadSelectedModel => {
                require_idle(self)?;
                self.worker_starting()?;
                CommandOutcome::LoadRequested(self.selected_model())
            }
        };
        Ok(outcome)
    }
}
