//! Apple Events media player adapter for macOS.
//!
//! Targets already-running Apple Music (`com.apple.Music`) and Apple TV
//! (`com.apple.TV`) processes directly by kernel process identifier so a
//! query or playback command can never launch or relaunch a player. Every
//! Apple Event uses a bounded 0.5-second timeout (`kAEWaitReply |
//! kAENeverInteract`) and never prompts for user interaction.
//!
//! Player bundle identifiers, PIDs and track identities are kept private and
//! never logged.

use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
};
use voxa_platform::{
    Unavailable,
    media::{MediaPlaybackState, MediaPlayerControl, MediaPlayerSnapshot, MediaTrackId},
};

type OsErr = i16;
type OsStatus = i32;
type FourCc = u32;

const fn fourcc(bytes: [u8; 4]) -> FourCc {
    u32::from_be_bytes(bytes)
}

const SUPPORTED_BUNDLES: [&CStr; 2] = [c"com.apple.Music", c"com.apple.TV"];

// Apple Event descriptor types, keywords and suites.
const K_AE_CORE_SUITE: FourCc = fourcc(*b"core");
const K_AE_GET_DATA: FourCc = fourcc(*b"getd");
const TYPE_PROPERTY: FourCc = fourcc(*b"prop");
const KEY_AE_DESIRED_CLASS: FourCc = fourcc(*b"want");
const KEY_AE_KEY_FORM: FourCc = fourcc(*b"form");
const FORM_PROPERTY_ID: FourCc = fourcc(*b"prop");
const KEY_AE_KEY_DATA: FourCc = fourcc(*b"seld");
const KEY_AE_CONTAINER: FourCc = fourcc(*b"from");
const TYPE_OBJECT_SPECIFIER: FourCc = fourcc(*b"obj ");
const KEY_DIRECT_OBJECT: FourCc = fourcc(*b"----");
const KEY_ERROR_NUMBER: FourCc = fourcc(*b"errn");
const TYPE_SINT32: FourCc = fourcc(*b"long");
const TYPE_TYPE: FourCc = fourcc(*b"type");
const TYPE_ENUMERATED: FourCc = fourcc(*b"enum");
const TYPE_NULL: FourCc = fourcc(*b"null");
const TYPE_IEEE64_FLOAT: FourCc = fourcc(*b"doub");
const TYPE_UTF8_TEXT: FourCc = fourcc(*b"utf8");
const TYPE_WILD_CARD: FourCc = fourcc(*b"****");
const TYPE_KERNEL_PROCESS_ID: FourCc = fourcc(*b"kpid");
const C_MISSING_VALUE: FourCc = fourcc(*b"msng");

const K_AUTO_GENERATE_RETURN_ID: i16 = -1;
const K_ANY_TRANSACTION_ID: i32 = 0;
const K_AE_WAIT_REPLY: i32 = 0x0000_0003;
const K_AE_NEVER_INTERACT: i32 = 0x0000_0010;
// 1 tick = 1/60s, so 30 ticks = 0.5 seconds (matching legacy timeout:0.5).
const REPLY_TIMEOUT_TICKS: isize = 30;
const MAX_TRACK_ID_BYTES: isize = 4096;

// Music and TV scripting suite codes.
const SUITE_MEDIA_HOOK: FourCc = fourcc(*b"hook");
const CMD_PAUSE: FourCc = fourcc(*b"Paus");
const CMD_PLAY: FourCc = fourcc(*b"Play");
const PROP_PLAYER_STATE: FourCc = fourcc(*b"pPlS");
const PROP_CURRENT_TRACK: FourCc = fourcc(*b"pTrk");
const PROP_PERSISTENT_ID: FourCc = fourcc(*b"pPIS");
const PROP_PLAYER_POSITION: FourCc = fourcc(*b"pPos");
const STATE_PLAYING: FourCc = fourcc(*b"kPSP");
const STATE_PAUSED: FourCc = fourcc(*b"kPSp");
const STATE_STOPPED: FourCc = fourcc(*b"kPSS");

