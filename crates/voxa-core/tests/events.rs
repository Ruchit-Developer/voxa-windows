use voxa_core::{
    AppCommand::*, AppError, AppEvent::*, AppState, CommandOutcome, InputChange, RecordingState,
    SessionId,
};

fn start(state: &mut AppState) -> SessionId {
    let CommandOutcome::RecordingStarted(session) = state.apply_command(StartRecording).unwrap()
    else {
        panic!()
    };
    session
}

fn preview(session: SessionId, sequence: u64) -> voxa_core::AppEvent {
    Partial {
        session,
        sequence,
        text: "synthetic".into(),
    }
}

fn complete(session: SessionId) -> voxa_core::AppEvent {
    Completed {
        session,
        text: "synthetic".into(),
    }
}

#[test]
fn capture_then_ordered_previews_then_exactly_one_final() {
    let mut state = AppState::default();
    state.apply_command(SetLiveTranscription(true)).unwrap();
    let id = start(&mut state);
    assert!(state.accept_event(preview(id, 1)).is_none());
    assert!(state.accept_event(RecordingStarted(id)).is_some());
    assert!(state.accept_event(complete(id)).is_none());
    assert!(state.accept_event(preview(id, 0)).is_none());
    assert!(matches!(
        state.accept_event(preview(id, 3)),
        Some(Partial { sequence: 3, .. })
    ));
    assert!(state.accept_event(RecordingStarted(id)).is_none());
    for sequence in [2, 3] {
        assert!(state.accept_event(preview(id, sequence)).is_none());
    }
    state.apply_command(StopRecording(id)).unwrap();
    assert!(state.accept_event(preview(id, 4)).is_none());
    assert!(state.accept_event(complete(id)).is_none());
    assert!(matches!(
        state.accept_event(CaptureFinalized(id)),
        Some(CaptureFinalized(value)) if value == id
    ));
    assert!(
        matches!(state.accept_event(complete(id)),Some(Completed{session,text}) if session == id && text == "synthetic")
    );
    assert_eq!(
        state.recording(),
        RecordingState::Delivering { session: id }
    );
    assert!(state.accept_event(complete(id)).is_none());
    assert!(matches!(
        state.accept_event(Delivered(id)),
        Some(Delivered(value)) if value == id
    ));
    assert!(state.accept_event(Delivered(id)).is_none());
    assert_eq!(state.recording(), RecordingState::Idle);
}

#[test]
fn cancelled_results_cannot_affect_the_next_session() {
    let mut state = AppState::default();
    state.apply_command(SetLiveTranscription(true)).unwrap();
    let old = start(&mut state);
    state.accept_event(RecordingStarted(old)).unwrap();
    state.accept_event(preview(old, 9)).unwrap();
    state.apply_command(StopRecording(old)).unwrap();
    state.apply_command(CancelRecording(old)).unwrap();
    assert!(state.accept_event(complete(old)).is_none());

    let new = start(&mut state);
    state.accept_event(RecordingStarted(new)).unwrap();
    assert!(state.accept_event(preview(old, 10)).is_none());
    state.accept_event(preview(new, 1)).unwrap();
    state.apply_command(StopRecording(new)).unwrap();
    let before = state.clone();
    assert!(state.accept_event(complete(old)).is_none());
    assert!(state.accept_event(CaptureFinalized(old)).is_none());
    assert!(state.accept_event(Delivered(old)).is_none());
    assert!(
        state
            .accept_event(Failed {
                session: old,
                error: AppError::TranscriptionFailed
            })
            .is_none()
    );
    assert_eq!(state, before);
    assert!(state.accept_event(CaptureFinalized(new)).is_some());
    assert!(state.accept_event(complete(new)).is_some());
    assert!(state.accept_event(complete(old)).is_none());
    assert!(state.accept_event(Delivered(new)).is_some());
}

#[test]
fn device_notifications_do_not_end_recording_but_capture_failure_does() {
    let mut state = AppState::default();
    let id = start(&mut state);
    let before = state.clone();
    for change in [
        InputChange::Connected,
        InputChange::DefaultChanged,
        InputChange::Disconnected,
    ] {
        assert!(
            matches!(state.accept_event(InputChanged(change)), Some(InputChanged(value)) if value == change)
        );
    }
    assert_eq!(state, before);
    state
        .accept_event(Failed {
            session: id,
            error: AppError::CaptureFailed,
        })
        .unwrap();
    assert!(state.accept_event(RecordingStarted(id)).is_none());
    assert!(state.accept_event(complete(id)).is_none());
    assert_eq!(state.error(), Some(AppError::CaptureFailed));
    assert_eq!(state.recording(), RecordingState::Idle);
}

#[test]
fn preview_off_still_allows_batch_completion() {
    let mut state = AppState::default();
    let id = start(&mut state);
    state.accept_event(RecordingStarted(id)).unwrap();
    assert!(state.accept_event(preview(id, 1)).is_none());
    state.apply_command(StopRecording(id)).unwrap();
    assert!(matches!(
        state.accept_event(CaptureFinalized(id)),
        Some(CaptureFinalized(value)) if value == id
    ));
    assert!(state.accept_event(complete(id)).is_some());
    assert!(matches!(
        state.accept_event(Delivered(id)),
        Some(Delivered(value)) if value == id
    ));
    assert_eq!(state.recording(), RecordingState::Idle);
}
