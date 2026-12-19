//! Playback ducking lifecycle, device identity, driver rounding and manual
//! intervention coverage. Uses a fake output device and never touches system
//! audio.

use std::collections::HashMap;
use voxa_core::{
    AppCommand, AppError, AppState, DuckingControl, DuckingOutcome, DuckingTransition,
    PLAYBACK_STEP_TOLERANCE, PlaybackDucker, RestoreOutcome,
};
use voxa_platform::{
    Capability, Fallback, Unavailable,
    playback::{OutputState, PlaybackLevel, PlaybackProperties, PlaybackVolumeControl},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct OutputHandle {
    slot: u32,
    identity: u32,
}

#[derive(Clone, Debug)]
struct Device {
    identity: u32,
    muted: Option<bool>,
    volume: Option<f32>,
    reachable: bool,
}

impl Device {
    fn speakers() -> Self {
        Self {
            identity: 7,
            muted: Some(false),
            volume: Some(0.8),
            reachable: true,
        }
    }

    fn properties(&self) -> PlaybackProperties {
        PlaybackProperties::new(self.muted, self.volume.filter(|value| value.is_finite()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Write {
    Mute(bool),
    Volume(f32),
}

#[derive(Default)]
struct FakePlayback {
    devices: HashMap<u32, Device>,
    default: Option<u32>,
    fail_default: bool,
    fail_read: bool,
    fail_write: bool,
    defer_write: bool,
    round_to_sixteenth: bool,
    writes: Vec<(OutputHandle, Write)>,
    default_queries: usize,
}

impl FakePlayback {
    fn with(device: Device) -> Self {
        let mut devices = HashMap::new();
        devices.insert(1, device);
        Self {
            devices,
            default: Some(1),
            ..Self::default()
        }
    }

    fn current_handle(&self) -> OutputHandle {
        let slot = self.default.unwrap();
        OutputHandle {
            slot,
            identity: self.devices[&slot].identity,
        }
    }

    fn device_mut(&mut self) -> &mut Device {
        self.devices.get_mut(&self.default.unwrap()).unwrap()
    }

    fn writes(&self) -> &[(OutputHandle, Write)] {
        &self.writes
    }

    fn add_device(&mut self, slot: u32, device: Device) {
        self.devices.insert(slot, device);
    }

    fn set_default(&mut self, slot: u32) {
        self.default = Some(slot);
    }

    fn replace_identity(&mut self, handle: OutputHandle) {
        let device = self.devices.get_mut(&handle.slot).unwrap();
        device.identity += 1;
    }
}

impl PlaybackVolumeControl for FakePlayback {
    type Output = OutputHandle;

    fn default_output(&mut self) -> Result<Option<OutputState<Self::Output>>, Unavailable> {
        self.default_queries += 1;
        if self.fail_default {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        let Some(slot) = self.default else {
            return Ok(None);
        };
        let Some(device) = self.devices.get(&slot) else {
            return Ok(None);
        };
        if !device.reachable {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        Ok(Some(OutputState {
            output: OutputHandle {
                slot,
                identity: device.identity,
            },
            properties: device.properties(),
        }))
    }

    fn read_output(&mut self, output: &Self::Output) -> Result<PlaybackProperties, Unavailable> {
        if self.fail_read {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        let device = self
            .devices
            .get(&output.slot)
            .ok_or(Unavailable::Unsupported)?;
        if !device.reachable || device.identity != output.identity {
            return Err(Unavailable::Unsupported);
        }
        Ok(device.properties())
    }

    fn set_mute(&mut self, output: &Self::Output, muted: bool) -> Result<(), Unavailable> {
        self.write(output, Write::Mute(muted))
    }

    fn set_volume(&mut self, output: &Self::Output, volume: f32) -> Result<(), Unavailable> {
        self.write(output, Write::Volume(volume))
    }
}

impl FakePlayback {
    fn write(&mut self, output: &OutputHandle, write: Write) -> Result<(), Unavailable> {
        if self.fail_write {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        let device = self
            .devices
            .get_mut(&output.slot)
            .ok_or(Unavailable::Unsupported)?;
        if !device.reachable || device.identity != output.identity {
            return Err(Unavailable::Unsupported);
        }
        self.writes.push((*output, write));
        if !self.defer_write {
            match write {
                Write::Mute(muted) => device.muted = Some(muted),
                Write::Volume(volume) => {
                    device.volume = Some(if self.round_to_sixteenth {
                        (volume * 16.0).round() / 16.0
                    } else {
                        volume
                    });
                }
            }
        }
        Ok(())
    }
}

#[test]
fn normal_level_never_touches_output() {
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Normal);
    assert_eq!(ducking.begin(), DuckingOutcome::Disabled);
    assert_eq!(ducking.end(), RestoreOutcome::NotActive);
    assert!(!ducking.is_active());
    assert_eq!(ducking.control().default_queries, 0);
    assert!(ducking.control().writes.is_empty());
}

#[test]
fn half_and_quarter_reduce_only_during_recording_and_restore_once() {
    for (level, expected) in [(PlaybackLevel::Half, 0.4), (PlaybackLevel::Quarter, 0.2)] {
        let fake = FakePlayback::with(Device::speakers());
        let mut ducking = PlaybackDucker::new(fake, level);
        assert_eq!(
            ducking.begin(),
            DuckingOutcome::Adjusted {
                control: DuckingControl::Volume
            }
        );
        assert_eq!(ducking.begin(), DuckingOutcome::AlreadyActive);
        assert_eq!(ducking.control().writes().len(), 1);
        assert_eq!(ducking.control().writes()[0].1, Write::Volume(expected));
        assert_eq!(ducking.control_mut().device_mut().volume, Some(expected));
        assert_eq!(ducking.end(), RestoreOutcome::Restored);
        assert_eq!(ducking.end(), RestoreOutcome::NotActive);
        assert_eq!(ducking.control().writes().len(), 2);
        assert_eq!(ducking.control().writes()[1].1, Write::Volume(0.8));
        assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));
        assert!(!ducking.is_active());
    }
}

#[test]
fn mute_adjusts_mute_without_changing_volume() {
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Mute);
    assert_eq!(
        ducking.begin(),
        DuckingOutcome::Adjusted {
            control: DuckingControl::Mute
        }
    );
    assert_eq!(ducking.active_control(), Some(DuckingControl::Mute));
    assert_eq!(ducking.control().writes()[0].1, Write::Mute(true));
    assert_eq!(ducking.control_mut().device_mut().muted, Some(true));
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));

    assert_eq!(ducking.end(), RestoreOutcome::Restored);
    assert_eq!(ducking.control().writes()[1].1, Write::Mute(false));
    assert_eq!(ducking.control_mut().device_mut().muted, Some(false));
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));
    assert_eq!(ducking.control().writes().len(), 2);
}

#[test]
fn already_muted_output_is_left_alone_for_every_level() {
    let mut device = Device::speakers();
    device.muted = Some(true);
    for level in [
        PlaybackLevel::Half,
        PlaybackLevel::Quarter,
        PlaybackLevel::Mute,
    ] {
        let fake = FakePlayback::with(device.clone());
        let mut ducking = PlaybackDucker::new(fake, level);
        assert_eq!(ducking.begin(), DuckingOutcome::SkippedMuted);
        assert!(!ducking.is_active());
        assert_eq!(ducking.end(), RestoreOutcome::NotActive);
        assert!(ducking.control().writes().is_empty());
        assert_eq!(ducking.control_mut().device_mut().muted, Some(true));
        assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));
    }
}

