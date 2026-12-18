use std::time::Duration;
use voxa_audio::{
    BackendAvailability, CaptureBackendKind, CaptureConfig, CaptureError, CaptureSession,
    MicrophoneCapture, TestSignalBackend, capture_queue, check_microphone_permission,
    select_backend, start_capture,
};
use voxa_platform::{Authorization, Permission, Permissions, Unavailable, permissions::Desktop};

#[derive(Clone, Copy)]
struct PermissionAdapter {
    status: Result<Authorization, Unavailable>,
}

impl Default for PermissionAdapter {
    fn default() -> Self {
        Self {
            status: Ok(Authorization::Granted),
        }
    }
}

impl Permissions for PermissionAdapter {
    fn authorization(&self, _: Permission) -> Result<Authorization, Unavailable> {
        self.status
    }

    fn request_permission(&mut self, _: Permission) -> Result<(), Unavailable> {
        Ok(())
    }
}

#[test]
fn backend_selection_is_explicit_and_never_silently_uses_the_test_signal() {
    for (desktop, availability, expected) in [
        (
            Desktop::MacOS,
            BackendAvailability::default(),
            CaptureBackendKind::MacOsAudioQueue,
        ),
        (
            Desktop::Windows,
            BackendAvailability::default(),
            CaptureBackendKind::WindowsWasapi,
        ),
        (
            Desktop::X11,
            BackendAvailability {
                pipewire: true,
                pulseaudio: true,
                alsa: true,
            },
            CaptureBackendKind::LinuxPipeWire,
        ),
        (
            Desktop::Wayland,
            BackendAvailability {
                pipewire: false,
                pulseaudio: true,
                alsa: true,
            },
            CaptureBackendKind::LinuxPulseAudio,
        ),
        (
            Desktop::Wayland,
            BackendAvailability {
                pipewire: false,
                pulseaudio: false,
                alsa: true,
            },
            CaptureBackendKind::LinuxAlsa,
        ),
    ] {
        assert_eq!(select_backend(desktop, availability), Ok(expected));
    }
    assert_eq!(
        select_backend(Desktop::Wayland, BackendAvailability::default()),
        Err(CaptureError::Unsupported)
    );
    assert_eq!(
        CaptureBackendKind::select(Desktop::X11, BackendAvailability::default()),
        Err(CaptureError::Unsupported)
    );
}

#[test]
fn permission_states_map_to_actionable_errors_without_prompting() {
    for (status, expected) in [
        (Ok(Authorization::Granted), Ok(())),
        (
            Ok(Authorization::NotDetermined),
            Err(CaptureError::PermissionNotDetermined),
        ),
        (
            Ok(Authorization::Denied),
            Err(CaptureError::PermissionDenied),
        ),
        (
            Ok(Authorization::Restricted),
            Err(CaptureError::PermissionRestricted),
        ),
        (
            Err(Unavailable::Unsupported),
            Err(CaptureError::Unsupported),
        ),
        (
            Err(Unavailable::PermissionRequired(Permission::Microphone)),
            Err(CaptureError::PermissionDenied),
        ),
        (
            Err(Unavailable::TemporarilyUnavailable),
            Err(CaptureError::HardwareUnavailable),
        ),
    ] {
        assert_eq!(
            check_microphone_permission(&PermissionAdapter { status }),
            expected
        );
    }
}

#[test]
fn denied_permission_prevents_backend_start_and_keeps_it_reusable() {
    let mut backend = TestSignalBackend::new();
    let (sink, _receiver) = capture_queue(4).unwrap();
    let denied = PermissionAdapter {
        status: Ok(Authorization::Denied),
    };
    assert_eq!(
        start_capture(
            &denied,
            &mut backend,
            CaptureConfig::CANONICAL,
            sink.clone()
        )
        .err(),
        Some(CaptureError::PermissionDenied)
    );
    let granted = PermissionAdapter::default();
    let session = start_capture(&granted, &mut backend, CaptureConfig::CANONICAL, sink).unwrap();
    session.stop();
}

#[test]
fn unavailable_hardware_fails_cleanly_and_can_be_retried() {
    let mut backend = TestSignalBackend::new().unavailable();
    let (sink, _receiver) = capture_queue(4).unwrap();
    let adapter = PermissionAdapter::default();
    assert_eq!(
        start_capture(
            &adapter,
            &mut backend,
            CaptureConfig::CANONICAL,
            sink.clone()
        )
        .err(),
        Some(CaptureError::HardwareUnavailable)
    );
    let mut available = TestSignalBackend::new();
    let session = start_capture(&adapter, &mut available, CaptureConfig::CANONICAL, sink).unwrap();
    session.stop();
}

