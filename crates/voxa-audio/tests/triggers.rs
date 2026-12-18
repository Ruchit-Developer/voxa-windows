//! End-to-end push-to-talk and hands-free trigger routing into the main-process
//! audio recorder. Uses the deterministic test-signal backend, so no
//! microphone, model or user data is opened.

use std::time::Duration;
use voxa_audio::{
    AudioRecorder, CaptureFrame, InputSelection, RecorderState, SessionError, TestSignalBackend,
};
use voxa_core::{
    AppEvent::{CaptureFinalized, Completed, Delivered, RecordingStarted as EventRecordingStarted},
    AppState, CommandOutcome, RecordingState, SessionId,
    trigger::{TriggerAction, TriggerConfig, TriggerController, TriggerOutcome},
};
use voxa_platform::{Authorization, Permission, Permissions, Unavailable};

struct Granted;

impl Permissions for Granted {
    fn authorization(&self, _: Permission) -> Result<Authorization, Unavailable> {
        Ok(Authorization::Granted)
    }

    fn request_permission(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

struct Harness {
    state: AppState,
    controller: TriggerController,
    recorder: AudioRecorder<TestSignalBackend>,
    recording: Option<voxa_audio::Recording>,
}

impl Harness {
    fn new(backend: TestSignalBackend, config: TriggerConfig) -> Self {
        Self::with_recorder(AudioRecorder::new(backend), config)
    }

    fn with_recorder(recorder: AudioRecorder<TestSignalBackend>, config: TriggerConfig) -> Self {
        Self {
            state: AppState::default(),
            controller: TriggerController::new(config),
            recorder,
            recording: None,
        }
    }

    fn route(&mut self, outcomes: Vec<TriggerOutcome>) -> Vec<CaptureFrame> {
        let mut drained = Vec::new();
        for outcome in outcomes {
            let result = outcome.result.expect("trigger commands are accepted");
            match result {
                CommandOutcome::RecordingStarted(session) => {
                    assert!(self.recording.is_none());
                    let recording = self
                        .recorder
                        .start(&Granted, &InputSelection::SystemDefault)
                        .expect("granted capture starts");
                    assert_eq!(recording.session().get(), session.get());
                    assert!(
                        self.state
                            .accept_event(EventRecordingStarted(session))
                            .is_some()
                    );
                    self.recording = Some(recording);
                }
                CommandOutcome::Finalizing(session) => {
                    let recording = self.recording.take().expect("a recording is active");
                    assert_eq!(recording.session().get(), session.get());
                    self.recorder
                        .stop(recording.session())
                        .expect("active recording stops");
                    assert_eq!(self.recorder.state(), RecorderState::Idle);
                    while let Ok(Some(frame)) = recording.try_recv() {
                        drained.push(frame);
                    }
                    assert_eq!(
                        recording.try_recv(),
                        Err(SessionError::Ended {
                            session: recording.session()
                        })
                    );
                }
                other => panic!("unexpected trigger outcome {other:?}"),
            }
        }
        drained
    }

    fn recording(&self) -> &voxa_audio::Recording {
        self.recording.as_ref().expect("a recording is active")
    }

    fn complete(&mut self, session: SessionId) {
        assert!(self.state.accept_event(CaptureFinalized(session)).is_some());
        assert!(
            self.state
                .accept_event(Completed {
                    session,
                    text: "synthetic".into(),
                })
                .is_some()
        );
        assert!(self.state.accept_event(Delivered(session)).is_some());
        assert_eq!(self.state.recording(), RecordingState::Idle);
    }
}

#[test]
fn short_hold_taps_do_not_open_the_recorder() {
    let backend = TestSignalBackend::new().continuous();
    let mut harness = Harness::new(backend, TriggerConfig::hold());

    let outcomes = harness
        .controller
        .handle(TriggerAction::Press, ms(0), &mut harness.state);
    assert!(outcomes.is_empty());
    assert!(!harness.recorder.is_recording());

    // Short of the 120 ms hold threshold: no session and no microphone tap.
    let outcomes = harness
        .controller
        .handle(TriggerAction::Release, ms(80), &mut harness.state);
    assert!(outcomes.is_empty());
    assert_eq!(harness.state.recording(), RecordingState::Idle);
    assert_eq!(harness.recorder.state(), RecorderState::Idle);
    assert!(harness.recording.is_none());
}

#[test]
fn short_tap_in_tap_mode_toggles_recording_through_the_recorder() {
    let backend = TestSignalBackend::new().continuous().with_interval(ms(1));
    let mut harness = Harness::new(backend, TriggerConfig::tap());

    // A very short press/release is a tap in Tap mode.
    assert!(
        harness
            .controller
            .handle(TriggerAction::Press, ms(0), &mut harness.state)
            .is_empty()
    );
    let outcomes = harness
        .controller
        .handle(TriggerAction::Release, ms(5), &mut harness.state);
    let drained = harness.route(outcomes);
    assert!(drained.is_empty());
    let recording = harness.recording();
    assert_eq!(recording.session().get(), 1);
    let first = recording
        .recv_timeout(Duration::from_secs(1))
        .expect("test signal delivers a frame");
    assert_eq!(first.sequence, 0);
    std::thread::sleep(ms(20));

    let outcomes = harness
        .controller
        .handle(TriggerAction::Release, ms(10), &mut harness.state);
    // A stray release without a press is ignored.
    assert!(outcomes.is_empty());
    let outcomes = harness
        .controller
        .handle(TriggerAction::Press, ms(20), &mut harness.state);
    assert!(outcomes.is_empty());
    let outcomes = harness
        .controller
        .handle(TriggerAction::Release, ms(25), &mut harness.state);
    let drained = harness.route(outcomes);
    assert!(!drained.is_empty());
    assert_eq!(
        harness.state.recording(),
        RecordingState::Finalizing {
            session: harness.state.active_session().unwrap()
        }
    );
}

#[test]
fn repeated_hands_free_toggles_cycle_cleanly() {
    let backend = TestSignalBackend::new().continuous().with_interval(ms(1));
    let mut harness = Harness::new(backend, TriggerConfig::default());

    for cycle in 0..8u64 {
        let at = ms(cycle * 5_000);
        let outcomes = harness
            .controller
            .handle(TriggerAction::Toggle, at, &mut harness.state);
        let drained = harness.route(outcomes);
        assert!(drained.is_empty());
        let session = harness.state.active_session().expect("recording is active");
        assert_eq!(session.get(), cycle + 1);

        let first = harness
            .recording()
            .recv_timeout(Duration::from_secs(2))
            .expect("test signal delivers a frame");
        assert_eq!(first.sequence, 0);
        std::thread::sleep(ms(20));

        let outcomes =
            harness
                .controller
                .handle(TriggerAction::Toggle, at + ms(500), &mut harness.state);
        let drained = harness.route(outcomes);
        assert!(!drained.is_empty());
        assert!(
            drained
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence)
        );
        assert_eq!(
            harness.state.recording(),
            RecordingState::Finalizing { session }
        );
        assert_eq!(harness.recorder.state(), RecorderState::Idle);

        // Extra toggles while finalizing neither restart nor corrupt capture.
        let outcomes =
            harness
                .controller
                .handle(TriggerAction::Toggle, at + ms(501), &mut harness.state);
        assert!(outcomes.is_empty());
        assert!(!harness.recorder.is_recording());

        harness.complete(session);
    }
}

#[test]
fn long_hold_records_continuous_audio_beyond_three_minutes() {
    const FRAMES: u64 = 4_500; // 4500 * 40 ms = 180 seconds.
    let backend = TestSignalBackend::new()
        .with_frames(FRAMES)
        .with_interval(Duration::ZERO);
    let mut harness = Harness::with_recorder(
        AudioRecorder::new(backend).with_queue_capacity(FRAMES as usize),
        TriggerConfig::default(),
    );

    assert!(
        harness
            .controller
            .handle(TriggerAction::Press, ms(0), &mut harness.state)
            .is_empty()
    );
    let outcomes = harness.controller.tick(ms(120), &mut harness.state);
    let drained = harness.route(outcomes);
    assert!(drained.is_empty());
    let session = harness.state.active_session().unwrap();
    assert_eq!(session.get(), 1);

    // Trigger time advances without a duration limit while capture continues.
    for minute in [3u64, 10, 60] {
        let outcomes = harness
            .controller
            .tick(Duration::from_secs(minute * 60), &mut harness.state);
        assert!(outcomes.is_empty());
        assert_eq!(
            harness.state.recording(),
            RecordingState::Recording { session }
        );
        assert_eq!(harness.state.active_session(), Some(session));
    }

    let recording = harness.recording();
    let mut last_sequence = None;
    let mut last_timestamp = Duration::ZERO;
    for expected in 0..FRAMES {
        let frame = recording
            .recv_timeout(Duration::from_secs(5))
            .expect("queued synthetic audio is intact");
        assert_eq!(frame.sequence, expected);
        assert_eq!(frame.timestamp, Duration::from_millis(expected * 40));
        if let Some(previous) = last_sequence {
            assert!(expected > previous);
        }
        last_sequence = Some(expected);
        last_timestamp = frame.timestamp;
    }
    assert_eq!(last_sequence, Some(FRAMES - 1));
    assert_eq!(last_timestamp, Duration::from_secs(180) - ms(40));

    let metrics = recording.metrics();
    assert_eq!(metrics.offered_frames, FRAMES);
    assert_eq!(metrics.queued_frames, FRAMES);
    assert_eq!(metrics.dropped_frames, 0);
    assert!(metrics.is_intact());
    let recording_id = harness
        .recorder
        .active_session()
        .expect("recorder still owns the long session");
    assert_eq!(
        harness.recorder.state(),
        RecorderState::Recording {
            session: recording_id
        }
    );

    // Releasing after the long hold stops the session once.
    let outcomes = harness.controller.handle(
        TriggerAction::Release,
        Duration::from_secs(10 * 60),
        &mut harness.state,
    );
    let drained = harness.route(outcomes);
    assert!(drained.is_empty());
    assert_eq!(
        harness.state.recording(),
        RecordingState::Finalizing { session }
    );
    assert_eq!(harness.recorder.state(), RecorderState::Idle);
}
