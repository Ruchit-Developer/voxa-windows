//! Shared, platform-independent contracts for Voxa.

pub mod cleanup;
mod command;
pub mod delivery;
pub mod dispatch;
pub mod ducking;
mod event;
pub mod import;
pub mod lifecycle;
pub mod media;
pub mod overlay;
pub mod preview;
pub mod protection;
pub mod recovery;
pub mod snapshot;
mod state;
pub mod transcript;
pub mod trigger;

pub use cleanup::{
    CleanupAvailability, CleanupBackend, CleanupConfig, CleanupDiagnostic, CleanupError,
    CleanupMode, CleanupOutcome, CleanupRequest, CleanupStatus, CleanupTask, MissingModelBackend,
    ModelBackendAdapter, ModelCleanupBackend, ModelDescriptor, RejectionReason, RuleBasedCleanup,
    TranscriptCleaner,
};
pub use command::{AppCommand, CommandError, CommandOutcome};
pub use delivery::{DeliveryGate, PendingDelivery};
pub use ducking::{
    DuckingControl, DuckingOutcome, DuckingTransition, PLAYBACK_STEP_TOLERANCE, PlaybackDucker,
    RestoreOutcome,
};
pub use event::{AppEvent, InputChange};
pub use import::{
    IMPORT_AUDIO_CHUNK_SAMPLES, ImportAudioChunk, ImportAudioInfo, ImportAudioSource,
    ImportBackend, ImportBackendError, ImportBackendEvent, ImportBackendRequest, ImportError,
    ImportEvent, ImportId, ImportProgress, ImportRequest, ImportWorkflow, ImportedTranscript,
    TranscriptExportFormat,
};
pub use lifecycle::{ApplicationLifecycle, ReopenAction};
pub use media::{MediaPauseOutcome, MediaPauseTransition, MediaPauser, MediaResumeOutcome};
pub use preview::{Preview, PreviewPublisher, PreviewSource, PreviewSubscription, PreviewText};
pub use protection::{BlockedDelivery, DeliveryAccess, PreviewAccess, ProtectionPolicy};
pub use recovery::{
    AttemptEvent, AttemptFailure, AttemptId, AttemptRequest, BackendError, RecoveryDiagnostics,
    RecoveryOutcome, RecoveryStatus, RecoveryWorkflow, RetainError, RetainedAudio, RetryPolicy,
    TranscriptionBackend,
};
pub use transcript::{TranscriptOutcome, TranscriptWorkflow};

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
