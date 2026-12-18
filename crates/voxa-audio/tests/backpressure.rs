//! Downstream backpressure coverage for bounded capture queues.
//!
//! These tests stall the consumer and measure callback responsiveness, queue
//! depth and dropped frames through the public metrics API. They use the
//! deterministic test signal backend and open no microphone.

use std::{
    thread,
    time::{Duration, Instant},
};
use voxa_audio::{
    AudioRecorder, CaptureConfig, CaptureSink, InputSelection, OverflowPolicy, TestSignal,
    TestSignalBackend, capture_queue,
};
use voxa_platform::{Authorization, Permission, Permissions, Unavailable};

#[derive(Clone, Copy)]
struct PermissionAdapter;

impl Permissions for PermissionAdapter {
    fn authorization(&self, _: Permission) -> Result<Authorization, Unavailable> {
        Ok(Authorization::Granted)
    }

    fn request_permission(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
}

#[test]
fn stalled_consumer_bounds_queue_and_measures_nonblocking_callbacks() {
    let capacity = 8;
    let (sink, receiver) = capture_queue(capacity).unwrap();
    let signal = TestSignal::new();

    for sequence in 0..capacity as u64 {
        assert!(sink.offer(signal.frame(CaptureConfig::CANONICAL, sequence)));
    }
    let filled = sink.metrics();
    assert_eq!(filled.capacity, capacity);
    assert_eq!(filled.queue_depth, capacity);
    assert_eq!(filled.peak_queue_depth, capacity);
    assert_eq!(filled.offered_frames, capacity as u64);
    assert_eq!(filled.queued_frames, capacity as u64);
    assert_eq!(filled.dropped_frames, 0);
    assert!(filled.is_intact());

    // Stall the consumer and keep offering frames from the callback side.
    let dropped_attempts = 5_000u64;
    let started = Instant::now();
    for sequence in capacity as u64..(capacity as u64 + dropped_attempts) {
        assert!(!sink.offer(signal.frame(CaptureConfig::CANONICAL, sequence)));
    }
    let stalled_for = started.elapsed();
    let stalled = sink.metrics();
    assert_eq!(stalled.queue_depth, capacity);
    assert_eq!(stalled.peak_queue_depth, capacity);
    assert_eq!(stalled.queued_frames, capacity as u64);
    assert_eq!(dropped_attempts, stalled.dropped_frames);
    assert_eq!(stalled.offered_frames, capacity as u64 + dropped_attempts);
    assert!(!stalled.is_intact());
    assert_eq!(sink.overflowed(), stalled.dropped_frames);
    assert_eq!(
        CaptureSink::OVERFLOW_POLICY,
        OverflowPolicy::DropNewestReportLoss
    );
    // A full queue must fail immediately instead of waiting for the stalled
    // consumer. The thresholds are deliberately generous for slow CI hosts.
    assert!(
        stalled_for < Duration::from_secs(1),
        "{dropped_attempts} offers took {stalled_for:?} while the consumer was stalled"
    );
    assert!(
        stalled.max_offer_duration < Duration::from_millis(50),
        "slowest offer took {:?}",
        stalled.max_offer_duration
    );
    eprintln!(
        "stalled consumer: {} offers in {:?}, max offer {:?}, queue depth {}/{}, peak {}, dropped {}",
        stalled.offered_frames,
        stalled_for,
        stalled.max_offer_duration,
        stalled.queue_depth,
        stalled.capacity,
        stalled.peak_queue_depth,
        stalled.dropped_frames
    );

    // Drop-newest preserves the earliest queued frames in contiguous order, so
    // the caller can see exactly where the gap starts.
    for sequence in 0..capacity as u64 {
        let frame = receiver.try_recv().expect("queued frame remains");
        assert_eq!(frame.sequence, sequence);
        assert_eq!(frame.len(), CaptureConfig::CANONICAL.frame_samples);
        assert_eq!(frame.timestamp, Duration::from_millis(sequence * 40));
        assert_eq!(
            frame.samples(),
            signal.frame(CaptureConfig::CANONICAL, sequence).samples()
        );
    }
    assert!(receiver.try_recv().is_none());
    let drained = receiver.metrics();
    assert_eq!(drained.queue_depth, 0);
    assert_eq!(drained.peak_queue_depth, capacity);
    assert_eq!(drained.dropped_frames, dropped_attempts);
}

#[test]
fn disconnected_consumer_is_reported_as_loss() {
    let (sink, receiver) = capture_queue(2).unwrap();
    let signal = TestSignal::new();
    drop(receiver);
    assert!(!sink.offer(signal.frame(CaptureConfig::CANONICAL, 0)));
    let metrics = sink.metrics();
    assert_eq!(metrics.offered_frames, 1);
    assert_eq!(metrics.queued_frames, 0);
    assert_eq!(metrics.dropped_frames, 1);
    assert_eq!(metrics.queue_depth, 0);
    assert!(!metrics.is_intact());
}

#[test]
fn recording_reports_loss_and_preserves_queued_audio_when_consumer_stalls() {
    let capacity = 4;
    let mut recorder = AudioRecorder::new(
        TestSignalBackend::new()
            .continuous()
            .with_interval(Duration::ZERO),
    )
    .with_queue_capacity(capacity);
    let recording = recorder
        .start(&PermissionAdapter, &InputSelection::SystemDefault)
        .unwrap();

    // Stall the consumer until the producer reports sustained loss.
    let deadline = Instant::now() + Duration::from_secs(3);
    while recording.overflowed() < 1_000 {
        assert!(
            Instant::now() < deadline,
            "producer did not report loss while the consumer was stalled"
        );
        thread::sleep(Duration::from_millis(2));
    }

    let stalled = recording.metrics();
    assert_eq!(stalled.capacity, capacity);
    assert_eq!(stalled.queue_depth, capacity);
    assert_eq!(stalled.peak_queue_depth, capacity);
    assert_eq!(stalled.queued_frames, capacity as u64);
    assert!(stalled.dropped_frames >= 1_000);
    assert_eq!(
        stalled.offered_frames,
        stalled.queued_frames + stalled.dropped_frames
    );
    assert!(!stalled.is_intact());
    assert!(!recording.is_intact());
    assert!(
        stalled.max_offer_duration < Duration::from_millis(50),
        "slowest callback offer took {:?}",
        stalled.max_offer_duration
    );
    eprintln!(
        "stalled recording: queued {}, dropped {}, peak depth {}/{}, max offer {:?}",
        stalled.queued_frames,
        stalled.dropped_frames,
        stalled.peak_queue_depth,
        stalled.capacity,
        stalled.max_offer_duration
    );

    // Stop releases the input while preserving the intact prefix in order.
    recorder.stop(recording.session()).unwrap();
    let released = recording.metrics();
    assert!(released.dropped_frames >= stalled.dropped_frames);
    assert_eq!(released.dropped_frames, recording.overflowed());
    assert!(!released.is_intact());
    for sequence in 0..capacity as u64 {
        let frame = recording
            .try_recv()
            .expect("stopped recording preserves queued audio")
            .expect("queued frame is available");
        assert_eq!(frame.sequence, sequence);
    }
    assert_eq!(
        recording.try_recv(),
        Err(voxa_audio::SessionError::Ended {
            session: recording.session()
        })
    );
    let drained = recording.metrics();
    assert_eq!(drained.queue_depth, 0);
    assert_eq!(drained.peak_queue_depth, capacity);
    assert_eq!(drained.dropped_frames, released.dropped_frames);

    // A cancelled recording keeps reporting the loss too.
    let mut recorder = AudioRecorder::new(
        TestSignalBackend::new()
            .continuous()
            .with_interval(Duration::ZERO),
    )
    .with_queue_capacity(1);
    let recording = recorder
        .start(&PermissionAdapter, &InputSelection::SystemDefault)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while recording.overflowed() == 0 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    recorder.cancel(recording.session()).unwrap();
    assert!(recording.overflowed() > 0);
    assert!(!recording.is_intact());
    assert!(matches!(
        recording.try_recv(),
        Err(voxa_audio::SessionError::Ended { .. })
    ));
}
