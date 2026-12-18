//! Portable microphone enumeration and explicit input selection.
//!
//! Device identifiers and names are kept out of diagnostics: both [`InputDeviceId`]
//! and [`InputDevice`] redact their values when formatted with `Debug`. Stable
//! identifiers let a saved explicit selection be restored across restarts while
//! refusing to silently capture from a different device when the selected one is
//! disconnected.

use std::fmt;

use crate::CaptureError;

/// Maximum accepted UTF-8 byte length for a persistent device identifier.
pub const MAX_DEVICE_ID_BYTES: usize = 256;
/// Maximum accepted UTF-8 byte length for a display device name.
pub const MAX_DEVICE_NAME_BYTES: usize = 256;
/// Maximum number of input devices accepted in one refreshed snapshot.
pub const MAX_INPUT_DEVICES: usize = 64;

fn valid_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value.chars().any(|character| character.is_control())
}

/// Opaque, stable identifier for one microphone input.
///
/// Adapters obtain a platform-specific identifier (for example an Audio
/// Device UID, WASAPI endpoint ID or PipeWire node name). Keep it out of logs
/// and diagnostics; use [`InputDeviceId::as_str`] only for matching or saving
/// an explicit selection.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InputDeviceId(String);

impl InputDeviceId {
    /// Validate and wrap a persistent device identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, CaptureError> {
        let value = value.into();
        if !valid_text(&value, MAX_DEVICE_ID_BYTES) {
            return Err(CaptureError::InvalidDevice);
        }
        Ok(Self(value))
    }

    /// Raw identifier for persistence or matching. Do not log or display it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for InputDeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InputDeviceId(<redacted>)")
    }
}

/// One currently enumerated microphone input.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct InputDevice {
    id: InputDeviceId,
    name: String,
}

impl InputDevice {
    /// Validate device metadata returned by a provider.
    pub fn new(id: InputDeviceId, name: impl Into<String>) -> Result<Self, CaptureError> {
        let name = name.into();
        if !valid_text(&name, MAX_DEVICE_NAME_BYTES) {
            return Err(CaptureError::InvalidDevice);
        }
        Ok(Self { id, name })
    }

    /// Stable identifier used for selection and persistence.
    pub fn id(&self) -> &InputDeviceId {
        &self.id
    }

    /// Human-readable label supplied by the native adapter.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Debug for InputDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputDevice")
            .field("id", &self.id)
            .field("name", &"<redacted>")
            .finish()
    }
}

/// The requested microphone input.
///
/// [`InputSelection::SystemDefault`] follows the active operating-system
/// default at the start of each recording. [`InputSelection::Device`] pins
/// capture to one explicit device and never silently falls back when it is
/// disconnected.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum InputSelection {
    #[default]
    SystemDefault,
    Device(InputDeviceId),
}

impl InputSelection {
    /// Restore a selection from stored settings. `None` means system default;
    /// any stored identifier must be valid device metadata.
    pub fn from_saved_id(saved: Option<&str>) -> Result<Self, CaptureError> {
        match saved {
            None => Ok(Self::SystemDefault),
            Some(value) => InputDeviceId::new(value).map(Self::Device),
        }
    }

    /// Identifier to persist, or `None` for system default.
    pub fn saved_id(&self) -> Option<&str> {
        match self {
            Self::SystemDefault => None,
            Self::Device(id) => Some(id.as_str()),
        }
    }

    /// Explicit device identifier, or `None` for system default.
    pub fn device_id(&self) -> Option<&InputDeviceId> {
        match self {
            Self::SystemDefault => None,
            Self::Device(id) => Some(id),
        }
    }

    /// True when capture follows the operating-system default.
    pub fn is_system_default(&self) -> bool {
        matches!(self, Self::SystemDefault)
    }
}

/// Availability of the current selection in the latest refreshed snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSelectionStatus {
    /// System default is always offered and resolved by the capture backend.
    SystemDefault,
    /// The explicitly selected device is currently connected.
    Available,
    /// The explicitly selected device is missing from the current snapshot.
    Disconnected,
}

/// Passive source of currently connected microphone inputs.
///
/// `list` must not open capture, prompt for permission or change device
/// settings. Callers refresh after connection changes and before a capture
/// session starts.
pub trait InputDeviceProvider {
    fn list(&mut self) -> Result<Vec<InputDevice>, CaptureError>;
}

/// Tracks the offered devices and one system-default or explicit selection.
///
/// Refresh replaces the cached snapshot. A failed refresh clears stale devices
/// while preserving an explicit saved selection, so a removed device never
/// silently becomes available or falls back to another input. When the
/// selected device returns, a later refresh makes the same selection available
/// again without user intervention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputSelector {
    selection: InputSelection,
    devices: Vec<InputDevice>,
}

impl Default for InputSelector {
    fn default() -> Self {
        Self::new(InputSelection::SystemDefault)
    }
}

