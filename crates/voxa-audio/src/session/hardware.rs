//! Hardware-gated macOS microphone verification.
//!
//! The test adapter feeds a real microphone through ffmpeg's AVFoundation
//! input into the same portable capture queue and trigger workflow used by
//! production backends. It is `#[ignore]`d so normal test runs never open
//! hardware or require ffmpeg microphone permission.
//!
//! Run with:
//! `cargo test --locked -p voxa-audio --lib real_microphone -- --ignored --nocapture`
//!
//! Set `VOXA_TEST_MIC_INPUT` to choose another AVFoundation input (default
//! `:0`, the first audio device). Requires macOS microphone permission for the
//! terminal or test runner and an `ffmpeg` binary on `PATH`.

use super::*;
use crate::{
    CaptureBackendKind, CaptureConfig, CaptureError, CaptureFrame, CaptureSink, Frame,
    MAX_FRAME_SAMPLES, MicrophoneCapture,
};
use std::{
    io::Read,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use voxa_core::{
    AppEvent::{CaptureFinalized, Completed, Delivered},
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

/// Test-only capture backend that reads raw 16 kHz mono PCM from ffmpeg.
struct FfmpegMicrophone;

impl MicrophoneCapture for FfmpegMicrophone {
    fn kind(&self) -> CaptureBackendKind {
        // The harness opens the macOS microphone through AVFoundation.
        CaptureBackendKind::MacOsAudioQueue
    }

    fn start(
        &mut self,
        config: CaptureConfig,
        sink: CaptureSink,
    ) -> Result<CaptureSession, CaptureError> {
        config.validate()?;
        let input = std::env::var("VOXA_TEST_MIC_INPUT").unwrap_or_else(|_| ":0".into());
        let mut child = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "avfoundation",
                "-i",
                &input,
                "-vn",
                "-ar",
                &config.sample_rate_hz.to_string(),
                "-ac",
                &config.channels.to_string(),
                "-f",
                "s16le",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| CaptureError::HardwareUnavailable)?;
        let mut stdout = child.stdout.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            CaptureError::HardwareUnavailable
        })?;
        let bytes_per_frame = config.frame_samples * usize::from(config.channels) * 2;
        let (sender, receiver) = mpsc::channel::<Vec<i16>>();
        let reader = thread::Builder::new()
            .name("voxa-hardware-mic-reader".into())
            .spawn(move || {
                let mut raw = vec![0u8; bytes_per_frame];
                while stdout.read_exact(&mut raw).is_ok() {
                    let samples: Vec<i16> = raw
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| i16::from_le_bytes(*pair))
                        .collect();
                    if sender.send(samples).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| {
                let _ = child.kill();
                let _ = child.wait();
                CaptureError::HardwareUnavailable
            })?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let child = Arc::new(std::sync::Mutex::new(child));
        let child_thread = child.clone();
        let capture = thread::Builder::new()
            .name("voxa-hardware-mic".into())
            .spawn(move || {
                let frame_duration = config.frame_duration();
                let mut sequence = 0u64;
                loop {
                    if thread_stop.load(Ordering::Acquire) {
                        break;
                    }
                    match receiver.recv_timeout(Duration::from_millis(50)) {
                        Ok(samples) => {
                            let mut frame = Frame {
                                data: [0; MAX_FRAME_SAMPLES],
                                len: samples.len().min(MAX_FRAME_SAMPLES),
                            };
                            frame.data[..frame.len].copy_from_slice(&samples[..frame.len]);
                            let timestamp = frame_duration.saturating_mul(sequence as u32);
                            sink.offer(CaptureFrame {
                                frame,
                                sequence,
                                timestamp,
                            });
                            sequence = sequence.saturating_add(1);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                if let Ok(mut child) = child_thread.lock() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                drop(receiver);
                let _ = reader.join();
            })
            .map_err(|_| {
                if let Ok(mut child) = child.lock() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                CaptureError::HardwareUnavailable
            })?;
        Ok(CaptureSession {
            stop,
            thread: Some(capture),
        })
    }
}

struct Harness {
    state: AppState,
    controller: TriggerController,
    recorder: AudioRecorder<FfmpegMicrophone>,
    recording: Option<Recording>,
}

impl Harness {
    fn new() -> Self {
        Self {
            state: AppState::default(),
            controller: TriggerController::new(TriggerConfig::default()),
            recorder: AudioRecorder::new(FfmpegMicrophone),
            recording: None,
        }
    }

    fn route(&mut self, outcomes: Vec<TriggerOutcome>) -> Vec<CaptureFrame> {
        let mut drained = Vec::new();
        for outcome in outcomes {
            let result = outcome.result.expect("trigger command accepted");
            match result {
                CommandOutcome::RecordingStarted(session) => {
                    let recording = self
                        .recorder
                        .start(&Granted, &InputSelection::SystemDefault)
                        .expect("real microphone capture starts");
                    assert_eq!(recording.session().get(), session.get());
                    self.recording = Some(recording);
                }
                CommandOutcome::Finalizing(session) => {
                    let recording = self.recording.take().expect("active recording");
                    assert_eq!(recording.session().get(), session.get());
                    self.recorder
                        .stop(recording.session())
                        .expect("active recording stops");
                    while let Ok(Some(frame)) = recording.try_recv() {
                        drained.push(frame);
                    }
                }
                other => panic!("unexpected trigger outcome {other:?}"),
            }
        }
        drained
    }

    fn read_frames(&self, count: usize, timeout: Duration) -> Vec<CaptureFrame> {
        let recording = self.recording.as_ref().expect("recording active");
        let deadline = Instant::now() + timeout;
        let mut frames = Vec::with_capacity(count);
        while frames.len() < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out reading real microphone");
            let frame = recording
                .recv_timeout(remaining)
                .expect("real microphone delivers frames");
            assert_eq!(frame.len(), MAX_FRAME_SAMPLES);
            frames.push(frame);
        }
        frames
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
#[ignore = "requires ffmpeg, macOS microphone permission and real audio hardware"]
fn real_microphone_short_taps_repeated_toggles_and_long_hold() {
    let mut harness = Harness::new();

    // A short push-to-talk tap must not open the microphone at all.
    assert!(
        harness
            .controller
            .handle(TriggerAction::Press, Duration::ZERO, &mut harness.state)
            .is_empty()
    );
    let outcomes = harness.controller.handle(
        TriggerAction::Release,
        Duration::from_millis(60),
        &mut harness.state,
    );
    assert!(outcomes.is_empty());
    assert!(harness.recording.is_none());
    assert!(!harness.recorder.is_recording());

    // Repeated hands-free toggles start and stop the real microphone.
    let mut session_ids = Vec::new();
    for cycle in 0..2u64 {
        let at = Duration::from_secs(cycle * 10);
        let outcomes = harness
            .controller
            .handle(TriggerAction::Toggle, at, &mut harness.state);
        harness.route(outcomes);
        let session = harness.state.active_session().expect("recording active");
        session_ids.push(session);
        let frames = harness.read_frames(3, Duration::from_secs(10));
        assert!(
            frames
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence)
        );
        assert!(frames.iter().all(|frame| frame.len() == MAX_FRAME_SAMPLES));

        let outcomes = harness.controller.handle(
            TriggerAction::Toggle,
            at + Duration::from_millis(500),
            &mut harness.state,
        );
        let drained = harness.route(outcomes);
        assert!(frames.len() + drained.len() >= 3);
        assert_eq!(
            harness.state.recording(),
            RecordingState::Finalizing { session }
        );
        harness.complete(session);
    }
    assert!(session_ids[1] > session_ids[0]);

    // A long hold stays recording past a simulated ten minutes while real
    // microphone frames continue to arrive without overflow.
    assert!(
        harness
            .controller
            .handle(
                TriggerAction::Press,
                Duration::from_secs(30),
                &mut harness.state
            )
            .is_empty()
    );
    let outcomes = harness
        .controller
        .tick(Duration::from_millis(30_120), &mut harness.state);
    harness.route(outcomes);
    let session = harness.state.active_session().expect("long hold active");
    let mut last = None;
    let mut count = 0usize;
    while count < 20 {
        let frame = harness.read_frames(1, Duration::from_secs(10)).remove(0);
        if let Some(previous) = last {
            assert!(frame.sequence > previous);
        }
        last = Some(frame.sequence);
        count += 1;
    }
    assert!(
        harness
            .controller
            .tick(Duration::from_secs(630), &mut harness.state)
            .is_empty()
    );
    assert_eq!(
        harness.state.recording(),
        RecordingState::Recording { session }
    );
    let outcomes = harness.controller.handle(
        TriggerAction::Release,
        Duration::from_secs(630),
        &mut harness.state,
    );
    // Releasing after the hold deadline stops exactly once.
    assert_eq!(outcomes.len(), 1);
    harness.route(outcomes);
    assert_eq!(
        harness.state.recording(),
        RecordingState::Finalizing { session }
    );
    harness.complete(session);
}