#[test]
fn unsupported_devices_are_skipped_without_writes() {
    for (level, device) in [
        (
            PlaybackLevel::Mute,
            Device {
                muted: None,
                ..Device::speakers()
            },
        ),
        (
            PlaybackLevel::Half,
            Device {
                volume: None,
                ..Device::speakers()
            },
        ),
        (
            PlaybackLevel::Quarter,
            Device {
                volume: Some(0.0),
                ..Device::speakers()
            },
        ),
        (
            PlaybackLevel::Half,
            Device {
                volume: Some(1.5),
                ..Device::speakers()
            },
        ),
        (
            PlaybackLevel::Half,
            Device {
                volume: Some(-0.2),
                ..Device::speakers()
            },
        ),
        (
            PlaybackLevel::Half,
            Device {
                volume: Some(f32::NAN),
                ..Device::speakers()
            },
        ),
    ] {
        let fake = FakePlayback::with(device);
        let mut ducking = PlaybackDucker::new(fake, level);
        assert_eq!(ducking.begin(), DuckingOutcome::Unsupported, "{level:?}");
        assert!(!ducking.is_active());
        assert_eq!(ducking.end(), RestoreOutcome::NotActive);
        assert!(ducking.control().writes().is_empty());
    }

    let mut fake = FakePlayback::with(Device::speakers());
    fake.default = None;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert_eq!(ducking.begin(), DuckingOutcome::Unavailable);
}

