//! Push-to-talk and hands-free trigger workflow coverage.
//!
//! All input timing is simulated with monotonic timestamps; no clock,
//! microphone, model or window is required.

use std::time::Duration;
use voxa_core::{
    AppCommand::{CancelRecording, StartRecording, StopRecording},
    AppError,
    AppEvent::{CaptureFinalized, Completed, Delivered, Failed},
    AppState, CommandOutcome, RecordingState, SessionId,
    trigger::{
        DEFAULT_DOUBLE_TAP_WINDOW, DEFAULT_HOLD_DELAY, TriggerAction, TriggerConfig,
        TriggerController, TriggerMode, TriggerOutcome,
    },
};

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn started(outcomes: &[TriggerOutcome]) -> SessionId {
    let [outcome] = outcomes else {
        panic!("expected exactly one trigger outcome, got {outcomes:?}");
    };
    assert_eq!(outcome.command, StartRecording);
    let CommandOutcome::RecordingStarted(session) = outcome.result.expect("start was accepted")
    else {
        panic!("expected RecordingStarted, got {:?}", outcome.result);
    };
    session
}

fn stopped(outcomes: &[TriggerOutcome], session: SessionId) {
    let [outcome] = outcomes else {
        panic!("expected exactly one trigger outcome, got {outcomes:?}");
    };
    assert_eq!(outcome.command, StopRecording(session));
    assert_eq!(outcome.result, Ok(CommandOutcome::Finalizing(session)));
}

fn complete_session(state: &mut AppState, session: SessionId) {
    assert!(state.accept_event(CaptureFinalized(session)).is_some());
    assert!(
        state
            .accept_event(Completed {
                session,
                text: "synthetic".into(),
            })
            .is_some()
    );
    assert!(state.accept_event(Delivered(session)).is_some());
    assert_eq!(state.recording(), RecordingState::Idle);
}

fn tap(
    controller: &mut TriggerController,
    state: &mut AppState,
    at: Duration,
) -> Vec<TriggerOutcome> {
    assert!(
        controller
            .handle(TriggerAction::Press, at, state)
            .is_empty()
    );
    controller.handle(TriggerAction::Release, at, state)
}

#[test]
fn config_defaults_match_the_legacy_trigger_timings() {
    let config = TriggerConfig::default();
    assert_eq!(config.mode, TriggerMode::Hold);
    assert_eq!(config.hold_delay, DEFAULT_HOLD_DELAY);
    assert_eq!(config.double_tap_window, DEFAULT_DOUBLE_TAP_WINDOW);
    assert_eq!(config.hold_delay, ms(120));
    assert_eq!(config.double_tap_window, ms(380));
    assert_eq!(TriggerConfig::hold(), config);
    assert_eq!(TriggerConfig::tap().mode, TriggerMode::Tap);
    assert_eq!(TriggerConfig::double_tap().mode, TriggerMode::DoubleTap);
    assert_eq!(
        TriggerConfig::hold().with_hold_delay(ms(250)).hold_delay,
        ms(250)
    );
    assert_eq!(
        TriggerConfig::double_tap()
            .with_double_tap_window(ms(200))
            .double_tap_window,
        ms(200)
    );
}