// Carbon AEDataModel.h uses 2-byte mac68k packing for AEDesc.
#[repr(C, packed(2))]
struct AeDesc {
    descriptor_type: FourCc,
    data_handle: *mut c_void,
}

const _: () = {
    assert!(std::mem::size_of::<AeDesc>() == 12);
    assert!(std::mem::align_of::<AeDesc>() == 2);
    assert!(std::mem::offset_of!(AeDesc, data_handle) == 4);
};

impl AeDesc {
    const fn null() -> Self {
        Self {
            descriptor_type: TYPE_NULL,
            data_handle: ptr::null_mut(),
        }
    }
}

struct OwnedDesc(AeDesc);

impl OwnedDesc {
    fn null() -> Self {
        Self(AeDesc::null())
    }

    fn descriptor_type(&self) -> FourCc {
        // SAFETY: Reading a `u32` field from a packed struct by value.
        self.0.descriptor_type
    }

    fn from_bytes(type_code: FourCc, bytes: &[u8]) -> Option<Self> {
        let mut desc = AeDesc::null();
        let len = isize::try_from(bytes.len()).ok()?;
        // SAFETY: `bytes` is live for the synchronous copy performed by
        // `AECreateDesc`; on success `desc` is owned and disposed on drop.
        let err = unsafe { AECreateDesc(type_code, bytes.as_ptr().cast(), len, &mut desc) };
        (err == 0).then_some(Self(desc))
    }

    fn from_fourcc(type_code: FourCc, value: FourCc) -> Option<Self> {
        Self::from_bytes(type_code, &value.to_ne_bytes())
    }

    fn from_pid(pid: i32) -> Option<Self> {
        Self::from_bytes(TYPE_KERNEL_PROCESS_ID, &pid.to_ne_bytes())
    }

    fn coerce(&self, to_type: FourCc) -> Option<Self> {
        let mut coerced = AeDesc::null();
        // SAFETY: `self.0` is an initialized descriptor and `coerced` receives
        // a newly allocated descriptor on success.
        let err = unsafe { AECoerceDesc(&self.0, to_type, &mut coerced) };
        (err == 0).then_some(Self(coerced))
    }

    fn read_fixed<T: Copy>(&self) -> Option<T> {
        let expected = isize::try_from(std::mem::size_of::<T>()).ok()?;
        // SAFETY: `self.0` is an initialized descriptor.
        let actual = unsafe { AEGetDescDataSize(&self.0) };
        if actual != expected {
            return None;
        }
        let mut out = std::mem::MaybeUninit::<T>::uninit();
        // SAFETY: `out` has capacity `expected` matching `actual`.
        let err = unsafe { AEGetDescData(&self.0, out.as_mut_ptr().cast(), expected) };
        if err != 0 {
            return None;
        }
        // SAFETY: `AEGetDescData` succeeded and initialized all bytes of `out`.
        Some(unsafe { out.assume_init() })
    }

    fn read_utf8_bytes(&self) -> Option<Vec<u8>> {
        let coerced = if self.descriptor_type() == TYPE_UTF8_TEXT {
            None
        } else {
            Some(self.coerce(TYPE_UTF8_TEXT)?)
        };
        let source = coerced.as_ref().unwrap_or(self);
        // SAFETY: `source.0` is an initialized UTF-8 descriptor.
        let size = unsafe { AEGetDescDataSize(&source.0) };
        if size <= 0 || size > MAX_TRACK_ID_BYTES {
            return None;
        }
        let mut buffer = vec![0u8; size as usize];
        // SAFETY: `buffer` has length `size` and receives the copied bytes.
        let err = unsafe { AEGetDescData(&source.0, buffer.as_mut_ptr().cast(), size) };
        (err == 0).then_some(buffer)
    }
}