#[test]
fn manual_volume_change_is_preserved_instead_of_overwritten() {
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.control_mut().device_mut().volume = Some(0.35);
    assert!(!ducking.is_adjustment_current());
    assert_eq!(ducking.end(), RestoreOutcome::Preserved);
    assert_eq!(ducking.control().writes().len(), 1);
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.35));
}

#[test]
fn manual_unmute_during_mute_recording_is_preserved() {
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Mute);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.control_mut().device_mut().muted = Some(false);
    assert_eq!(ducking.end(), RestoreOutcome::Preserved);
    assert_eq!(ducking.control().writes().len(), 1);
    assert_eq!(ducking.control_mut().device_mut().muted, Some(false));
}

#[test]
fn restore_targets_original_device_even_after_default_output_changes() {
    let mut fake = FakePlayback::with(Device::speakers());
    fake.add_device(
        2,
        Device {
            identity: 9,
            volume: Some(0.5),
            ..Device::speakers()
        },
    );
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    let original = ducking.control().current_handle();
    ducking.control_mut().set_default(2);

    assert_eq!(ducking.end(), RestoreOutcome::Restored);
    let writes = ducking.control().writes();
    assert_eq!(writes.len(), 2);
    assert!(writes.iter().all(|(handle, _)| *handle == original));
    assert_eq!(ducking.control().devices[&1].volume, Some(0.8));
    assert_eq!(ducking.control().devices[&2].volume, Some(0.5));
}

#[test]
fn device_replacement_or_loss_never_redirects_or_overwrites() {
    // A reused device slot with a different identity makes the old handle
    // unverifiable; the restore must not touch the replacement.
    let mut fake = FakePlayback::with(Device::speakers());
    fake.add_device(
        2,
        Device {
            identity: 9,
            volume: Some(0.5),
            ..Device::speakers()
        },
    );
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    let original = ducking.control().current_handle();
    ducking.control_mut().replace_identity(original);
    assert_eq!(ducking.end(), RestoreOutcome::Unavailable);
    assert_eq!(ducking.control().writes().len(), 1);
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.4));

    // An unreachable original output is likewise skipped.
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.control_mut().device_mut().reachable = false;
    assert_eq!(ducking.end(), RestoreOutcome::Unavailable);
    assert_eq!(ducking.control().writes().len(), 1);
}

#[test]
fn begin_and_restore_errors_leave_no_stale_adjustment() {
    // Default output query failure before writing.
    let mut fake = FakePlayback::with(Device::speakers());
    fake.fail_default = true;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert_eq!(ducking.begin(), DuckingOutcome::Unavailable);
    assert!(!ducking.is_active());
    assert_eq!(ducking.end(), RestoreOutcome::NotActive);
    assert!(ducking.control().writes().is_empty());

    // Adjustment write failure remembers nothing.
    let mut fake = FakePlayback::with(Device::speakers());
    fake.fail_write = true;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert_eq!(ducking.begin(), DuckingOutcome::Unavailable);
    ducking.control_mut().fail_write = false;
    assert_eq!(ducking.end(), RestoreOutcome::NotActive);
    assert!(ducking.control().writes().is_empty());
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));

    // Read failure before restore prevents an unverified write and clears state.
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.control_mut().fail_read = true;
    assert_eq!(ducking.end(), RestoreOutcome::Unavailable);
    assert!(!ducking.is_active());
    ducking.control_mut().fail_read = false;
    assert_eq!(ducking.end(), RestoreOutcome::NotActive);
    assert_eq!(ducking.control().writes().len(), 1);
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.4));

    // Restore write failure is reported once and not retried later.
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.control_mut().fail_write = true;
    assert_eq!(ducking.end(), RestoreOutcome::Unavailable);
    ducking.control_mut().fail_write = false;
    assert_eq!(ducking.end(), RestoreOutcome::NotActive);
    assert_eq!(ducking.control().writes().len(), 1);
}

#[test]
fn driver_rounding_is_confirmed_and_restored() {
    // Immediate quantized readback.
    let mut fake = FakePlayback::with(Device::speakers());
    fake.round_to_sixteenth = true;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.375));
    assert!(ducking.is_adjustment_current());
    assert_eq!(ducking.end(), RestoreOutcome::Restored);
    assert_eq!(ducking.control().writes()[1].1, Write::Volume(0.8));
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8125));

    // Deferred quantized readback: the write is still pending at restore, then
    // the driver applies a rounded value within half a step of the target.
    let mut fake = FakePlayback::with(Device::speakers());
    fake.round_to_sixteenth = true;
    fake.defer_write = true;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));
    assert!(ducking.is_adjustment_current());
    ducking.control_mut().device_mut().volume = Some(0.375);
    assert_eq!(ducking.end(), RestoreOutcome::Restored);
    assert_eq!(ducking.control().writes()[1].1, Write::Volume(0.8));
    assert!(PLAYBACK_STEP_TOLERANCE >= (0.375f32 - 0.4f32).abs());

    // A manual value outside the rounding tolerance during a pending write is
    // still treated as user intervention.
    let mut fake = FakePlayback::with(Device::speakers());
    fake.defer_write = true;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.control_mut().device_mut().volume = Some(0.35);
    assert_eq!(ducking.end(), RestoreOutcome::Preserved);
    assert_eq!(ducking.control().writes().len(), 1);
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.35));
}