#[test]
fn hold_starts_after_configured_delay_and_short_taps_are_ignored() {
    let mut state = AppState::default();
    let mut controller = TriggerController::new(TriggerConfig::hold().with_hold_delay(ms(250)));

    assert!(
        controller
            .handle(TriggerAction::Press, ms(0), &mut state)
            .is_empty()
    );
    assert_eq!(controller.next_deadline(), Some(ms(250)));
    assert!(controller.is_pressed());
    assert_eq!(state.recording(), RecordingState::Idle);

    // A short tap releases before the configured hold delay.
    assert!(
        controller
            .handle(TriggerAction::Release, ms(100), &mut state)
            .is_empty()
    );
    assert!(!controller.is_pressed());
    assert_eq!(controller.next_deadline(), None);
    assert_eq!(state.recording(), RecordingState::Idle);

    assert!(
        controller
            .handle(TriggerAction::Press, ms(1_000), &mut state)
            .is_empty()
    );
    assert_eq!(controller.next_deadline(), Some(ms(1_250)));
    assert!(controller.tick(ms(1_249), &mut state).is_empty());
    assert_eq!(state.recording(), RecordingState::Idle);

    let session = started(&controller.tick(ms(1_250), &mut state));
    assert_eq!(session.get(), 1);
    assert_eq!(controller.next_deadline(), None);
    assert_eq!(state.recording(), RecordingState::Recording { session });

    // Duplicate edges and timer ticks neither restart nor stop the session.
    assert!(
        controller
            .handle(TriggerAction::Press, ms(1_300), &mut state)
            .is_empty()
    );
    assert!(
        controller
            .tick(Duration::from_secs(60), &mut state)
            .is_empty()
    );
    let outcomes = controller.handle(TriggerAction::Release, ms(2_000), &mut state);
    stopped(&outcomes, session);
    assert_eq!(state.recording(), RecordingState::Finalizing { session });
    assert!(
        controller
            .handle(TriggerAction::Release, ms(2_100), &mut state)
            .is_empty()
    );
    assert!(
        controller
            .handle(TriggerAction::Press, ms(2_200), &mut state)
            .is_empty()
    );
}

#[test]
fn release_after_the_hold_deadline_advances_the_pending_start_first() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();

    assert!(
        controller
            .handle(TriggerAction::Press, ms(0), &mut state)
            .is_empty()
    );
    // The timer never fired, but the release is late enough to have started.
    let outcomes = controller.handle(TriggerAction::Release, ms(500), &mut state);
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].command, StartRecording);
    let CommandOutcome::RecordingStarted(session) = outcomes[0].result.unwrap() else {
        panic!()
    };
    assert_eq!(outcomes[1].command, StopRecording(session));
    assert_eq!(outcomes[1].result, Ok(CommandOutcome::Finalizing(session)));
    assert_eq!(state.recording(), RecordingState::Finalizing { session });

    // Releasing exactly at the deadline also counts as a completed hold.
    let mut state = AppState::default();
    assert!(
        controller
            .handle(TriggerAction::Press, ms(10), &mut state)
            .is_empty()
    );
    let outcomes = controller.handle(TriggerAction::Release, ms(130), &mut state);
    assert_eq!(outcomes.len(), 2);
    let CommandOutcome::RecordingStarted(session) = outcomes[0].result.unwrap() else {
        panic!()
    };
    assert_eq!(outcomes[1].command, StopRecording(session));
}

#[test]
fn zero_hold_delay_starts_on_press_and_stops_on_release() {
    let mut state = AppState::default();
    let mut controller =
        TriggerController::new(TriggerConfig::hold().with_hold_delay(Duration::ZERO));

    let outcomes = controller.handle(TriggerAction::Press, ms(0), &mut state);
    let session = started(&outcomes);
    assert_eq!(controller.next_deadline(), None);

    let outcomes = controller.handle(TriggerAction::Release, ms(5), &mut state);
    stopped(&outcomes, session);
}

#[test]
fn tap_mode_toggles_on_each_release() {
    let mut state = AppState::default();
    let mut controller = TriggerController::new(TriggerConfig::tap());

    assert!(
        controller
            .handle(TriggerAction::Press, ms(0), &mut state)
            .is_empty()
    );
    assert!(
        controller
            .handle(TriggerAction::Press, ms(1), &mut state)
            .is_empty()
    );
    let session = started(&controller.handle(TriggerAction::Release, ms(5), &mut state));
    assert_eq!(session.get(), 1);

    let outcomes = tap(&mut controller, &mut state, ms(10));
    stopped(&outcomes, session);

    // A tap during processing is not a new session and cannot stop a phase
    // that has already moved past recording.
    assert!(tap(&mut controller, &mut state, ms(25)).is_empty());
    complete_session(&mut state, session);

    let next = started(&tap(&mut controller, &mut state, ms(30)));
    assert!(next > session);
}

