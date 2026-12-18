//! Shared, platform-independent contracts for Voxa.

mod command;
pub mod dispatch;
mod event;
pub mod lifecycle;
pub mod overlay;
pub mod snapshot;
mod state;
pub mod trigger;

pub use command::{AppCommand, CommandError, CommandOutcome};
pub use event::{AppEvent, InputChange};
pub use lifecycle::{ApplicationLifecycle, ReopenAction};

pub use state::{
    AppError, AppState, ModelSelection, RecordingState, SessionId, StateError, WorkerReadiness,
};

/// One mono 16 kHz PCM chunk passed between capture, import and transcription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub data: [i16; 640],
    /// Valid sample count in `data`; always <= `data.len()`.
    pub len: usize,
}

mod diagnostics;
pub use diagnostics::Diagnostic;

pub mod task;
pub mod workflow;
