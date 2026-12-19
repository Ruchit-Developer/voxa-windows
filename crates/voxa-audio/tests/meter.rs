//! Bounded-rate live input meter and waveform fixtures.
//!
//! All audio is synthesized in memory. These tests open no microphone, model
//! or speech worker.

use std::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};
use voxa_audio::{
    AudioRecorder, CLIPPING_SAMPLE_THRESHOLD, CaptureError, CaptureFrame, InputMeter,
    InputSelection, MAX_FRAME_SAMPLES, MAX_METER_INTERVAL, MAX_WAVEFORM_BINS, MIN_METER_INTERVAL,
    MeterConfig, MeterPublisher, MeterReading, RecorderState, SessionError, TestSignalBackend,
    capture_queue_with_meter,
};
use voxa_core::Frame;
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

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn noop_waker() -> &'static Waker {
    Waker::noop()
}

fn frame(sequence: u64, amplitude: i16) -> CaptureFrame {
    let mut data = [0; MAX_FRAME_SAMPLES];
    data.fill(amplitude);
    CaptureFrame {
        frame: Frame {
            data,
            len: MAX_FRAME_SAMPLES,
        },
        sequence,
        timestamp: Duration::from_millis(sequence * 40),
    }
}

#[test]
fn meter_configuration_is_validated_before_any_audio_is_accepted() {
    for config in [
        MeterConfig {
            sample_rate_hz: 0,
            ..MeterConfig::default()
        },
        MeterConfig {
            sample_rate_hz: 7_999,
            ..MeterConfig::default()
        },
        MeterConfig {
            sample_rate_hz: 192_001,
            ..MeterConfig::default()
        },
        MeterConfig {
            update_interval: Duration::ZERO,
            ..MeterConfig::default()
        },
        MeterConfig {
            update_interval: MIN_METER_INTERVAL - ms(1),
            ..MeterConfig::default()
        },
        MeterConfig {
            update_interval: MAX_METER_INTERVAL + ms(1),
            ..MeterConfig::default()
        },
        MeterConfig {
            waveform_bins: 0,
            ..MeterConfig::default()
        },
        MeterConfig {
            waveform_bins: MAX_WAVEFORM_BINS + 1,
            ..MeterConfig::default()
        },
    ] {
        assert_eq!(config.validate(), Err(CaptureError::InvalidConfiguration));
        assert!(InputMeter::new(config).is_err());
    }
    assert_eq!(MeterConfig::canonical(), MeterConfig::default());
    assert!(InputMeter::new(MeterConfig::canonical()).is_ok());
    assert!(
        InputMeter::new(MeterConfig {
            update_interval: MIN_METER_INTERVAL,
            waveform_bins: 1,
            ..MeterConfig::default()
        })
        .is_ok()
    );
    assert!(
        InputMeter::new(MeterConfig {
            update_interval: MAX_METER_INTERVAL,
            waveform_bins: MAX_WAVEFORM_BINS,
            ..MeterConfig::default()
        })
        .is_ok()
    );

    let mut recorder =
        AudioRecorder::new(TestSignalBackend::new()).with_meter_config(MeterConfig {
            update_interval: Duration::ZERO,
            ..MeterConfig::default()
        });
    assert_eq!(
        recorder
            .start(&Granted, &InputSelection::SystemDefault)
            .err(),
        Some(SessionError::Capture(CaptureError::InvalidConfiguration))
    );
    assert_eq!(recorder.state(), RecorderState::Idle);
    // A valid retry starts at session 1, proving the failed start consumed no ID.
    recorder = recorder.with_meter_config(MeterConfig::default());
    let recording = recorder
        .start(&Granted, &InputSelection::SystemDefault)
        .expect("valid meter config starts");
    assert_eq!(recording.session().get(), 1);
    recorder.stop(recording.session()).unwrap();
}

#[test]
fn silence_reads_zero_level_waveform_and_no_clipping() {
    let config = MeterConfig::default(); // 50 ms = 800 samples, 32 bins.
    let mut meter = InputMeter::new(config).unwrap();
    let mut readings = Vec::new();
    for sequence in 0..4 {
        readings.extend(meter.push_frame(&frame(sequence, 0)));
    }
    assert_eq!(readings.len(), 3);
    for (index, reading) in readings.iter().enumerate() {
        assert_eq!(reading.sequence, index as u64 + 1);
        assert_eq!(reading.timestamp, ms((index as u64 + 1) * 50));
        assert_eq!(reading.sample_count, 800);
        assert_eq!(reading.peak, 0.0);
        assert_eq!(reading.rms, 0.0);
        assert!(!reading.clipping);
        assert_eq!(reading.clipped_samples, 0);
        assert!(reading.is_silent());
        assert_eq!(reading.waveform.len(), config.waveform_bins);
        assert!(reading.waveform.iter().all(|&value| value == 0.0));
    }
    // Partial tail is not published as an extra reading; flush can finalize it.
    let partial = meter.flush(ms(160)).expect("partial window flushes");
    assert_eq!(partial.sequence, 4);
    assert_eq!(partial.timestamp, ms(160));
    assert_eq!(partial.sample_count, 160);
    assert!(partial.is_silent());
    assert_eq!(meter.flush(ms(160)), None);
}