#[test]
fn double_tap_toggles_only_inside_the_configured_window() {
    let mut state = AppState::default();
    let mut controller =
        TriggerController::new(TriggerConfig::double_tap().with_double_tap_window(ms(200)));

    // A single tap does nothing.
    assert!(tap(&mut controller, &mut state, ms(10)).is_empty());
    assert_eq!(state.recording(), RecordingState::Idle);

    // A second release beyond the window starts a fresh first-tap window.
    assert!(tap(&mut controller, &mut state, ms(211)).is_empty());
    let session = started(&tap(&mut controller, &mut state, ms(410)));
    assert_eq!(session.get(), 1);

    // A double tap while recording stops the same session.
    assert!(tap(&mut controller, &mut state, ms(500)).is_empty());
    let outcomes = tap(&mut controller, &mut state, ms(600));
    stopped(&outcomes, session);

    // After delivery the next double-tap starts a new session.
    complete_session(&mut state, session);
    assert!(tap(&mut controller, &mut state, ms(1_000)).is_empty());
    let next = started(&tap(&mut controller, &mut state, ms(1_200)));
    assert!(next > session);
}

#[test]
fn toggle_action_starts_and_stops_only_its_own_session() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();

    let session = started(&controller.handle(TriggerAction::Toggle, ms(0), &mut state));
    assert_eq!(session.get(), 1);
    assert_eq!(state.recording(), RecordingState::Recording { session });

    // Repeated toggles are applied in order. A toggle during finalization is
    // ignored rather than starting an overlapping session.
    let outcomes = controller.handle(TriggerAction::Toggle, ms(10_000), &mut state);
    stopped(&outcomes, session);
    assert!(
        controller
            .handle(TriggerAction::Toggle, ms(10_001), &mut state)
            .is_empty()
    );
    complete_session(&mut state, session);

    let next = started(&controller.handle(TriggerAction::Toggle, ms(10_002), &mut state));
    assert!(next > session);
}

#[test]
fn hold_and_toggle_triggers_do_not_stop_each_others_sessions() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();

    // A hands-free toggle starts recording; holding the primary trigger while
    // busy does not start a session, and its release cannot stop the toggle.
    let toggle_session = started(&controller.handle(TriggerAction::Toggle, ms(0), &mut state));
    assert!(
        controller
            .handle(TriggerAction::Press, ms(10), &mut state)
            .is_empty()
    );
    assert!(controller.tick(ms(130), &mut state).is_empty());
    assert!(
        controller
            .handle(TriggerAction::Release, ms(200), &mut state)
            .is_empty()
    );
    assert_eq!(
        state.recording(),
        RecordingState::Recording {
            session: toggle_session
        }
    );
    stopped(
        &controller.handle(TriggerAction::Toggle, ms(300), &mut state),
        toggle_session,
    );
    complete_session(&mut state, toggle_session);

    // The reverse direction: toggle cannot stop a held push-to-talk session.
    assert!(
        controller
            .handle(TriggerAction::Press, ms(1_000), &mut state)
            .is_empty()
    );
    let hold_session = started(&controller.tick(ms(1_120), &mut state));
    assert!(
        controller
            .handle(TriggerAction::Toggle, ms(1_150), &mut state)
            .is_empty()
    );
    assert_eq!(
        state.recording(),
        RecordingState::Recording {
            session: hold_session
        }
    );
    stopped(
        &controller.handle(TriggerAction::Release, ms(1_200), &mut state),
        hold_session,
    );
}

#[test]
fn repeated_toggle_cycles_allocate_new_session_ids() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();
    let mut previous = 0;

    for cycle in 0..64u64 {
        let now = ms(cycle * 20_000);
        let session = started(&controller.handle(TriggerAction::Toggle, now, &mut state));
        assert_eq!(session.get(), previous + 1);
        previous = session.get();
        assert_eq!(state.recording(), RecordingState::Recording { session });

        // Repeated toggles during finalization do not disturb the session.
        stopped(
            &controller.handle(TriggerAction::Toggle, now + ms(500), &mut state),
            session,
        );
        assert!(
            controller
                .handle(TriggerAction::Toggle, now + ms(501), &mut state)
                .is_empty()
        );
        complete_session(&mut state, session);
    }
    assert_eq!(previous, 64);
}

