use voxa_core::{AppError, AppState, ModelSelection, RecordingState, StateError, WorkerReadiness};

#[test]
fn startup_defaults_without_a_window() {
    let state = AppState::default();
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.active_session(), None);
    assert_eq!(state.worker_readiness(), WorkerReadiness::NotStarted);
    assert_eq!(
        state.selected_model(),
        ModelSelection::ParakeetUnifiedEnglish
    );
    assert_eq!(state.error(), None);
}

#[test]
fn recording_lifecycle_is_deterministic_and_ids_are_unique() {
    let mut state = AppState::default();

    let first = state.begin_recording().expect("first session starts");
    assert_eq!(first.get(), 1);
    assert_eq!(
        state.recording(),
        RecordingState::Recording { session: first }
    );
    assert_eq!(state.active_session(), Some(first));

    assert_eq!(state.stop_recording(first), Ok(()));
    assert_eq!(
        state.recording(),
        RecordingState::Finalizing { session: first }
    );

    assert_eq!(state.begin_inference(first), Ok(()));
    assert_eq!(
        state.recording(),
        RecordingState::Inferring { session: first }
    );

    assert_eq!(state.begin_delivery(first), Ok(()));
    assert_eq!(
        state.recording(),
        RecordingState::Delivering { session: first }
    );

    assert_eq!(state.complete_delivery(first), Ok(()));
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.active_session(), None);

    let second = state.begin_recording().expect("second session starts");
    assert_eq!(second.get(), 2);
    assert!(second > first);
}

#[test]
fn session_ids_are_never_reused_after_cancel_or_failure() {
    let mut state = AppState::default();

    let first = state.begin_recording().unwrap();
    assert_eq!(state.cancel_recording(first), Ok(()));

    let second = state.begin_recording().unwrap();
    assert_eq!(
        state.fail_recording(second, AppError::CaptureFailed),
        Ok(())
    );
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.error(), Some(AppError::CaptureFailed));

    let third = state.begin_recording().unwrap();
    assert_eq!(third.get(), 3);
    assert_eq!(state.error(), None);
    assert_ne!(first, second);
    assert_ne!(second, third);
    assert_ne!(first, third);
}

#[test]
fn stale_results_are_rejected_without_mutating_state() {
    let mut state = AppState::default();
    let first = state.begin_recording().unwrap();
    assert_eq!(state.stop_recording(first), Ok(()));
    assert_eq!(state.cancel_recording(first), Ok(()));

    assert_eq!(
        state.complete_recording(first),
        Err(StateError::StaleSession {
            active: None,
            received: first,
        })
    );
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.error(), None);

    let second = state.begin_recording().unwrap();
    assert_eq!(
        state.fail_recording(first, AppError::TranscriptionFailed),
        Err(StateError::StaleSession {
            active: Some(second),
            received: first,
        })
    );
    assert_eq!(
        state.recording(),
        RecordingState::Recording { session: second }
    );
    assert_eq!(state.error(), None);

    assert_eq!(state.stop_recording(second), Ok(()));
    assert_eq!(state.begin_inference(second), Ok(()));
    assert_eq!(state.begin_delivery(second), Ok(()));
    assert_eq!(state.complete_recording(second), Ok(()));
    assert_eq!(
        state.complete_delivery(first),
        Err(StateError::StaleSession {
            active: None,
            received: first,
        })
    );
}

#[test]
fn invalid_phase_transitions_are_rejected_without_mutating_state() {
    let mut state = AppState::default();
    let session = state.begin_recording().unwrap();

    assert_eq!(
        state.complete_recording(session),
        Err(StateError::InvalidTransition {
            session,
            state: RecordingState::Recording { session },
        })
    );
    assert_eq!(state.recording(), RecordingState::Recording { session });

    assert_eq!(
        state.begin_recording(),
        Err(StateError::SessionActive { active: session })
    );

    assert_eq!(state.stop_recording(session), Ok(()));
    assert_eq!(
        state.stop_recording(session),
        Err(StateError::InvalidTransition {
            session,
            state: RecordingState::Finalizing { session },
        })
    );
    assert_eq!(state.recording(), RecordingState::Finalizing { session });

    assert_eq!(state.cancel_recording(session), Ok(()));
    assert_eq!(
        state.stop_recording(session),
        Err(StateError::StaleSession {
            active: None,
            received: session,
        })
    );
}

