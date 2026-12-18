use voxa_core::{
    AppCommand::*,
    AppError, AppEvent,
    AppEvent::{
        CaptureFinalized, Completed, Delivered, Failed, Partial,
        RecordingStarted as EventRecordingStarted,
    },
    AppState,
    CommandOutcome::{Cancelled, Finalizing, RecordingStarted as OutcomeRecordingStarted},
    RecordingState, SessionId, StateError,
};

#[derive(Debug, Clone, Copy)]
enum Phase {
    Recording,
    Finalizing,
    Inferring,
    Delivering,
}

const PHASES: [Phase; 4] = [
    Phase::Recording,
    Phase::Finalizing,
    Phase::Inferring,
    Phase::Delivering,
];

fn start(state: &mut AppState) -> SessionId {
    let OutcomeRecordingStarted(session) = state.apply_command(StartRecording).unwrap() else {
        panic!()
    };
    session
}

fn state_at(phase: Phase) -> (AppState, SessionId) {
    let mut state = AppState::default();
    state.apply_command(SetLiveTranscription(true)).unwrap();
    let session = start(&mut state);
    state.accept_event(EventRecordingStarted(session)).unwrap();
    state.accept_event(preview(session, 1)).unwrap();
    if matches!(phase, Phase::Recording) {
        return (state, session);
    }
    state.apply_command(StopRecording(session)).unwrap();
    if matches!(phase, Phase::Finalizing) {
        return (state, session);
    }
    state.accept_event(CaptureFinalized(session)).unwrap();
    if matches!(phase, Phase::Inferring) {
        return (state, session);
    }
    state.accept_event(complete(session)).unwrap();
    (state, session)
}

fn recording_state(phase: Phase, session: SessionId) -> RecordingState {
    match phase {
        Phase::Recording => RecordingState::Recording { session },
        Phase::Finalizing => RecordingState::Finalizing { session },
        Phase::Inferring => RecordingState::Inferring { session },
        Phase::Delivering => RecordingState::Delivering { session },
    }
}

fn preview(session: SessionId, sequence: u64) -> AppEvent {
    Partial {
        session,
        sequence,
        text: "synthetic".into(),
    }
}

fn complete(session: SessionId) -> AppEvent {
    Completed {
        session,
        text: "synthetic".into(),
    }
}

fn assert_invalid(
    state: &mut AppState,
    session: SessionId,
    current: RecordingState,
    transition: impl FnOnce(&mut AppState) -> Result<(), StateError>,
) {
    let before = state.clone();
    assert_eq!(
        transition(state),
        Err(StateError::InvalidTransition {
            session,
            state: current,
        })
    );
    assert_eq!(*state, before);
}

fn late_events(session: SessionId) -> Vec<AppEvent> {
    vec![
        EventRecordingStarted(session),
        CaptureFinalized(session),
        preview(session, u64::MAX),
        complete(session),
        Delivered(session),
        Failed {
            session,
            error: AppError::CaptureFailed,
        },
    ]
}

#[test]
fn session_advances_from_idle_through_every_phase_to_idle() {
    let mut state = AppState::default();
    assert_eq!(state.recording(), RecordingState::Idle);
    state.apply_command(SetLiveTranscription(true)).unwrap();

    let session = start(&mut state);
    assert_eq!(
        state.recording(),
        recording_state(Phase::Recording, session)
    );
    assert!(matches!(
        state.accept_event(EventRecordingStarted(session)),
        Some(EventRecordingStarted(id)) if id == session
    ));
    assert!(matches!(
        state.accept_event(preview(session, 1)),
        Some(Partial { sequence: 1, .. })
    ));

    assert_eq!(
        state.apply_command(StopRecording(session)),
        Ok(Finalizing(session))
    );
    assert_eq!(
        state.recording(),
        recording_state(Phase::Finalizing, session)
    );

    assert!(matches!(
        state.accept_event(CaptureFinalized(session)),
        Some(CaptureFinalized(id)) if id == session
    ));
    assert_eq!(
        state.recording(),
        recording_state(Phase::Inferring, session)
    );

    assert!(matches!(
        state.accept_event(complete(session)),
        Some(Completed { session: id, .. }) if id == session
    ));
    assert_eq!(
        state.recording(),
        recording_state(Phase::Delivering, session)
    );

    assert!(matches!(
        state.accept_event(Delivered(session)),
        Some(Delivered(id)) if id == session
    ));
    assert_eq!(state.recording(), RecordingState::Idle);
    assert_eq!(state.active_session(), None);
    assert_eq!(state.error(), None);
}