#[test]
fn pending_quick_cancel_writes_original_behind_queued_write() {
    let mut fake = FakePlayback::with(Device::speakers());
    fake.defer_write = true;
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Quarter);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    // The driver still reports the original value because it queued the write.
    let handle = ducking.control().current_handle();
    assert_eq!(ducking.end(), RestoreOutcome::Restored);
    assert_eq!(
        ducking.control().writes(),
        &[(handle, Write::Volume(0.2)), (handle, Write::Volume(0.8))]
    );
}

#[test]
fn sync_tracks_recording_stop_cancel_failure_and_next_session() {
    let mut state = AppState::default();
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert_eq!(ducking.sync(state.recording()), None);

    // Recording starts: adjust.
    let session = state.begin_recording().unwrap();
    assert_eq!(
        ducking.sync(state.recording()),
        Some(DuckingTransition::Adjusted(DuckingOutcome::Adjusted {
            control: DuckingControl::Volume
        }))
    );
    assert_eq!(ducking.sync(state.recording()), None);
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.4));

    // Stop: restore while finalizing.
    state
        .apply_command(AppCommand::StopRecording(session))
        .unwrap();
    assert_eq!(
        ducking.sync(state.recording()),
        Some(DuckingTransition::Restored(RestoreOutcome::Restored))
    );
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));
    assert_eq!(ducking.sync(state.recording()), None);

    // Complete the stopped session before starting the next one.
    assert!(
        state
            .accept_event(voxa_core::AppEvent::CaptureFinalized(session))
            .is_some()
    );
    assert!(
        state
            .accept_event(voxa_core::AppEvent::Completed {
                session,
                text: "synthetic".into(),
            })
            .is_some()
    );
    assert!(
        state
            .accept_event(voxa_core::AppEvent::Delivered(session))
            .is_some()
    );

    // Cancellation also restores.
    let next = state.begin_recording().unwrap();
    assert!(matches!(
        ducking.sync(state.recording()),
        Some(DuckingTransition::Adjusted(_))
    ));
    state.cancel_recording(next).unwrap();
    assert_eq!(
        ducking.sync(state.recording()),
        Some(DuckingTransition::Restored(RestoreOutcome::Restored))
    );
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));

    // Failure also restores.
    let failed = state.begin_recording().unwrap();
    assert!(matches!(
        ducking.sync(state.recording()),
        Some(DuckingTransition::Adjusted(_))
    ));
    state
        .fail_recording(failed, AppError::CaptureFailed)
        .unwrap();
    assert_eq!(
        ducking.sync(state.recording()),
        Some(DuckingTransition::Restored(RestoreOutcome::Restored))
    );
    assert_eq!(ducking.control_mut().device_mut().volume, Some(0.8));
}

#[test]
fn changing_level_while_recording_keeps_the_original_restore_value() {
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    ducking.set_level(PlaybackLevel::Quarter);
    assert_eq!(ducking.level(), PlaybackLevel::Quarter);
    assert_eq!(ducking.end(), RestoreOutcome::Restored);
    assert_eq!(ducking.control().writes().len(), 2);
    assert_eq!(ducking.control().writes()[1].1, Write::Volume(0.8));
}

#[test]
fn debug_output_redacts_device_state_and_playback_capability_has_manual_fallback() {
    let fake = FakePlayback::with(Device::speakers());
    let mut ducking = PlaybackDucker::new(fake, PlaybackLevel::Half);
    assert!(matches!(ducking.begin(), DuckingOutcome::Adjusted { .. }));
    let debug = format!("{ducking:?}");
    assert!(debug.contains("Half"));
    assert!(debug.contains("Volume"));
    assert!(!debug.contains("identity"));
    assert_eq!(
        Capability::PlaybackVolume.fallback(Unavailable::Unsupported),
        Fallback::AdjustPlaybackManually
    );
}