#[test]
fn long_recordings_remain_active_without_a_duration_limit() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();

    assert!(
        controller
            .handle(TriggerAction::Press, ms(0), &mut state)
            .is_empty()
    );
    let session = started(&controller.tick(ms(120), &mut state));

    for minute in [1u64, 10, 60, 180, 24 * 60] {
        let now = Duration::from_secs(minute * 60);
        assert!(controller.tick(now, &mut state).is_empty());
        assert_eq!(state.recording(), RecordingState::Recording { session });
    }

    let outcomes = controller.handle(
        TriggerAction::Release,
        Duration::from_secs(24 * 60 * 60),
        &mut state,
    );
    stopped(&outcomes, session);
}

#[test]
fn cancellation_and_failure_clear_stale_trigger_ownership() {
    for fail in [false, true] {
        let mut state = AppState::default();
        let mut controller = TriggerController::default();

        assert!(
            controller
                .handle(TriggerAction::Press, ms(0), &mut state)
                .is_empty()
        );
        let first = started(&controller.tick(ms(120), &mut state));
        if fail {
            assert!(
                state
                    .accept_event(Failed {
                        session: first,
                        error: AppError::CaptureFailed,
                    })
                    .is_some()
            );
        } else {
            assert_eq!(
                state.apply_command(CancelRecording(first)),
                Ok(CommandOutcome::Cancelled(first))
            );
        }
        assert_eq!(state.recording(), RecordingState::Idle);

        // Starting a new hands-free session after the hold ends must not be
        // stopped by the old key release.
        let second = started(&controller.handle(TriggerAction::Toggle, ms(200), &mut state));
        assert!(second > first);
        assert!(
            controller
                .handle(TriggerAction::Release, ms(300), &mut state)
                .is_empty()
        );
        assert_eq!(
            state.recording(),
            RecordingState::Recording { session: second }
        );
        stopped(
            &controller.handle(TriggerAction::Toggle, ms(400), &mut state),
            second,
        );
    }
}

#[test]
fn external_phase_changes_never_emit_invalid_commands() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();

    assert!(
        controller
            .handle(TriggerAction::Press, ms(0), &mut state)
            .is_empty()
    );
    let session = started(&controller.tick(ms(120), &mut state));
    // Another shared-workflow action stops the session while the key is held.
    assert_eq!(
        state.apply_command(StopRecording(session)),
        Ok(CommandOutcome::Finalizing(session))
    );
    assert!(
        controller
            .handle(TriggerAction::Release, ms(500), &mut state)
            .is_empty()
    );
    assert_eq!(state.recording(), RecordingState::Finalizing { session });

    // Every emitted outcome is accepted by the shared state machine.
    let mut state = AppState::default();
    let mut controller = TriggerController::new(TriggerConfig::tap());
    let session = started(&controller.handle(TriggerAction::Toggle, ms(0), &mut state));
    let outcomes = controller.handle(TriggerAction::Toggle, ms(1), &mut state);
    stopped(&outcomes, session);
    assert_eq!(state.recording(), RecordingState::Finalizing { session });
}

#[test]
fn reconfigure_clears_pending_timing() {
    let mut state = AppState::default();
    let mut controller = TriggerController::default();
    assert!(
        controller
            .handle(TriggerAction::Press, ms(0), &mut state)
            .is_empty()
    );
    assert_eq!(controller.next_deadline(), Some(ms(120)));

    controller.set_config(TriggerConfig::tap());
    assert_eq!(controller.next_deadline(), None);
    assert!(controller.tick(ms(500), &mut state).is_empty());
    assert_eq!(state.recording(), RecordingState::Idle);

    // The stale release after reconfiguration is ignored; a fresh tap works.
    assert!(
        controller
            .handle(TriggerAction::Release, ms(500), &mut state)
            .is_empty()
    );
    let outcomes = tap(&mut controller, &mut state, ms(600));
    let session = started(&outcomes);
    assert_eq!(session.get(), 1);
}