impl Drop for OwnedDesc {
    fn drop(&mut self) {
        // SAFETY: Every `OwnedDesc` is initialized (at minimum `typeNull`) and
        // disposed once on drop.
        unsafe {
            let _ = AEDisposeDesc(&mut self.0);
        }
    }
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AECreateDesc(
        type_code: FourCc,
        data_ptr: *const c_void,
        data_size: isize,
        result: *mut AeDesc,
    ) -> OsErr;
    fn AECreateAppleEvent(
        event_class: FourCc,
        event_id: FourCc,
        target: *const AeDesc,
        return_id: i16,
        transaction_id: i32,
        result: *mut AeDesc,
    ) -> OsErr;
    fn AECreateList(
        factoring_ptr: *const c_void,
        factored_size: isize,
        is_record: u8,
        result_list: *mut AeDesc,
    ) -> OsErr;
    fn AEPutParamDesc(event: *mut AeDesc, keyword: FourCc, desc: *const AeDesc) -> OsErr;
    fn AECoerceDesc(desc: *const AeDesc, to_type: FourCc, result: *mut AeDesc) -> OsErr;
    fn AESendMessage(
        event: *const AeDesc,
        reply: *mut AeDesc,
        send_mode: i32,
        timeout_in_ticks: isize,
    ) -> OsStatus;
    fn AEGetParamDesc(
        event: *const AeDesc,
        keyword: FourCc,
        desired_type: FourCc,
        result: *mut AeDesc,
    ) -> OsErr;
    fn AEGetDescDataSize(desc: *const AeDesc) -> isize;
    fn AEGetDescData(desc: *const AeDesc, data_ptr: *mut c_void, max_size: isize) -> OsErr;
    fn AEDisposeDesc(desc: *mut AeDesc) -> OsErr;
}

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    fn push() -> Self {
        // SAFETY: Paired with `objc_autoreleasePoolPop` in `Drop`.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `objc_autoreleasePoolPush` on this
        // thread and is popped once.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

/// Enumerate non-terminated PIDs for one bundle identifier without launching
/// the application.
fn running_pids_for_bundle(bundle: &CStr) -> Vec<i32> {
    let _pool = AutoreleasePool::push();
    // SAFETY: Standard Foundation/AppKit classes and selectors invoked with
    // exact C ABI function pointer casts inside an active autorelease pool.
    unsafe {
        let ns_string_class = objc_getClass(c"NSString".as_ptr());
        let ns_app_class = objc_getClass(c"NSRunningApplication".as_ptr());
        if ns_string_class.is_null() || ns_app_class.is_null() {
            return Vec::new();
        }
        let sel_utf8 = sel_registerName(c"stringWithUTF8String:".as_ptr());
        let sel_running = sel_registerName(c"runningApplicationsWithBundleIdentifier:".as_ptr());
        let sel_count = sel_registerName(c"count".as_ptr());
        let sel_object_at = sel_registerName(c"objectAtIndex:".as_ptr());
        let sel_terminated = sel_registerName(c"isTerminated".as_ptr());
        let sel_pid = sel_registerName(c"processIdentifier".as_ptr());

        let msg_utf8: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_running: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
        let msg_count: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_object_at: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_terminated: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8 =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_pid: unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32 =
            std::mem::transmute(objc_msgSend as *const ());

        let bundle_str = msg_utf8(ns_string_class, sel_utf8, bundle.as_ptr());
        if bundle_str.is_null() {
            return Vec::new();
        }
        let apps = msg_running(ns_app_class, sel_running, bundle_str);
        if apps.is_null() {
            return Vec::new();
        }
        let count = msg_count(apps, sel_count);
        let mut pids = Vec::with_capacity(count);
        for index in 0..count {
            let app = msg_object_at(apps, sel_object_at, index);
            if app.is_null() || msg_terminated(app, sel_terminated) != 0 {
                continue;
            }
            let pid = msg_pid(app, sel_pid);
            if pid > 0 {
                pids.push(pid);
            }
        }
        pids
    }
}

fn media_property(code: FourCc, container: Option<&OwnedDesc>) -> Option<OwnedDesc> {
    let mut record = AeDesc::null();
    // SAFETY: `AECreateList` with `is_record = 1` initializes an AERecord.
    if unsafe { AECreateList(ptr::null(), 0, 1, &mut record) } != 0 {
        return None;
    }
    let mut record = OwnedDesc(record);
    let desired = OwnedDesc::from_fourcc(TYPE_TYPE, TYPE_PROPERTY)?;
    let key_form = OwnedDesc::from_fourcc(TYPE_ENUMERATED, FORM_PROPERTY_ID)?;
    let key_data = OwnedDesc::from_fourcc(TYPE_TYPE, code)?;
    let null_container = OwnedDesc::null();
    let container_desc = container.unwrap_or(&null_container);
    // SAFETY: `record.0` is a valid AERecord and every inserted descriptor is
    // initialized.
    unsafe {
        if AEPutParamDesc(&mut record.0, KEY_AE_DESIRED_CLASS, &desired.0) != 0
            || AEPutParamDesc(&mut record.0, KEY_AE_KEY_FORM, &key_form.0) != 0
            || AEPutParamDesc(&mut record.0, KEY_AE_KEY_DATA, &key_data.0) != 0
            || AEPutParamDesc(&mut record.0, KEY_AE_CONTAINER, &container_desc.0) != 0
        {
            return None;
        }
    }
    record.coerce(TYPE_OBJECT_SPECIFIER)
}

fn send_event(pid: i32, command: FourCc, property: Option<&OwnedDesc>) -> Option<OwnedDesc> {
    let target = OwnedDesc::from_pid(pid)?;
    let event_class = if property.is_some() {
        K_AE_CORE_SUITE
    } else {
        SUITE_MEDIA_HOOK
    };
    let mut event = AeDesc::null();
    // SAFETY: `target.0` is a valid `typeKernelProcessID` descriptor.
    let err = unsafe {
        AECreateAppleEvent(
            event_class,
            command,
            &target.0,
            K_AUTO_GENERATE_RETURN_ID,
            K_ANY_TRANSACTION_ID,
            &mut event,
        )
    };
    if err != 0 {
        return None;
    }
    let mut event = OwnedDesc(event);
    if let Some(prop) = property {
        // SAFETY: Both `event.0` and `prop.0` are valid initialized descriptors.
        if unsafe { AEPutParamDesc(&mut event.0, KEY_DIRECT_OBJECT, &prop.0) } != 0 {
            return None;
        }
    }
    let mut reply = AeDesc::null();
    // SAFETY: Synchronous, bounded non-interactive Apple Event send.
    let status = unsafe {
        AESendMessage(
            &event.0,
            &mut reply,
            K_AE_WAIT_REPLY | K_AE_NEVER_INTERACT,
            REPLY_TIMEOUT_TICKS,
        )
    };
    if status != 0 {
        return None;
    }
    let reply = OwnedDesc(reply);
    // Check `keyErrorNumber` on the reply; a non-zero error means the player
    // rejected or failed the command.
    let mut err_desc = AeDesc::null();
    // SAFETY: `reply.0` is a valid reply Apple Event.
    if unsafe { AEGetParamDesc(&reply.0, KEY_ERROR_NUMBER, TYPE_SINT32, &mut err_desc) } == 0 {
        let err_desc = OwnedDesc(err_desc);
        if err_desc.read_fixed::<i32>().unwrap_or(0) != 0 {
            return None;
        }
    }
    if property.is_some() {
        let mut direct = AeDesc::null();
        // SAFETY: `reply.0` is a valid reply Apple Event.
        if unsafe { AEGetParamDesc(&reply.0, KEY_DIRECT_OBJECT, TYPE_WILD_CARD, &mut direct) } != 0
        {
            return None;
        }
        Some(OwnedDesc(direct))
    } else {
        Some(reply)
    }
}

fn playback_state_from_fourcc(code: FourCc) -> MediaPlaybackState {
    match code {
        STATE_PLAYING => MediaPlaybackState::Playing,
        STATE_PAUSED => MediaPlaybackState::Paused,
        STATE_STOPPED => MediaPlaybackState::Stopped,
        _ => MediaPlaybackState::Other,
    }
}

fn read_state(pid: i32) -> Option<MediaPlaybackState> {
    let property = media_property(PROP_PLAYER_STATE, None)?;
    let reply = send_event(pid, K_AE_GET_DATA, Some(&property))?;
    let code = if reply.descriptor_type() == TYPE_ENUMERATED {
        reply.read_fixed::<FourCc>()?
    } else {
        reply.coerce(TYPE_ENUMERATED)?.read_fixed::<FourCc>()?
    };
    Some(playback_state_from_fourcc(code))
}

fn read_track(pid: i32) -> Option<MediaTrackId> {
    let track_prop = media_property(PROP_CURRENT_TRACK, None)?;
    let id_prop = media_property(PROP_PERSISTENT_ID, Some(&track_prop))?;
    let reply = send_event(pid, K_AE_GET_DATA, Some(&id_prop))?;
    if reply.descriptor_type() == TYPE_NULL {
        return None;
    }
    if reply.descriptor_type() == TYPE_TYPE && reply.read_fixed::<FourCc>() == Some(C_MISSING_VALUE)
    {
        return None;
    }
    let bytes = reply.read_utf8_bytes()?;
    MediaTrackId::new(bytes)
}

fn read_position(pid: i32) -> Option<f64> {
    let property = media_property(PROP_PLAYER_POSITION, None)?;
    let reply = send_event(pid, K_AE_GET_DATA, Some(&property))?;
    let coerced = if reply.descriptor_type() == TYPE_IEEE64_FLOAT {
        None
    } else {
        Some(reply.coerce(TYPE_IEEE64_FLOAT)?)
    };
    let value = coerced.as_ref().unwrap_or(&reply).read_fixed::<f64>()?;
    value.is_finite().then_some(value)
}

/// Handle for one running macOS media player instance.
///
/// Deliberately omits `Debug` and `Display` so bundle identifiers and PIDs
/// cannot leak into diagnostics.
pub struct MacOsMediaPlayer {
    bundle_id: &'static CStr,
    pid: i32,
}

impl MacOsMediaPlayer {
    fn verify_running(&self) -> Result<(), Unavailable> {
        if running_pids_for_bundle(self.bundle_id).contains(&self.pid) {
            Ok(())
        } else {
            Err(Unavailable::TemporarilyUnavailable)
        }
    }
}

/// Apple Events implementation of [`MediaPlayerControl`] for Apple Music and
/// Apple TV.
#[derive(Debug, Default)]
pub struct MacOsMediaControl;

impl MacOsMediaControl {
    pub const fn new() -> Self {
        Self
    }
}

impl MediaPlayerControl for MacOsMediaControl {
    type Player = MacOsMediaPlayer;

    fn running_players(&mut self) -> Result<Vec<Self::Player>, Unavailable> {
        let mut players = Vec::new();
        for bundle_id in SUPPORTED_BUNDLES {
            if let Some(&pid) = running_pids_for_bundle(bundle_id).first() {
                players.push(MacOsMediaPlayer { bundle_id, pid });
            }
        }
        Ok(players)
    }

    fn snapshot(&mut self, player: &Self::Player) -> Result<MediaPlayerSnapshot, Unavailable> {
        player.verify_running()?;
        let state = read_state(player.pid).ok_or(Unavailable::TemporarilyUnavailable)?;
        let track = read_track(player.pid);
        let position = read_position(player.pid);
        Ok(MediaPlayerSnapshot::new(state, track, position))
    }

    fn pause(&mut self, player: &Self::Player) -> Result<(), Unavailable> {
        player.verify_running()?;
        send_event(player.pid, CMD_PAUSE, None)
            .map(|_| ())
            .ok_or(Unavailable::TemporarilyUnavailable)
    }

    fn resume(&mut self, player: &Self::Player) -> Result<(), Unavailable> {
        player.verify_running()?;
        send_event(player.pid, CMD_PLAY, None)
            .map(|_| ())
            .ok_or(Unavailable::TemporarilyUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_event_constants_and_state_mapping_match_scripting_suite() {
        assert_eq!(K_AE_CORE_SUITE, u32::from_be_bytes(*b"core"));
        assert_eq!(K_AE_GET_DATA, u32::from_be_bytes(*b"getd"));
        assert_eq!(SUITE_MEDIA_HOOK, u32::from_be_bytes(*b"hook"));
        assert_eq!(CMD_PAUSE, u32::from_be_bytes(*b"Paus"));
        assert_eq!(CMD_PLAY, u32::from_be_bytes(*b"Play"));
        assert_eq!(PROP_PLAYER_STATE, u32::from_be_bytes(*b"pPlS"));
        assert_eq!(PROP_CURRENT_TRACK, u32::from_be_bytes(*b"pTrk"));
        assert_eq!(PROP_PERSISTENT_ID, u32::from_be_bytes(*b"pPIS"));
        assert_eq!(PROP_PLAYER_POSITION, u32::from_be_bytes(*b"pPos"));
        assert_eq!(
            playback_state_from_fourcc(STATE_PLAYING),
            MediaPlaybackState::Playing
        );
        assert_eq!(
            playback_state_from_fourcc(STATE_PAUSED),
            MediaPlaybackState::Paused
        );
        assert_eq!(
            playback_state_from_fourcc(STATE_STOPPED),
            MediaPlaybackState::Stopped
        );
        assert_eq!(
            playback_state_from_fourcc(fourcc(*b"????")),
            MediaPlaybackState::Other
        );
    }

    #[test]
    fn property_specifier_and_pid_descriptors_build_and_dispose_cleanly() {
        let state_prop = media_property(PROP_PLAYER_STATE, None).unwrap();
        assert_eq!(state_prop.descriptor_type(), TYPE_OBJECT_SPECIFIER);

        let track_prop = media_property(PROP_CURRENT_TRACK, None).unwrap();
        let id_prop = media_property(PROP_PERSISTENT_ID, Some(&track_prop)).unwrap();
        assert_eq!(id_prop.descriptor_type(), TYPE_OBJECT_SPECIFIER);

        let pid_desc = OwnedDesc::from_pid(std::process::id() as i32).unwrap();
        assert_eq!(pid_desc.descriptor_type(), TYPE_KERNEL_PROCESS_ID);
        assert_eq!(
            pid_desc.read_fixed::<i32>(),
            Some(std::process::id() as i32)
        );
    }

    #[test]
    fn running_players_query_is_passive_and_succeeds() {
        let mut control = MacOsMediaControl::new();
        let players = control.running_players().unwrap();
        assert!(players.len() <= SUPPORTED_BUNDLES.len());
    }

    #[test]
    fn non_running_player_handle_is_rejected_without_launching() {
        let mut control = MacOsMediaControl::new();
        let bogus = MacOsMediaPlayer {
            bundle_id: c"sh.codework.voxa.nonexistent.player",
            pid: i32::MAX,
        };
        assert_eq!(
            control.snapshot(&bogus),
            Err(Unavailable::TemporarilyUnavailable)
        );
        assert_eq!(
            control.pause(&bogus),
            Err(Unavailable::TemporarilyUnavailable)
        );
        assert_eq!(
            control.resume(&bogus),
            Err(Unavailable::TemporarilyUnavailable)
        );
    }
}