#[test]
fn clipping_is_flagged_and_cleared_on_the_next_window() {
    let mut meter = InputMeter::new(MeterConfig::default()).unwrap();
    let mut samples = vec![0i16; 1_600]; // Two 800-sample windows.
    samples[0] = i16::MIN;
    samples[1] = i16::MAX;
    samples[2] = -i16::from_ne_bytes(CLIPPING_SAMPLE_THRESHOLD.to_ne_bytes());
    let readings = meter.push_samples(&samples, Duration::ZERO);
    assert_eq!(readings.len(), 2);

    let clipped = &readings[0];
    assert_eq!(clipped.sequence, 1);
    assert_eq!(clipped.timestamp, ms(50));
    assert_eq!(clipped.peak, 1.0);
    assert!(clipped.clipping);
    assert_eq!(clipped.clipped_samples, 3);
    assert!(!clipped.is_silent());
    assert_eq!(clipped.waveform[0], 1.0);
    assert!(clipped.waveform[1..].iter().all(|&value| value == 0.0));

    let quiet = &readings[1];
    assert_eq!(quiet.sequence, 2);
    assert_eq!(quiet.timestamp, ms(100));
    assert_eq!(quiet.peak, 0.0);
    assert_eq!(quiet.rms, 0.0);
    assert!(!quiet.clipping);
    assert_eq!(quiet.clipped_samples, 0);
    assert!(quiet.is_silent());

    // Near-full-scale audio below the clipping threshold is loud but unclipped.
    let near_full = vec![32_000i16; 800];
    let reading = meter.push_samples(&near_full, ms(100)).remove(0);
    assert!(reading.peak > 0.97 && reading.peak < 1.0);
    assert!(!reading.clipping);
    assert_eq!(reading.clipped_samples, 0);
}

#[test]
fn waveform_bins_follow_amplitude_within_each_window() {
    let config = MeterConfig {
        update_interval: ms(100), // 1600 samples, 32 bins of 50 samples.
        waveform_bins: 32,
        ..MeterConfig::default()
    };
    let mut meter = InputMeter::new(config).unwrap();
    let mut samples = Vec::with_capacity(1600);
    samples.extend(std::iter::repeat_n(8_192i16, 800)); // 0.25
    samples.extend(std::iter::repeat_n(16_384i16, 800)); // 0.50
    let readings = meter.push_samples(&samples, Duration::ZERO);
    assert_eq!(readings.len(), 1);
    let reading = &readings[0];
    assert_eq!(reading.sample_count, 1600);
    assert!((reading.peak - 0.5).abs() < 1e-6);
    let expected_rms = ((0.25f32 * 0.25 + 0.5 * 0.5) / 2.0).sqrt();
    assert!((reading.rms - expected_rms).abs() < 1e-6);
    for bin in &reading.waveform[..16] {
        assert!(
            (*bin - 0.25).abs() < 1e-6,
            "unexpected first-half bin {bin}"
        );
    }
    for bin in &reading.waveform[16..] {
        assert!(
            (*bin - 0.5).abs() < 1e-6,
            "unexpected second-half bin {bin}"
        );
    }
}

#[test]
fn publication_rate_is_bounded_by_audio_time_not_frame_or_ui_rate() {
    let mut meter = InputMeter::new(MeterConfig {
        update_interval: ms(50),
        ..MeterConfig::default()
    })
    .unwrap();
    let mut readings = Vec::new();
    // 10 seconds of 40 ms frames = 250 frames.
    for sequence in 0..250u64 {
        readings.extend(meter.push_frame(&frame(sequence, 4_000)));
    }
    assert_eq!(readings.len(), 200);
    assert_eq!(readings.capacity(), 256);
    for (index, reading) in readings.iter().enumerate() {
        assert_eq!(reading.sequence, index as u64 + 1);
        assert_eq!(reading.timestamp, ms((index as u64 + 1) * 50));
        assert_eq!(reading.sample_count, 800);
        assert!(!reading.clipping);
        assert!(reading.peak > 0.12 && reading.peak < 0.13);
        assert!(reading.rms > 0.12 && reading.rms < 0.13);
    }
    // 10 seconds at 50 ms intervals cannot exceed 200 readings, regardless of
    // how rapidly frames were supplied or how slowly a UI reads them.
    assert!(readings.len() <= 10_000 / 50);
}

