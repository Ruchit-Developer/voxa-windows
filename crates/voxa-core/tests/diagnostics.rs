use voxa_core::{AppCommand, AppError, AppEvent, AppState, Diagnostic};

#[test]
fn accepted_failures_keep_the_session_after_state_resets() {
    let mut state = AppState::default();
    for (error, code, action) in [
        (AppError::WorkerUnavailable, "worker_unavailable", "Reload"),
        (AppError::ModelUnavailable, "model_unavailable", "Select"),
        (AppError::CaptureFailed, "capture_failed", "microphone"),
        (
            AppError::TranscriptionFailed,
            "transcription_failed",
            "record again",
        ),
        (AppError::DeliveryBlocked, "delivery_blocked", "destination"),
    ] {
        let session = state.begin_recording().unwrap();
        let event = state
            .accept_event(AppEvent::Failed { session, error })
            .unwrap();
        assert_eq!(state.active_session(), None);
        let diagnostic = event.diagnostic().unwrap();
        assert_eq!(diagnostic.session(), Some(session));
        assert_eq!(diagnostic.code(), code);
        assert!(diagnostic.user_message().contains(action));
        // Exact allowlist for capture, recognition and clipboard delivery failures.
        let expected = format!("failure code={code} session={}", session.get());
        assert_eq!(diagnostic.to_string(), expected);
        assert_eq!(format!("{diagnostic:?}"), expected);
    }
}

#[test]
fn transcript_events_have_no_default_diagnostic() {
    let mut state = AppState::default();
    let session = state.begin_recording().unwrap();
    let text = "synthetic transcript\ncode=forged".to_owned();
    assert!(
        AppEvent::Partial {
            session,
            sequence: 1,
            text: text.clone()
        }
        .diagnostic()
        .is_none()
    );
    assert!(AppEvent::Completed { session, text }.diagnostic().is_none());
}

#[test]
fn stale_command_correlates_to_the_rejected_session_and_settings_are_global() {
    let mut state = AppState::default();
    let invalid = state
        .apply_command(AppCommand::SetIdleUnloadMinutes(Some(99)))
        .unwrap_err();
    let diagnostic = Diagnostic::from(invalid);
    assert_eq!(diagnostic.session(), None);
    assert_eq!(diagnostic.to_string(), "failure code=invalid_idle_timeout");
    assert!(diagnostic.user_message().contains("15 minutes"));
    let old = state.begin_recording().unwrap();
    state.cancel_recording(old).unwrap();
    let current = state.begin_recording().unwrap();
    let stale = state
        .apply_command(AppCommand::StopRecording(old))
        .unwrap_err();
    let diagnostic = Diagnostic::from(stale);
    assert_eq!(diagnostic.session(), Some(old));
    assert_eq!(diagnostic.code(), "stale_session");
    assert_eq!(state.active_session(), Some(current));
}
