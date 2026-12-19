//! Portable playback volume contracts.
//!
//! The application core decides when dictation should lower or mute system
//! playback. A platform adapter implements [`PlaybackVolumeControl`] over the
//! active default output device and keeps device identity and driver-specific
//! confirmation private. No device name, identifier or audio content is
//! exposed here.
//!
//! [`PlaybackProperties`] distinguishes an unsupported control (`None`) from a
//! valid value such as a zero volume or an unmuted flag. That lets the core
//! skip unsupported outputs instead of approximating a ducking level.

use crate::Unavailable;
use std::fmt;

/// Playback level applied while recording. Numeric values match the legacy
/// stored preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum PlaybackLevel {
    /// Leave the output volume and mute state untouched.
    #[default]
    Normal = 0,
    /// Reduce output volume to 50% of its starting value.
    Half = 1,
    /// Reduce output volume to 25% of its starting value.
    Quarter = 2,
    /// Mute the output device when supported.
    Mute = 3,
}

impl PlaybackLevel {
    /// Every level in stored order.
    pub const ALL: [Self; 4] = [Self::Normal, Self::Half, Self::Quarter, Self::Mute];

    /// Parse a stored legacy value. Unknown values are rejected.
    pub fn from_stored(value: i64) -> Option<Self> {
        match value {
            0 => Some(Self::Normal),
            1 => Some(Self::Half),
            2 => Some(Self::Quarter),
            3 => Some(Self::Mute),
            _ => None,
        }
    }

    /// Parse a stored value, falling back to the legacy default for unknown
    /// or missing values.
    pub fn from_stored_or_normal(value: Option<i64>) -> Self {
        value.and_then(Self::from_stored).unwrap_or(Self::Normal)
    }

    /// Numeric value stored in legacy preferences.
    pub const fn stored(self) -> i64 {
        self as i64
    }

    /// Human-readable picker label.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Normal => "Keep current volume",
            Self::Half => "Reduce volume to 50%",
            Self::Quarter => "Reduce volume to 25%",
            Self::Mute => "Mute playback",
        }
    }

    /// Multiplier applied to the original volume, or `None` for mute.
    pub const fn factor(self) -> Option<f32> {
        match self {
            Self::Normal => Some(1.0),
            Self::Half => Some(0.5),
            Self::Quarter => Some(0.25),
            Self::Mute => None,
        }
    }
}

/// Current playback controls of one output device.
///
/// Each field is optional because a device can expose mute without a usable
/// volume control (or the reverse). `None` means unsupported on this device,
/// never a default value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlaybackProperties {
    /// Current mute state, when the device exposes a readable mute control.
    pub muted: Option<bool>,
    /// Normalized output level in `(0.0, 1.0]`, when the device exposes a
    /// readable volume control.
    pub volume: Option<f32>,
}

impl PlaybackProperties {
    pub const fn new(muted: Option<bool>, volume: Option<f32>) -> Self {
        Self { muted, volume }
    }
}

/// Snapshot of the current default output and its controls.
///
/// `Output` is an adapter-issued handle identifying one physical device. It is
/// deliberately not required to implement `Debug` or `Display` so device names
/// and identifiers do not leak into diagnostics.
pub struct OutputState<Output> {
    pub output: Output,
    pub properties: PlaybackProperties,
}

impl<Output> fmt::Debug for OutputState<Output> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OutputState")
            .field("output", &"<redacted>")
            .field("properties", &self.properties)
            .finish()
    }
}

/// Platform contract for the active output device's volume and mute controls.
///
/// Implementations run on the platform owner thread. Writes must affect only
/// the device identified by the supplied handle; if that handle no longer
/// refers to the same physical device, return [`Unavailable::Unsupported`] or
/// [`Unavailable::TemporarilyUnavailable`] without writing to a replacement.
/// Calls may block only for the platform's property read/write, never for user
/// confirmation.
pub trait PlaybackVolumeControl {
    /// Adapter-issued handle for one stable physical output device.
    type Output;

    /// Read the current default output and its controls. `Ok(None)` means no
    /// default output device is available. This is a passive query.
    fn default_output(&mut self) -> Result<Option<OutputState<Self::Output>>, Unavailable>;

    /// Read the controls of a previously returned output handle. Return an
    /// error when the handle no longer resolves to the same physical device.
    fn read_output(&mut self, output: &Self::Output) -> Result<PlaybackProperties, Unavailable>;

    /// Set the mute state of the identified output device.
    fn set_mute(&mut self, output: &Self::Output, muted: bool) -> Result<(), Unavailable>;

    /// Set the normalized volume of the identified output device. The caller
    /// supplies a finite value in `0.0..=1.0`.
    fn set_volume(&mut self, output: &Self::Output, volume: f32) -> Result<(), Unavailable>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_levels_round_trip_and_unknown_values_fall_back_to_normal() {
        for (value, level) in [
            (0, PlaybackLevel::Normal),
            (1, PlaybackLevel::Half),
            (2, PlaybackLevel::Quarter),
            (3, PlaybackLevel::Mute),
        ] {
            assert_eq!(PlaybackLevel::from_stored(value), Some(level));
            assert_eq!(level.stored(), value);
        }
        for invalid in [-1, 4, i64::MAX] {
            assert_eq!(PlaybackLevel::from_stored(invalid), None);
            assert_eq!(
                PlaybackLevel::from_stored_or_normal(Some(invalid)),
                PlaybackLevel::Normal
            );
        }
        assert_eq!(
            PlaybackLevel::from_stored_or_normal(None),
            PlaybackLevel::Normal
        );
        assert_eq!(PlaybackLevel::Half.factor(), Some(0.5));
        assert_eq!(PlaybackLevel::Quarter.factor(), Some(0.25));
        assert_eq!(PlaybackLevel::Mute.factor(), None);
        assert!(
            PlaybackLevel::ALL
                .iter()
                .all(|level| !level.name().is_empty())
        );
    }

    #[test]
    fn output_debug_redacts_the_device_handle() {
        let state = OutputState {
            output: "device-secret",
            properties: PlaybackProperties::new(Some(false), Some(0.75)),
        };
        let debug = format!("{state:?}");
        assert!(debug.contains("0.75"));
        assert!(!debug.contains("device-secret"));
    }
}