#[test]
fn publisher_coalesces_a_slow_subscriber_to_the_latest_reading() {
    let publisher = MeterPublisher::new();
    let source = publisher.source();
    let mut subscription = source.subscribe();
    let waker = noop_waker();
    let mut context = Context::from_waker(waker);
    let mut pending = Box::pin(subscription.changed());
    assert!(matches!(pending.as_mut().poll(&mut context), Poll::Pending));

    // Publish many readings while the subscriber never polls.
    let started = Instant::now();
    for sequence in 1..=100u64 {
        publisher.publish(MeterReading {
            sequence,
            timestamp: ms(sequence * 50),
            peak: 0.5,
            rms: 0.25,
            clipping: false,
            clipped_samples: 0,
            sample_count: 800,
            waveform: vec![0.5; 32],
        });
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    drop(pending);

    // The slow subscriber wakes once and sees only the newest reading; the
    // earlier 99 updates were coalesced rather than queued.
    let first = subscription
        .changed()
        .now_or_never()
        .expect("latest reading is immediately available");
    let first = first.expect("publisher is open");
    assert_eq!(first.sequence, 100);
    assert_eq!(first.timestamp, ms(5_000));
    assert_eq!(source.latest().unwrap().sequence, 100);

    let mut again = Box::pin(subscription.changed());
    assert!(matches!(again.as_mut().poll(&mut context), Poll::Pending));
    drop(again);
    drop(publisher);
    let closed = subscription
        .changed()
        .now_or_never()
        .expect("closed publisher resolves");
    assert_eq!(closed, None);
}

trait NowOrNever: Future + Sized {
    fn now_or_never(self) -> Option<Self::Output>;
}

impl<F: Future> NowOrNever for F {
    fn now_or_never(self) -> Option<Self::Output> {
        let waker = noop_waker();
        let mut context = Context::from_waker(waker);
        let mut future = pin!(self);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => Some(output),
            Poll::Pending => None,
        }
    }
}

#[test]
fn stalled_recording_queue_and_slow_ui_do_not_stop_meter_publication() {
    let config = MeterConfig::default();
    // Capacity four frames while 25 frames (one second) arrive. The receiver
    // is never drained, so most frames are dropped from the audio queue, but
    // the meter is updated from every offered frame before queue acceptance.
    let (sink, receiver, source) = capture_queue_with_meter(4, config).unwrap();
    let mut subscription = source.subscribe();
    let waker = noop_waker();
    let mut context = Context::from_waker(waker);
    let mut pending = Box::pin(subscription.changed());
    assert!(matches!(pending.as_mut().poll(&mut context), Poll::Pending));

    let started = Instant::now();
    for sequence in 0..25u64 {
        sink.offer(frame(sequence, 4_000));
    }
    let elapsed = started.elapsed();
    let metrics = sink.metrics();
    assert_eq!(metrics.queued_frames, 4);
    assert_eq!(metrics.dropped_frames, 21);
    assert_eq!(metrics.offered_frames, 25);
    assert!(!metrics.is_intact());
    assert!(metrics.max_offer_duration < ms(50));
    assert!(
        elapsed < Duration::from_secs(1),
        "metering delayed offers for {elapsed:?}"
    );

    drop(pending);
    let latest = subscription
        .changed()
        .now_or_never()
        .expect("latest reading available")
        .expect("publisher open");
    assert_eq!(latest.sequence, 20);
    assert_eq!(latest.timestamp, Duration::from_secs(1));
    assert!(latest.peak > 0.12 && latest.peak < 0.13);
    assert_eq!(source.latest().unwrap().sequence, 20);
    assert_eq!(receiver.metrics().queue_depth, 4);
    assert!(sink.meter_source().is_some());
}

#[test]
fn slow_meter_subscriber_never_delays_recording_frames() {
    let mut recorder = AudioRecorder::new(
        TestSignalBackend::new()
            .with_frames(25)
            .with_interval(Duration::ZERO),
    )
    .with_queue_capacity(64)
    .with_meter_config(MeterConfig::default());
    let recording = recorder
        .start(&Granted, &InputSelection::SystemDefault)
        .expect("recording starts");
    let source = recording.meter_source();

    let started = Instant::now();
    let mut sequences = Vec::new();
    for _ in 0..25 {
        let frame = recording
            .recv_timeout(Duration::from_secs(1))
            .expect("captured frame is delivered");
        sequences.push(frame.sequence);
    }
    assert_eq!(sequences, (0..25u64).collect::<Vec<_>>());
    assert!(started.elapsed() < Duration::from_secs(1));
    let metrics = recording.metrics();
    assert_eq!(metrics.offered_frames, 25);
    assert_eq!(metrics.dropped_frames, 0);
    assert!(metrics.is_intact());
    assert!(metrics.max_offer_duration < ms(50));

    // The UI never polled the meter while audio was passing; it now reads only
    // the latest bounded-rate reading from the full second of audio.
    let latest = source.latest().expect("meter published readings");
    assert_eq!(latest.sequence, 20);
    assert_eq!(latest.timestamp, Duration::from_secs(1));
    assert_eq!(recording.latest_meter().unwrap().sequence, 20);
    let mut subscription = source.subscribe();
    let first = subscription
        .changed()
        .now_or_never()
        .expect("latest reading available")
        .expect("publisher open");
    assert_eq!(first.sequence, 20);
    recorder.stop(recording.session()).unwrap();
    // The publisher closes once the capture thread releases the sink. The
    // final reading remains readable.
    assert_eq!(
        subscription
            .changed()
            .now_or_never()
            .expect("closed publisher resolves"),
        None
    );
    assert_eq!(source.latest().unwrap().sequence, 20);
}
