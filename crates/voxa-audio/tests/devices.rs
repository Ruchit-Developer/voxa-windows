use std::time::Duration;
use voxa_audio::{
    CaptureConfig, CaptureError, InputDevice, InputDeviceId, InputDeviceProvider, InputSelection,
    InputSelectionStatus, InputSelector, MAX_DEVICE_ID_BYTES, MAX_DEVICE_NAME_BYTES,
    MAX_INPUT_DEVICES, MicrophoneCapture, TestInputDevices, TestSignalBackend, capture_queue,
    start_capture_selected,
};
use voxa_platform::{Authorization, Permission, Permissions, Unavailable};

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

fn device(id: &str, name: &str) -> InputDevice {
    InputDevice::new(InputDeviceId::new(id).unwrap(), name).unwrap()
}

struct StaticProvider(Vec<InputDevice>);

impl InputDeviceProvider for StaticProvider {
    fn list(&mut self) -> Result<Vec<InputDevice>, CaptureError> {
        Ok(self.0.clone())
    }
}

#[test]
fn offers_system_default_and_refreshes_devices_in_provider_order() {
    let builtin = device("builtin", "Built-in Microphone");
    let usb = device("usb-mic", "Studio USB");
    let mut provider = TestInputDevices::new([builtin.clone(), usb.clone()]);
    let mut selector = InputSelector::default();

    assert_eq!(selector.selection(), &InputSelection::SystemDefault);
    assert_eq!(selector.status(), InputSelectionStatus::SystemDefault);
    assert!(selector.devices().is_empty());
    assert_eq!(selector.validate_selection(), Ok(()));

    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.devices(), &[builtin.clone(), usb.clone()]);
    assert_eq!(selector.selection(), &InputSelection::SystemDefault);
    assert!(selector.selected_device().is_none());
    assert_eq!(selector.status(), InputSelectionStatus::SystemDefault);

    let headset = device("headset", "Desk Headset");
    provider.connect(headset.clone());
    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.devices(), &[builtin, usb, headset]);
}