#[test]
fn failures_cancel_active_work_and_preserve_typed_error() {
    let mut state = AppState::default();
    let recording = state.begin_recording().unwrap();
    assert_eq!(
        state.fail_recording(recording, AppError::CaptureFailed),
        Ok(())
    );
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.error(), Some(AppError::CaptureFailed));

    assert_eq!(
        state.complete_recording(recording),
        Err(StateError::StaleSession {
            active: None,
            received: recording,
        })
    );
    assert_eq!(state.error(), Some(AppError::CaptureFailed));

    let finalizing = state.begin_recording().unwrap();
    assert_eq!(state.error(), None);
    assert_eq!(state.stop_recording(finalizing), Ok(()));
    assert_eq!(
        state.fail_recording(finalizing, AppError::TranscriptionFailed),
        Ok(())
    );
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.error(), Some(AppError::TranscriptionFailed));

    state.clear_error();
    assert_eq!(state.error(), None);
}

#[test]
fn model_selection_is_validated_and_resets_worker_readiness() {
    let mut state = AppState::default();
    assert_eq!(state.worker_starting(), Ok(()));
    assert_eq!(state.worker_ready(), Ok(()));

    assert_eq!(state.select_model(ModelSelection::WhisperBase), Ok(()));
    assert_eq!(state.selected_model(), ModelSelection::WhisperBase);
    assert_eq!(state.worker_readiness(), WorkerReadiness::NotStarted);

    assert_eq!(state.worker_starting(), Ok(()));
    assert_eq!(state.worker_ready(), Ok(()));
    assert_eq!(state.select_model(ModelSelection::WhisperBase), Ok(()));
    assert_eq!(state.worker_readiness(), WorkerReadiness::Ready);

    let failed = state.begin_recording().unwrap();
    assert_eq!(
        state.fail_recording(failed, AppError::CaptureFailed),
        Ok(())
    );
    assert_eq!(state.select_model(ModelSelection::WhisperBase), Ok(()));
    assert_eq!(state.error(), Some(AppError::CaptureFailed));
    assert_eq!(state.worker_readiness(), WorkerReadiness::Ready);

    let session = state.begin_recording().unwrap();
    assert_eq!(
        state.select_model(ModelSelection::Custom),
        Err(StateError::SessionActive { active: session })
    );
    assert_eq!(state.selected_model(), ModelSelection::WhisperBase);
    assert_eq!(state.worker_readiness(), WorkerReadiness::Ready);
}

#[test]
fn worker_readiness_transitions_are_validated() {
    let mut state = AppState::default();
    assert_eq!(
        state.worker_ready(),
        Err(StateError::InvalidWorkerTransition {
            from: WorkerReadiness::NotStarted,
            to: WorkerReadiness::Ready,
        })
    );
    assert_eq!(
        state.worker_unavailable(),
        Err(StateError::InvalidWorkerTransition {
            from: WorkerReadiness::NotStarted,
            to: WorkerReadiness::Unavailable,
        })
    );

    assert_eq!(state.worker_starting(), Ok(()));
    assert_eq!(
        state.worker_starting(),
        Err(StateError::InvalidWorkerTransition {
            from: WorkerReadiness::Starting,
            to: WorkerReadiness::Starting,
        })
    );
    assert_eq!(state.worker_ready(), Ok(()));
    assert_eq!(
        state.worker_starting(),
        Err(StateError::InvalidWorkerTransition {
            from: WorkerReadiness::Ready,
            to: WorkerReadiness::Starting,
        })
    );

    assert_eq!(state.worker_unavailable(), Ok(()));
    assert_eq!(state.worker_readiness(), WorkerReadiness::Unavailable);
    assert_eq!(state.error(), Some(AppError::WorkerUnavailable));
    assert_eq!(
        state.worker_ready(),
        Err(StateError::InvalidWorkerTransition {
            from: WorkerReadiness::Unavailable,
            to: WorkerReadiness::Ready,
        })
    );

    assert_eq!(state.worker_starting(), Ok(()));
    assert_eq!(state.error(), None);
    assert_eq!(state.worker_readiness(), WorkerReadiness::Starting);
    assert_eq!(state.worker_unavailable(), Ok(()));
    assert_eq!(state.worker_readiness(), WorkerReadiness::Unavailable);
    assert_eq!(state.error(), Some(AppError::WorkerUnavailable));
}
