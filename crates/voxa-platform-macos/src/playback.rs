//! CoreAudio playback volume adapter for macOS.
//!
//! The adapter reads and writes the current output device's mute or virtual
//! main volume control. Device identity is checked with the CoreAudio UID of
//! the original device, so a reused numeric device ID can never redirect a
//! restore. No device name, UID or property value is logged.

use std::{ffi::c_void, ptr};
use voxa_platform::{
    Unavailable,
    playback::{OutputState, PlaybackProperties, PlaybackVolumeControl},
};

type AudioObjectId = u32;
type OsStatus = i32;
type CfIndex = isize;

const AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectId = 1;
const ELEMENT_MAIN: u32 = 0;
const SCOPE_GLOBAL: u32 = fourcc(*b"glob");
const SCOPE_OUTPUT: u32 = fourcc(*b"outp");
const PROPERTY_DEFAULT_OUTPUT_DEVICE: u32 = fourcc(*b"dOut");
const PROPERTY_DEVICE_UID: u32 = fourcc(*b"uid ");
const PROPERTY_MUTE: u32 = fourcc(*b"mute");
const PROPERTY_VIRTUAL_MAIN_VOLUME: u32 = fourcc(*b"vmvc");
const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

const fn fourcc(bytes: [u8; 4]) -> u32 {
    u32::from_be_bytes(bytes)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

const fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        selector,
        scope,
        element: ELEMENT_MAIN,
    }
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectHasProperty(
        object: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
    ) -> u8;
    fn AudioObjectIsPropertySettable(
        object: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        settable: *mut u8,
    ) -> OsStatus;
    fn AudioObjectGetPropertyData(
        object: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        out: *mut c_void,
    ) -> OsStatus;
    fn AudioObjectSetPropertyData(
        object: AudioObjectId,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> OsStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const c_void);
    fn CFStringGetLength(value: *const c_void) -> CfIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CfIndex, encoding: u32) -> CfIndex;
    fn CFStringGetCString(
        value: *const c_void,
        buffer: *mut i8,
        size: CfIndex,
        encoding: u32,
    ) -> u8;
}

fn read_property<T: Copy>(
    object: AudioObjectId,
    property: AudioObjectPropertyAddress,
) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut size = u32::try_from(std::mem::size_of::<T>()).ok()?;
    // SAFETY: `property` is a valid address with main element, `size` matches
    // the output pointer's allocation and CoreAudio writes at most `size`
    // bytes on success. On success the value is initialized.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &property,
            0,
            ptr::null(),
            &mut size,
            value.as_mut_ptr().cast(),
        )
    };
    if status != 0 || size != std::mem::size_of::<T>() as u32 {
        return None;
    }
    // SAFETY: The call succeeded with exactly the requested size.
    Some(unsafe { value.assume_init() })
}

fn has_property(object: AudioObjectId, property: AudioObjectPropertyAddress) -> bool {
    // SAFETY: `property` is a valid address for the duration of the call.
    unsafe { AudioObjectHasProperty(object, &property) != 0 }
}

fn is_settable(object: AudioObjectId, property: AudioObjectPropertyAddress) -> bool {
    let mut settable = 0u8;
    // SAFETY: `property` and the one-byte output pointer are valid.
    let status = unsafe { AudioObjectIsPropertySettable(object, &property, &mut settable) };
    status == 0 && settable != 0
}

fn write_property<T: Copy>(
    object: AudioObjectId,
    property: AudioObjectPropertyAddress,
    value: T,
) -> Result<(), Unavailable> {
    if !has_property(object, property) || !is_settable(object, property) {
        return Err(Unavailable::Unsupported);
    }
    // SAFETY: The address, byte count and pointer refer to a live `T` for the
    // duration of the synchronous CoreAudio call.
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            &property,
            0,
            ptr::null(),
            std::mem::size_of::<T>() as u32,
            (&value as *const T).cast(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(Unavailable::TemporarilyUnavailable)
    }
}

fn device_uid(device: AudioObjectId) -> Option<Vec<u8>> {
    let property = address(PROPERTY_DEVICE_UID, SCOPE_GLOBAL);
    let value: *const c_void = read_property(device, property)?;
    if value.is_null() {
        return None;
    }
    // SAFETY: CoreAudio returned a live CFStringRef; copy it into owned bytes
    // and release the retained reference before returning.
    unsafe {
        let length = CFStringGetLength(value);
        let capacity = CFStringGetMaximumSizeForEncoding(length, CF_STRING_ENCODING_UTF8);
        if !(0..=65_536).contains(&capacity) {
            CFRelease(value);
            return None;
        }
        let mut buffer = vec![0i8; capacity as usize + 1];
        let copied = CFStringGetCString(
            value,
            buffer.as_mut_ptr(),
            buffer.len() as CfIndex,
            CF_STRING_ENCODING_UTF8,
        );
        CFRelease(value);
        if copied == 0 {
            return None;
        }
        let bytes: Vec<u8> = buffer
            .into_iter()
            .take_while(|byte| *byte != 0)
            .map(|byte| byte as u8)
            .collect();
        (!bytes.is_empty()).then_some(bytes)
    }
}

