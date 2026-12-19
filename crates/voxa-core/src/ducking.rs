//! Portable playback ducking for recording sessions.
//!
//! [`PlaybackDucker`] applies the configured [`PlaybackLevel`] only while a
//! recording is active and restores the original device control afterwards.
//! It owns the safety rules that were previously macOS-only:
//!
//! - Never adjust a device that is already muted or whose volume is unusable.
//! - Keep a stable handle to the original output; never redirect a restore to
//!   a replacement default device or a reused device identifier.
//! - Treat a manual mute/volume change made while recording as authoritative.
//! - Confirm driver rounding once without overwriting values that no longer
//!   match the value Voxa applied.
//! - Restore on stop, cancellation, failure and shutdown, and skip writes when
//!   the current state cannot be read or verified.
//!
//! Platform adapters implement [`PlaybackVolumeControl`] for the active output
//! device. The controller contains no device names, identifiers or audio data
//! and its `Debug` output is safe for diagnostics.

use std::fmt;
use voxa_platform::playback::{PlaybackLevel, PlaybackProperties, PlaybackVolumeControl};

use crate::RecordingState;

/// Half of one step on a 16-step volume device. A driver may quantize a
/// requested volume; values within this tolerance are treated as the applied
/// level rather than a manual change.
pub const PLAYBACK_STEP_TOLERANCE: f32 = 1.0 / 32.0;

/// Which output control the controller adjusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckingControl {
    Mute,
    Volume,
}

/// Result of trying to apply ducking when recording starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckingOutcome {
    /// The configured level is [`PlaybackLevel::Normal`].
    Disabled,
    /// Ducking was already active for this controller.
    AlreadyActive,
    /// The output device was adjusted. The original value is remembered for
    /// restoration.
    Adjusted { control: DuckingControl },
    /// The device was already muted manually, so it was left unchanged.
    SkippedMuted,
    /// The device does not expose the control needed for the configured level.
    Unsupported,
    /// The device could not be read or the adjustment write failed. No change
    /// is remembered, so a later restore will not write to the device.
    Unavailable,
}

/// Result of restoring playback when recording ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// No ducking adjustment was active.
    NotActive,
    /// The original value was written back to the original device.
    Restored,
    /// The current value no longer matches what Voxa applied, or the output is
    /// no longer the same physical device. The manual/device state was kept.
    Preserved,
    /// The device could not be read or the restore write failed. No further
    /// write is attempted.
    Unavailable,
}

/// Result of synchronizing the controller with a recording state transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckingTransition {
    Adjusted(DuckingOutcome),
    Restored(RestoreOutcome),
}

#[derive(Debug, Clone, Copy)]
enum Applied {
    Mute { original: bool, applied: bool },
    Volume { original: f32, applied: f32 },
}

struct Adjustment<Output> {
    output: Output,
    applied: Applied,
    pending: bool,
}

impl<Output> Adjustment<Output> {
    fn control(&self) -> DuckingControl {
        match self.applied {
            Applied::Mute { .. } => DuckingControl::Mute,
            Applied::Volume { .. } => DuckingControl::Volume,
        }
    }
}

/// Owns one recording's playback adjustment and its safe restoration.
///
/// `PlaybackDucker` is not tied to a particular desktop type; a platform
/// adapter supplies [`PlaybackVolumeControl`]. Call [`Self::begin`] when
/// recording starts and [`Self::end`] on stop, cancellation or failure, or
/// drive both through [`Self::sync`] with the core [`RecordingState`]. Dropping
/// an active controller attempts the same best-effort restore.
pub struct PlaybackDucker<C: PlaybackVolumeControl> {
    control: C,
    level: PlaybackLevel,
    active: Option<Adjustment<C::Output>>,
}

impl<C: PlaybackVolumeControl> fmt::Debug for PlaybackDucker<C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PlaybackDucker")
            .field("level", &self.level)
            .field("active", &self.active.as_ref().map(Adjustment::control))
            .finish_non_exhaustive()
    }
}

impl<C: PlaybackVolumeControl> PlaybackDucker<C> {
    /// Create a controller with the configured playback level.
    pub fn new(control: C, level: PlaybackLevel) -> Self {
        Self {
            control,
            level,
            active: None,
        }
    }

    /// Configured playback level applied on the next [`Self::begin`].
    pub const fn level(&self) -> PlaybackLevel {
        self.level
    }

    /// Change the configured level. Changing the setting while a recording is
    /// active does not rewrite the current adjustment; the original value is
    /// still restored at the end.
    pub fn set_level(&mut self, level: PlaybackLevel) {
        self.level = level;
    }

    /// True while an adjustment is owned by this controller.
    pub const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// The control currently adjusted, if any.
    pub fn active_control(&self) -> Option<DuckingControl> {
        self.active.as_ref().map(Adjustment::control)
    }

    /// Borrow the platform adapter, for example to probe capabilities.
    pub fn control(&self) -> &C {
        &self.control
    }

    /// Borrow the platform adapter mutably, for example to reconfigure it.
    pub fn control_mut(&mut self) -> &mut C {
        &mut self.control
    }