impl InputSelector {
    /// Create a selector for system default or a previously saved selection.
    /// Explicit device availability stays `Disconnected` until a refresh finds
    /// the matching identifier.
    pub fn new(selection: InputSelection) -> Self {
        Self {
            selection,
            devices: Vec::new(),
        }
    }

    /// Restore a selector directly from stored settings.
    pub fn from_saved_id(saved: Option<&str>) -> Result<Self, CaptureError> {
        Ok(Self::new(InputSelection::from_saved_id(saved)?))
    }

    /// Current requested selection, including a disconnected explicit device.
    pub fn selection(&self) -> &InputSelection {
        &self.selection
    }

    /// Devices from the latest successful refresh, in provider order.
    pub fn devices(&self) -> &[InputDevice] {
        &self.devices
    }

    /// Matching device for an explicit selection, if it is currently present.
    pub fn selected_device(&self) -> Option<&InputDevice> {
        let id = self.selection.device_id()?;
        self.devices.iter().find(|device| device.id() == id)
    }

    /// Availability of the current selection.
    pub fn status(&self) -> InputSelectionStatus {
        match &self.selection {
            InputSelection::SystemDefault => InputSelectionStatus::SystemDefault,
            InputSelection::Device(id) => {
                if self.devices.iter().any(|device| device.id() == id) {
                    InputSelectionStatus::Available
                } else {
                    InputSelectionStatus::Disconnected
                }
            }
        }
    }

    /// Reject a disconnected explicit selection before starting capture.
    pub fn validate_selection(&self) -> Result<(), CaptureError> {
        match self.status() {
            InputSelectionStatus::Disconnected => Err(CaptureError::SelectedDeviceUnavailable),
            InputSelectionStatus::SystemDefault | InputSelectionStatus::Available => Ok(()),
        }
    }

    /// Replace the offered device list from a passive provider snapshot.
    ///
    /// Invalid or duplicate provider results are rejected. Any refresh failure
    /// clears the cached devices to avoid offering stale hardware.
    pub fn refresh(&mut self, provider: &mut impl InputDeviceProvider) -> Result<(), CaptureError> {
        let result = provider.list().and_then(|devices| {
            validate_device_list(&devices)?;
            Ok(devices)
        });
        match result {
            Ok(devices) => {
                self.devices = devices;
                Ok(())
            }
            Err(error) => {
                self.devices.clear();
                Err(error)
            }
        }
    }

    /// Choose system default or one currently offered explicit device.
    ///
    /// Selecting a missing device returns [`CaptureError::SelectedDeviceUnavailable`]
    /// and leaves the previous selection unchanged.
    pub fn select(&mut self, selection: InputSelection) -> Result<(), CaptureError> {
        match selection {
            InputSelection::SystemDefault => {
                self.selection = InputSelection::SystemDefault;
                Ok(())
            }
            InputSelection::Device(id) => {
                if self.devices.iter().any(|device| device.id() == &id) {
                    self.selection = InputSelection::Device(id);
                    Ok(())
                } else {
                    Err(CaptureError::SelectedDeviceUnavailable)
                }
            }
        }
    }
}

fn validate_device_list(devices: &[InputDevice]) -> Result<(), CaptureError> {
    if devices.len() > MAX_INPUT_DEVICES {
        return Err(CaptureError::InvalidDevice);
    }
    for (index, device) in devices.iter().enumerate() {
        if devices[..index]
            .iter()
            .any(|previous| previous.id() == device.id())
        {
            return Err(CaptureError::InvalidDevice);
        }
    }
    Ok(())
}

/// Deterministic provider for tests and machines without real enumeration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TestInputDevices {
    devices: Vec<InputDevice>,
    failure: Option<CaptureError>,
}

impl TestInputDevices {
    /// Start with the supplied snapshot, keeping the last entry for duplicate
    /// identifiers.
    pub fn new(devices: impl IntoIterator<Item = InputDevice>) -> Self {
        let mut provider = Self::default();
        for device in devices {
            provider.connect(device);
        }
        provider
    }

    /// Add a device or refresh its name when the identifier already exists.
    pub fn connect(&mut self, device: InputDevice) {
        if let Some(existing) = self
            .devices
            .iter_mut()
            .find(|existing| existing.id() == device.id())
        {
            *existing = device;
        } else {
            self.devices.push(device);
        }
    }

    /// Remove one connected device by stable identifier.
    pub fn disconnect(&mut self, id: &InputDeviceId) -> bool {
        let Some(index) = self.devices.iter().position(|device| device.id() == id) else {
            return false;
        };
        self.devices.remove(index);
        true
    }

    /// Make `list` fail with `error`, or clear the failure with `None`.
    pub fn fail_with(&mut self, error: Option<CaptureError>) {
        self.failure = error;
    }
}

impl InputDeviceProvider for TestInputDevices {
    fn list(&mut self) -> Result<Vec<InputDevice>, CaptureError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        Ok(self.devices.clone())
    }
}