fn read_properties(device: AudioObjectId) -> Result<PlaybackProperties, Unavailable> {
    let mute_property = address(PROPERTY_MUTE, SCOPE_OUTPUT);
    let muted = if has_property(device, mute_property) {
        let value: u32 =
            read_property(device, mute_property).ok_or(Unavailable::TemporarilyUnavailable)?;
        Some(value != 0)
    } else {
        None
    };
    let volume_property = address(PROPERTY_VIRTUAL_MAIN_VOLUME, SCOPE_OUTPUT);
    let volume = if has_property(device, volume_property) {
        let value: f32 =
            read_property(device, volume_property).ok_or(Unavailable::TemporarilyUnavailable)?;
        Some(value)
    } else {
        None
    };
    Ok(PlaybackProperties::new(muted, volume))
}

/// Handle for one physical macOS output device.
pub struct MacOsOutput {
    device: AudioObjectId,
    uid: Vec<u8>,
}

impl MacOsOutput {
    fn verify(&self) -> Result<(), Unavailable> {
        match device_uid(self.device) {
            Some(uid) if uid == self.uid => Ok(()),
            Some(_) => Err(Unavailable::Unsupported),
            None => Err(Unavailable::TemporarilyUnavailable),
        }
    }
}

/// Passively probes whether the current default macOS output device exposes a
/// settable mute or virtual main volume control.
pub(crate) fn probe_volume_capability() -> Result<(), Unavailable> {
    let property = address(PROPERTY_DEFAULT_OUTPUT_DEVICE, SCOPE_GLOBAL);
    let device: AudioObjectId = read_property(AUDIO_OBJECT_SYSTEM_OBJECT, property)
        .ok_or(Unavailable::TemporarilyUnavailable)?;
    if device == 0 {
        return Err(Unavailable::TemporarilyUnavailable);
    }
    let mute = address(PROPERTY_MUTE, SCOPE_OUTPUT);
    let volume = address(PROPERTY_VIRTUAL_MAIN_VOLUME, SCOPE_OUTPUT);
    let can_mute = has_property(device, mute) && is_settable(device, mute);
    let can_volume = has_property(device, volume) && is_settable(device, volume);
    if can_mute || can_volume {
        Ok(())
    } else {
        Err(Unavailable::Unsupported)
    }
}

/// CoreAudio implementation of [`PlaybackVolumeControl`].
#[derive(Debug, Default)]
pub struct MacOsPlayback;

impl MacOsPlayback {
    pub const fn new() -> Self {
        Self
    }
}

impl PlaybackVolumeControl for MacOsPlayback {
    type Output = MacOsOutput;

    fn default_output(&mut self) -> Result<Option<OutputState<Self::Output>>, Unavailable> {
        let property = address(PROPERTY_DEFAULT_OUTPUT_DEVICE, SCOPE_GLOBAL);
        let device: AudioObjectId = read_property(AUDIO_OBJECT_SYSTEM_OBJECT, property)
            .ok_or(Unavailable::TemporarilyUnavailable)?;
        if device == 0 {
            return Ok(None);
        }
        let Some(uid) = device_uid(device) else {
            return Err(Unavailable::TemporarilyUnavailable);
        };
        let properties = read_properties(device)?;
        Ok(Some(OutputState {
            output: MacOsOutput { device, uid },
            properties,
        }))
    }

    fn read_output(&mut self, output: &Self::Output) -> Result<PlaybackProperties, Unavailable> {
        output.verify()?;
        read_properties(output.device)
    }

    fn set_mute(&mut self, output: &Self::Output, muted: bool) -> Result<(), Unavailable> {
        output.verify()?;
        write_property(
            output.device,
            address(PROPERTY_MUTE, SCOPE_OUTPUT),
            if muted { 1u32 } else { 0u32 },
        )
    }

    fn set_volume(&mut self, output: &Self::Output, volume: f32) -> Result<(), Unavailable> {
        output.verify()?;
        if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
            return Err(Unavailable::Unsupported);
        }
        write_property(
            output.device,
            address(PROPERTY_VIRTUAL_MAIN_VOLUME, SCOPE_OUTPUT),
            volume,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coreaudio_selectors_match_the_framework_constants() {
        assert_eq!(SCOPE_GLOBAL, u32::from_be_bytes(*b"glob"));
        assert_eq!(SCOPE_OUTPUT, u32::from_be_bytes(*b"outp"));
        assert_eq!(PROPERTY_DEFAULT_OUTPUT_DEVICE, u32::from_be_bytes(*b"dOut"));
        assert_eq!(PROPERTY_DEVICE_UID, u32::from_be_bytes(*b"uid "));
        assert_eq!(PROPERTY_MUTE, u32::from_be_bytes(*b"mute"));
        assert_eq!(PROPERTY_VIRTUAL_MAIN_VOLUME, u32::from_be_bytes(*b"vmvc"));
    }
}