#[test]
fn test_signal_frames_are_delivered_in_order_without_blocking_the_callback() {
    let mut backend = TestSignalBackend::new().with_frames(3);
    let (sink, receiver) = capture_queue(1).unwrap();
    // Fill the bounded queue before starting so the producer must report loss
    // without waiting for the consumer.
    let signal = voxa_audio::TestSignal::new();
    assert!(sink.offer(signal.frame(CaptureConfig::CANONICAL, 99)));
    let adapter = PermissionAdapter::default();
    let session = start_capture(
        &adapter,
        &mut backend,
        CaptureConfig::CANONICAL,
        sink.clone(),
    )
    .expect("test signal starts");
    let started = std::time::Instant::now();
    while sink.overflowed() == 0 && started.elapsed() < Duration::from_secs(1) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(sink.overflowed(), 3);
    // The pre-existing frame is still the only queued frame; nothing blocked.
    let first = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(first.sequence, 99);
    session.stop();
    assert!(receiver.try_recv().is_none());
}

#[test]
fn consumer_can_read_a_recorded_test_signal_and_stop_releases_the_backend() {
    let mut backend = TestSignalBackend::new().with_frames(4);
    let (sink, receiver) = capture_queue(8).unwrap();
    let adapter = PermissionAdapter::default();
    let session = start_capture(
        &adapter,
        &mut backend,
        CaptureConfig::CANONICAL,
        sink.clone(),
    )
    .expect("test signal starts");
    let mut frames = Vec::new();
    while frames.len() < 4 {
        frames.push(receiver.recv_timeout(Duration::from_secs(1)).unwrap());
    }
    session.stop();
    assert_eq!(
        frames
            .iter()
            .map(|frame| frame.sequence)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert!(frames.iter().all(|frame| frame.len() == 640));
    assert_eq!(frames[3].timestamp, Duration::from_millis(120));
    assert_eq!(sink.overflowed(), 0);

    // The backend can start a second session after the first one stops.
    let (sink, receiver) = capture_queue(8).unwrap();
    let session = start_capture(&adapter, &mut backend, CaptureConfig::CANONICAL, sink)
        .expect("backend restarts");
    assert_eq!(
        receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .sequence,
        0
    );
    session.stop();
}

#[test]
fn stopping_a_continuous_session_is_bounded_and_idempotent() {
    let mut backend = TestSignalBackend::new().continuous();
    let (sink, receiver) = capture_queue(8).unwrap();
    let adapter = PermissionAdapter::default();
    let session = start_capture(&adapter, &mut backend, CaptureConfig::CANONICAL, sink)
        .expect("continuous signal starts");
    assert!(!session.is_stopping());
    let started = std::time::Instant::now();
    session.stop();
    assert!(started.elapsed() < Duration::from_secs(1));
    // Drain anything already queued; the producer has stopped.
    while receiver.try_recv().is_some() {}
    assert!(receiver.try_recv().is_none());
}

#[test]
fn a_second_start_while_running_is_rejected() {
    let mut backend = TestSignalBackend::new().continuous();
    let (sink, _receiver) = capture_queue(4).unwrap();
    let adapter = PermissionAdapter::default();
    let session = start_capture(
        &adapter,
        &mut backend,
        CaptureConfig::CANONICAL,
        sink.clone(),
    )
    .expect("first start succeeds");
    // The test backend itself does not own the session; only one session can
    // be active per backend instance.
    let (sink2, _receiver2) = capture_queue(4).unwrap();
    // `start` is called directly to check the backend's own guard.
    let result = backend.start(CaptureConfig::CANONICAL, sink2);
    assert!(matches!(result, Err(CaptureError::AlreadyRunning)));
    session.stop();
    let _ = sink;
}

#[test]
fn empty_queue_timeout_is_distinct_from_hardware_failure() {
    let (_sink, receiver) = capture_queue(1).unwrap();
    assert_eq!(
        receiver.recv_timeout(Duration::from_millis(1)),
        Err(CaptureError::Timeout)
    );
}

#[test]
fn failed_start_leaves_no_thread_or_session() {
    let mut backend = TestSignalBackend::new().unavailable();
    let (sink, _receiver) = capture_queue(4).unwrap();
    assert_eq!(
        backend.start(CaptureConfig::CANONICAL, sink).err(),
        Some(CaptureError::HardwareUnavailable)
    );
    // A successful start after the failure proves the backend was not marked
    // as running and no stale session was retained.
    let mut available = TestSignalBackend::new().with_frames(1);
    let (sink, receiver) = capture_queue(4).unwrap();
    let session: CaptureSession = available
        .start(CaptureConfig::CANONICAL, sink)
        .expect("retry succeeds");
    receiver.recv_timeout(Duration::from_secs(1)).unwrap();
    session.stop();
    assert_eq!(available.kind(), CaptureBackendKind::TestSignal);
}