#[test]
fn explicit_device_selection_requires_a_currently_offered_device() {
    let builtin = device("builtin", "Built-in Microphone");
    let usb = device("usb-mic", "Studio USB");
    let mut provider = TestInputDevices::new([builtin, usb.clone()]);
    let mut selector = InputSelector::default();
    selector.refresh(&mut provider).unwrap();

    let missing = device("unplugged", "Missing");
    assert_eq!(
        selector.select(InputSelection::Device(missing.id().clone())),
        Err(CaptureError::SelectedDeviceUnavailable)
    );
    assert_eq!(selector.selection(), &InputSelection::SystemDefault);

    selector
        .select(InputSelection::Device(usb.id().clone()))
        .unwrap();
    assert_eq!(
        selector.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert_eq!(selector.status(), InputSelectionStatus::Available);
    assert_eq!(selector.selected_device(), Some(&usb));
    assert_eq!(selector.validate_selection(), Ok(()));

    selector.select(InputSelection::SystemDefault).unwrap();
    assert_eq!(selector.selection(), &InputSelection::SystemDefault);
    assert!(selector.selected_device().is_none());
    assert_eq!(selector.status(), InputSelectionStatus::SystemDefault);

    assert_eq!(
        selector.select(InputSelection::Device(missing.id().clone())),
        Err(CaptureError::SelectedDeviceUnavailable)
    );
    assert_eq!(selector.selection(), &InputSelection::SystemDefault);
}

#[test]
fn unplugged_selected_device_stays_saved_but_unavailable_until_reconnected() {
    let builtin = device("builtin", "Built-in Microphone");
    let usb = device("usb-mic", "Studio USB");
    let mut provider = TestInputDevices::new([builtin.clone(), usb.clone()]);
    let mut selector = InputSelector::default();
    selector.refresh(&mut provider).unwrap();
    selector
        .select(InputSelection::Device(usb.id().clone()))
        .unwrap();

    assert!(provider.disconnect(usb.id()));
    assert!(!provider.disconnect(usb.id()));
    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.devices(), &[builtin]);
    assert_eq!(
        selector.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert!(selector.selected_device().is_none());
    assert_eq!(selector.status(), InputSelectionStatus::Disconnected);
    assert_eq!(
        selector.validate_selection(),
        Err(CaptureError::SelectedDeviceUnavailable)
    );

    let renamed = device("usb-mic", "Studio USB Pro");
    provider.connect(renamed.clone());
    selector.refresh(&mut provider).unwrap();
    assert_eq!(
        selector.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert_eq!(selector.selected_device(), Some(&renamed));
    assert_eq!(selector.status(), InputSelectionStatus::Available);
    assert_eq!(selector.validate_selection(), Ok(()));
}

#[test]
fn restores_saved_selection_on_restart_without_falling_back_to_another_device() {
    let builtin = device("builtin", "Built-in Microphone");
    let usb = device("usb-mic", "Studio USB");
    let mut provider = TestInputDevices::new([builtin.clone(), usb.clone()]);
    let mut first = InputSelector::default();
    first.refresh(&mut provider).unwrap();
    first
        .select(InputSelection::Device(usb.id().clone()))
        .unwrap();
    let saved = first.selection().saved_id().map(str::to_owned);
    assert_eq!(saved.as_deref(), Some("usb-mic"));

    // A fresh selector simulates an app restart before devices are refreshed.
    let mut restored = InputSelector::from_saved_id(saved.as_deref()).unwrap();
    assert_eq!(
        restored.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert_eq!(restored.status(), InputSelectionStatus::Disconnected);
    assert!(restored.selected_device().is_none());

    let mut provider = TestInputDevices::new([builtin.clone(), usb.clone()]);
    restored.refresh(&mut provider).unwrap();
    assert_eq!(
        restored.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert_eq!(restored.selected_device(), Some(&usb));
    assert_eq!(restored.status(), InputSelectionStatus::Available);

    // If the saved device is still absent after restart, no other device is
    // substituted. Reconnecting the same stable ID restores availability.
    let mut missing = InputSelector::from_saved_id(saved.as_deref()).unwrap();
    let mut only_builtin = TestInputDevices::new([builtin]);
    missing.refresh(&mut only_builtin).unwrap();
    assert_eq!(
        missing.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert!(missing.selected_device().is_none());
    assert_eq!(missing.status(), InputSelectionStatus::Disconnected);
    only_builtin.connect(usb.clone());
    missing.refresh(&mut only_builtin).unwrap();
    assert_eq!(missing.status(), InputSelectionStatus::Available);
    assert_eq!(missing.selected_device(), Some(&usb));

    // System default round-trips through storage as no identifier.
    let mut default = InputSelector::from_saved_id(None).unwrap();
    assert_eq!(default.selection(), &InputSelection::SystemDefault);
    assert_eq!(default.selection().saved_id(), None);
    let mut provider = TestInputDevices::new([usb]);
    default.refresh(&mut provider).unwrap();
    assert_eq!(default.status(), InputSelectionStatus::SystemDefault);
    assert_eq!(
        InputSelection::from_saved_id(Some("")),
        Err(CaptureError::InvalidDevice)
    );
}

#[test]
fn failed_refresh_clears_stale_devices_but_preserves_saved_selection() {
    let usb = device("usb-mic", "Studio USB");
    let mut provider = TestInputDevices::new([usb.clone()]);
    let mut selector = InputSelector::default();
    selector.refresh(&mut provider).unwrap();
    selector
        .select(InputSelection::Device(usb.id().clone()))
        .unwrap();

    provider.fail_with(Some(CaptureError::HardwareUnavailable));
    assert_eq!(
        selector.refresh(&mut provider),
        Err(CaptureError::HardwareUnavailable)
    );
    assert!(selector.devices().is_empty());
    assert_eq!(
        selector.selection(),
        &InputSelection::Device(usb.id().clone())
    );
    assert_eq!(selector.status(), InputSelectionStatus::Disconnected);

    provider.fail_with(None);
    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.devices(), std::slice::from_ref(&usb));
    assert_eq!(selector.status(), InputSelectionStatus::Available);

    // A failed refresh also clears devices while system default stays offered.
    selector.select(InputSelection::SystemDefault).unwrap();
    provider.fail_with(Some(CaptureError::Unsupported));
    assert_eq!(
        selector.refresh(&mut provider),
        Err(CaptureError::Unsupported)
    );
    assert!(selector.devices().is_empty());
    assert_eq!(selector.status(), InputSelectionStatus::SystemDefault);
    assert_eq!(selector.validate_selection(), Ok(()));
}

#[test]
fn rejects_duplicate_or_excessive_device_snapshots_and_clears_stale_devices() {
    let usb = device("usb-mic", "Studio USB");
    let mut selector = InputSelector::default();
    let mut valid = TestInputDevices::new([usb.clone()]);
    selector.refresh(&mut valid).unwrap();
    assert_eq!(selector.devices(), std::slice::from_ref(&usb));

    let mut duplicate = StaticProvider(vec![usb.clone(), usb.clone()]);
    assert_eq!(
        selector.refresh(&mut duplicate),
        Err(CaptureError::InvalidDevice)
    );
    assert!(selector.devices().is_empty());

    let too_many = (0..=MAX_INPUT_DEVICES)
        .map(|index| device(&format!("device-{index}"), &format!("Microphone {index}")))
        .collect();
    let mut excessive = StaticProvider(too_many);
    assert_eq!(
        selector.refresh(&mut excessive),
        Err(CaptureError::InvalidDevice)
    );
    assert!(selector.devices().is_empty());
}

#[test]
fn device_metadata_is_validated_and_debug_output_is_redacted() {
    let id_marker = "private-device-uid-marker";
    let name_marker = "Private Microphone Name";
    let id = InputDeviceId::new(id_marker).unwrap();
    let device = InputDevice::new(id.clone(), name_marker).unwrap();
    assert_eq!(device.id().as_str(), id_marker);
    assert_eq!(device.name(), name_marker);

    let debug = format!("{id:?} {device:?} {:?}", InputSelection::Device(id.clone()));
    assert!(!debug.contains(id_marker), "{debug:?}");
    assert!(!debug.contains(name_marker), "{debug:?}");
    assert!(debug.contains("<redacted>"), "{debug:?}");

    for invalid in ["", "   ", "line\nbreak"] {
        assert_eq!(
            InputDeviceId::new(invalid),
            Err(CaptureError::InvalidDevice)
        );
    }
    assert_eq!(
        InputDeviceId::new("x".repeat(MAX_DEVICE_ID_BYTES + 1)),
        Err(CaptureError::InvalidDevice)
    );
    assert!(InputDeviceId::new("x".repeat(MAX_DEVICE_ID_BYTES)).is_ok());

    for invalid in ["", "  ", "tab\tname"] {
        assert_eq!(
            InputDevice::new(id.clone(), invalid),
            Err(CaptureError::InvalidDevice)
        );
    }
    assert_eq!(
        InputDevice::new(id, "x".repeat(MAX_DEVICE_NAME_BYTES + 1)),
        Err(CaptureError::InvalidDevice)
    );
    assert!(
        InputDevice::new(
            InputDeviceId::new("valid").unwrap(),
            "x".repeat(MAX_DEVICE_NAME_BYTES)
        )
        .is_ok()
    );
}

#[test]
fn explicit_selection_drives_capture_and_unplug_fails_without_fallback() {
    let builtin = device("builtin", "Built-in Microphone");
    let usb = device("usb-mic", "Studio USB");
    let mut selector = InputSelector::new(InputSelection::Device(usb.id().clone()));
    let mut provider = TestInputDevices::new([builtin.clone(), usb.clone()]);
    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.validate_selection(), Ok(()));

    let mut backend = TestSignalBackend::new()
        .with_frames(1)
        .with_devices([builtin.clone(), usb.clone()]);
    let adapter = PermissionAdapter::default();
    let (sink, receiver) = capture_queue(4).unwrap();
    let session = start_capture_selected(
        &adapter,
        &mut backend,
        selector.selection(),
        CaptureConfig::CANONICAL,
        sink,
    )
    .unwrap();
    assert_eq!(
        receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .sequence,
        0
    );
    session.stop();

    // Selecting a device not offered by the selector fails before capture.
    let missing_id = InputDeviceId::new("missing").unwrap();
    assert_eq!(
        selector.select(InputSelection::Device(missing_id.clone())),
        Err(CaptureError::SelectedDeviceUnavailable)
    );
    let (sink, _receiver) = capture_queue(1).unwrap();
    assert_eq!(
        start_capture_selected(
            &adapter,
            &mut backend,
            &InputSelection::Device(missing_id),
            CaptureConfig::CANONICAL,
            sink,
        )
        .err(),
        Some(CaptureError::SelectedDeviceUnavailable)
    );

    // Unplugging removes the selected device from refresh and rejects capture
    // instead of silently using the still-connected built-in microphone.
    assert!(provider.disconnect(usb.id()));
    assert!(backend.disconnect_device(usb.id()));
    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.status(), InputSelectionStatus::Disconnected);
    assert_eq!(
        selector.validate_selection(),
        Err(CaptureError::SelectedDeviceUnavailable)
    );
    let (sink, _receiver) = capture_queue(1).unwrap();
    assert_eq!(
        start_capture_selected(
            &adapter,
            &mut backend,
            selector.selection(),
            CaptureConfig::CANONICAL,
            sink,
        )
        .err(),
        Some(CaptureError::SelectedDeviceUnavailable)
    );

    // Permission and configuration checks still happen before device lookup
    // and do not consume or start the backend.
    let denied = PermissionAdapter {
        status: Ok(Authorization::Denied),
    };
    let (sink, _receiver) = capture_queue(1).unwrap();
    assert_eq!(
        start_capture_selected(
            &denied,
            &mut backend,
            selector.selection(),
            CaptureConfig::CANONICAL,
            sink,
        )
        .err(),
        Some(CaptureError::PermissionDenied)
    );

    // Reconnect restores the saved selection and capture resumes on it.
    provider.connect(usb.clone());
    backend.connect_device(usb.clone());
    selector.refresh(&mut provider).unwrap();
    assert_eq!(selector.status(), InputSelectionStatus::Available);
    assert_eq!(selector.selected_device(), Some(&usb));
    let (sink, receiver) = capture_queue(4).unwrap();
    let session = start_capture_selected(
        &adapter,
        &mut backend,
        selector.selection(),
        CaptureConfig::CANONICAL,
        sink,
    )
    .unwrap();
    assert_eq!(
        receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .sequence,
        0
    );
    session.stop();

    // The backend remains usable for system default after explicit selection
    // failures, and a one-shot system default capture emits one frame.
    let (sink, receiver) = capture_queue(4).unwrap();
    let session = start_capture_selected(
        &adapter,
        &mut backend,
        &InputSelection::SystemDefault,
        CaptureConfig::CANONICAL,
        sink,
    )
    .unwrap();
    assert_eq!(
        receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .sequence,
        0
    );
    session.stop();
    let (sink, _receiver) = capture_queue(1).unwrap();
    let mut invalid = CaptureConfig::CANONICAL;
    invalid.sample_rate_hz = 0;
    assert_eq!(
        start_capture_selected(&adapter, &mut backend, selector.selection(), invalid, sink,).err(),
        Some(CaptureError::InvalidConfiguration)
    );
    assert_eq!(backend.kind(), voxa_audio::CaptureBackendKind::TestSignal);
}