#[test]
fn methods_reject_invalid_transitions_without_mutating_state() {
    let mut idle = AppState::default();
    let old = idle.begin_recording().unwrap();
    idle.cancel_recording(old).unwrap();
    let before = idle.clone();
    assert_eq!(
        idle.begin_inference(old),
        Err(StateError::StaleSession {
            active: None,
            received: old,
        })
    );
    assert_eq!(idle, before);

    for phase in PHASES {
        let (mut state, session) = state_at(phase);
        let current = recording_state(phase, session);
        let before = state.clone();
        assert_eq!(
            state.begin_recording(),
            Err(StateError::SessionActive { active: session })
        );
        assert_eq!(state, before);

        match phase {
            Phase::Recording => {
                assert_invalid(&mut state, session, current, |state| {
                    state.begin_inference(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.begin_delivery(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.complete_delivery(session)
                });
            }
            Phase::Finalizing => {
                assert_invalid(&mut state, session, current, |state| {
                    state.stop_recording(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.begin_delivery(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.complete_delivery(session)
                });
            }
            Phase::Inferring => {
                assert_invalid(&mut state, session, current, |state| {
                    state.stop_recording(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.begin_inference(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.complete_delivery(session)
                });
            }
            Phase::Delivering => {
                assert_invalid(&mut state, session, current, |state| {
                    state.stop_recording(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.begin_inference(session)
                });
                assert_invalid(&mut state, session, current, |state| {
                    state.begin_delivery(session)
                });
            }
        }
        assert_eq!(state.recording(), current);
    }
}

#[test]
fn each_phase_only_accepts_its_own_transition() {
    let (mut recording, session) = state_at(Phase::Recording);
    for event in [
        CaptureFinalized(session),
        complete(session),
        Delivered(session),
    ] {
        let before = recording.clone();
        assert!(recording.accept_event(event).is_none());
        assert_eq!(recording, before);
    }

    let (mut finalizing, session) = state_at(Phase::Finalizing);
    for event in [
        EventRecordingStarted(session),
        preview(session, 2),
        complete(session),
        Delivered(session),
    ] {
        let before = finalizing.clone();
        assert!(finalizing.accept_event(event).is_none());
        assert_eq!(finalizing, before);
    }

    let (mut inferring, session) = state_at(Phase::Inferring);
    for event in [
        EventRecordingStarted(session),
        CaptureFinalized(session),
        preview(session, 2),
        Delivered(session),
    ] {
        let before = inferring.clone();
        assert!(inferring.accept_event(event).is_none());
        assert_eq!(inferring, before);
    }

    let (mut delivering, session) = state_at(Phase::Delivering);
    for event in [
        EventRecordingStarted(session),
        CaptureFinalized(session),
        preview(session, 2),
        complete(session),
    ] {
        let before = delivering.clone();
        assert!(delivering.accept_event(event).is_none());
        assert_eq!(delivering, before);
    }
}

#[test]
fn duplicate_stop_commands_are_rejected_in_every_later_phase() {
    for phase in [Phase::Finalizing, Phase::Inferring, Phase::Delivering] {
        let (mut state, session) = state_at(phase);
        let current = recording_state(phase, session);
        let before = state.clone();
        assert_eq!(
            state.apply_command(StopRecording(session)),
            Err(StateError::InvalidTransition {
                session,
                state: current,
            }
            .into())
        );
        assert_eq!(state, before);
    }

    let mut state = AppState::default();
    let old = start(&mut state);
    state.apply_command(StopRecording(old)).unwrap();
    state.apply_command(CancelRecording(old)).unwrap();
    let next = start(&mut state);
    assert_eq!(
        state.apply_command(StopRecording(old)),
        Err(StateError::StaleSession {
            active: Some(next),
            received: old,
        }
        .into())
    );
    assert_eq!(state.active_session(), Some(next));
}

#[test]
fn cancellation_at_each_phase_discards_late_results_and_revives_nothing() {
    for phase in PHASES {
        let (mut state, session) = state_at(phase);
        assert_eq!(state.error(), None);

        assert_eq!(
            state.apply_command(CancelRecording(session)),
            Ok(Cancelled(session))
        );
        assert_eq!(state.recording(), RecordingState::Idle);
        assert_eq!(state.active_session(), None);
        assert_eq!(state.error(), None);

        for event in late_events(session) {
            let before = state.clone();
            assert!(state.accept_event(event).is_none());
            assert_eq!(state, before);
        }

        let next = start(&mut state);
        assert!(next > session);
        for command in [StopRecording(session), CancelRecording(session)] {
            let before = state.clone();
            assert_eq!(
                state.apply_command(command),
                Err(StateError::StaleSession {
                    active: Some(next),
                    received: session,
                }
                .into())
            );
            assert_eq!(state, before);
        }
    }
}

#[test]
fn failure_from_each_phase_returns_to_idle_with_its_typed_error() {
    for (phase, error) in [
        (Phase::Recording, AppError::CaptureFailed),
        (Phase::Finalizing, AppError::TranscriptionFailed),
        (Phase::Inferring, AppError::WorkerUnavailable),
        (Phase::Delivering, AppError::DeliveryBlocked),
    ] {
        let (mut state, session) = state_at(phase);
        let event = Failed { session, error };
        assert!(matches!(
            state.accept_event(event),
            Some(Failed { session: id, error: retained })
                if id == session && retained == error
        ));
        assert_eq!(state.recording(), RecordingState::Idle);
        assert_eq!(state.active_session(), None);
        assert_eq!(state.error(), Some(error));

        for event in late_events(session) {
            let before = state.clone();
            assert!(state.accept_event(event).is_none());
            assert_eq!(state, before);
        }

        let next = start(&mut state);
        assert!(next > session);
        assert_eq!(state.error(), None);
        assert_eq!(
            state.recording(),
            RecordingState::Recording { session: next }
        );
    }
}