    /// Apply the configured level to the current default output.
    ///
    /// A second call while already active returns [`DuckingOutcome::AlreadyActive`]
    /// without touching the device again. Failed reads or writes do not
    /// remember an adjustment, so they cannot cause a later restore to
    /// overwrite a manual change.
    pub fn begin(&mut self) -> DuckingOutcome {
        if self.active.is_some() {
            return DuckingOutcome::AlreadyActive;
        }
        if self.level == PlaybackLevel::Normal {
            return DuckingOutcome::Disabled;
        }
        let state = match self.control.default_output() {
            Ok(Some(state)) => state,
            Ok(None) | Err(_) => return DuckingOutcome::Unavailable,
        };
        let properties = state.properties;
        if properties.muted == Some(true) {
            return DuckingOutcome::SkippedMuted;
        }
        match self.level {
            PlaybackLevel::Normal => DuckingOutcome::Disabled,
            PlaybackLevel::Mute => {
                let Some(original) = properties.muted else {
                    return DuckingOutcome::Unsupported;
                };
                if original {
                    return DuckingOutcome::SkippedMuted;
                }
                if self.control.set_mute(&state.output, true).is_err() {
                    return DuckingOutcome::Unavailable;
                }
                let mut pending = true;
                if let Ok(after) = self.control.read_output(&state.output) {
                    match after.muted {
                        Some(true) => pending = false,
                        Some(false) => pending = true,
                        None => pending = false,
                    }
                }
                self.active = Some(Adjustment {
                    output: state.output,
                    applied: Applied::Mute {
                        original: false,
                        applied: true,
                    },
                    pending,
                });
                DuckingOutcome::Adjusted {
                    control: DuckingControl::Mute,
                }
            }
            level @ (PlaybackLevel::Half | PlaybackLevel::Quarter) => {
                let Some(original) = properties.volume else {
                    return DuckingOutcome::Unsupported;
                };
                if !original.is_finite() || original <= 0.0 || original > 1.0 {
                    return DuckingOutcome::Unsupported;
                }
                let Some(factor) = level.factor() else {
                    return DuckingOutcome::Unsupported;
                };
                let target = original * factor;
                if self.control.set_volume(&state.output, target).is_err() {
                    return DuckingOutcome::Unavailable;
                }
                let mut applied = target;
                let mut pending = true;
                if let Ok(after) = self.control.read_output(&state.output) {
                    match after.volume {
                        None => pending = false,
                        Some(actual) if actual == original => pending = true,
                        Some(actual) => {
                            pending = false;
                            if actual >= 0.0
                                && actual < original
                                && (actual - target).abs() <= PLAYBACK_STEP_TOLERANCE
                            {
                                applied = actual;
                            }
                        }
                    }
                }
                self.active = Some(Adjustment {
                    output: state.output,
                    applied: Applied::Volume { original, applied },
                    pending,
                });
                DuckingOutcome::Adjusted {
                    control: DuckingControl::Volume,
                }
            }
        }
    }

    /// Restore the original control value if Voxa's adjustment is still in
    /// effect. Always clears the active adjustment, even on failure, so a later
    /// call never writes a stale value.
    pub fn end(&mut self) -> RestoreOutcome {
        let Some(adjustment) = self.active.take() else {
            return RestoreOutcome::NotActive;
        };
        let current = match self.control.read_output(&adjustment.output) {
            Ok(properties) => properties,
            Err(_) => return RestoreOutcome::Unavailable,
        };
        match adjustment.applied {
            Applied::Mute { original, applied } => {
                if !mute_matches(current, adjustment.pending, original, applied) {
                    return RestoreOutcome::Preserved;
                }
                if self.control.set_mute(&adjustment.output, original).is_err() {
                    return RestoreOutcome::Unavailable;
                }
                RestoreOutcome::Restored
            }
            Applied::Volume { original, applied } => {
                if !volume_matches(current, adjustment.pending, original, applied) {
                    return RestoreOutcome::Preserved;
                }
                if self
                    .control
                    .set_volume(&adjustment.output, original)
                    .is_err()
                {
                    return RestoreOutcome::Unavailable;
                }
                RestoreOutcome::Restored
            }
        }
    }

    /// Synchronize ducking with a recording state transition.
    ///
    /// `Recording` applies the configured level and every other state
    /// (`Finalizing`, `Inferring`, `Delivering`, `Idle`) restores it. Returns
    /// `None` when the state requires no change.
    pub fn sync(&mut self, state: RecordingState) -> Option<DuckingTransition> {
        if matches!(state, RecordingState::Recording { .. }) {
            if self.active.is_some() {
                None
            } else {
                Some(DuckingTransition::Adjusted(self.begin()))
            }
        } else if self.active.is_some() {
            Some(DuckingTransition::Restored(self.end()))
        } else {
            None
        }
    }

    /// True when the current device state still matches the adjustment Voxa
    /// applied (including a driver-rounded value waiting for confirmation).
    pub fn is_adjustment_current(&mut self) -> bool {
        let Self {
            control, active, ..
        } = self;
        let Some(adjustment) = active.as_ref() else {
            return false;
        };
        let Ok(current) = control.read_output(&adjustment.output) else {
            return false;
        };
        match adjustment.applied {
            Applied::Mute { original, applied } => {
                mute_matches(current, adjustment.pending, original, applied)
            }
            Applied::Volume { original, applied } => {
                volume_matches(current, adjustment.pending, original, applied)
            }
        }
    }
}

fn mute_matches(current: PlaybackProperties, pending: bool, original: bool, applied: bool) -> bool {
    match current.muted {
        Some(value) => value == applied || (pending && value == original),
        None => false,
    }
}

fn volume_matches(current: PlaybackProperties, pending: bool, original: f32, applied: f32) -> bool {
    let Some(actual) = current.volume else {
        return false;
    };
    actual == applied
        || (pending
            && (actual == original
                || (actual >= 0.0
                    && actual < original
                    && (actual - applied).abs() <= PLAYBACK_STEP_TOLERANCE)))
}

impl<C: PlaybackVolumeControl> Drop for PlaybackDucker<C> {
    fn drop(&mut self) {
        let _ = self.end();
    }
}
