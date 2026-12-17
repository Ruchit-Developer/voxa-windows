use voxa_core::{
    AppCommand::*, AppState, CommandError, CommandOutcome::*, ModelSelection, StateError,
    WorkerReadiness,
};

#[test]
fn commands_preserve_session_identity_and_reject_late_cancel() {
    let mut state = AppState::default();
    let RecordingStarted(id) = state.apply_command(StartRecording).unwrap() else {
        panic!()
    };
    assert_eq!(state.apply_command(StopRecording(id)), Ok(Finalizing(id)));
    for command in [
        StartRecording,
        StopRecording(id),
        SetLiveTranscription(true),
        SetIdleUnloadMinutes(Some(5)),
        SelectModel(ModelSelection::WhisperBase),
        LoadSelectedModel,
    ] {
        let before = state.clone();
        assert!(matches!(
            state.apply_command(command),
            Err(CommandError::State(_))
        ));
        assert_eq!(state, before);
    }
    assert_eq!(state.apply_command(CancelRecording(id)), Ok(Cancelled(id)));
    let RecordingStarted(next) = state.apply_command(StartRecording).unwrap() else {
        panic!()
    };
    for command in [CancelRecording(id), StopRecording(id)] {
        assert_eq!(
            state.apply_command(command),
            Err(CommandError::State(StateError::StaleSession {
                active: Some(next),
                received: id
            }))
        );
        assert_eq!(state.active_session(), Some(next));
    }
}

#[test]
fn settings_validate_before_mutation() {
    let mut state = AppState::default();
    assert!(!state.live_transcription());
    assert_eq!(state.idle_unload_minutes(), None);
    assert_eq!(
        state.apply_command(SetLiveTranscription(true)),
        Ok(SettingsUpdated)
    );
    for timeout in [Some(1), None, Some(15), Some(5)] {
        assert_eq!(
            state.apply_command(SetIdleUnloadMinutes(timeout)),
            Ok(SettingsUpdated)
        );
        assert_eq!(state.idle_unload_minutes(), timeout);
    }
    for minutes in [0, 2, u16::MAX] {
        assert_eq!(
            state.apply_command(SetIdleUnloadMinutes(Some(minutes))),
            Err(CommandError::InvalidIdleTimeout)
        );
        assert_eq!(state.idle_unload_minutes(), Some(5));
    }
    assert!(state.live_transcription());
}

#[test]
fn load_requests_use_the_selected_model_once() {
    let mut state = AppState::default();
    let model = ModelSelection::WhisperSmall;
    assert_eq!(
        state.apply_command(SelectModel(model)),
        Ok(ModelSelected(model))
    );
    assert_eq!(
        state.apply_command(LoadSelectedModel),
        Ok(LoadRequested(model))
    );
    assert!(state.apply_command(LoadSelectedModel).is_err());
    assert_eq!(state.worker_readiness(), WorkerReadiness::Starting);
}
