//! Native macOS global keyboard shortcuts backed by Carbon `RegisterEventHotKey`
//! and `InstallEventHandler`.
//!
//! ## FFI Safety & Teardown
//! - Carbon's `InstallEventHandler` receives an opaque `u64` registry token in
//!   `inUserData` rather than a raw Rust pointer, so late callbacks cannot
//!   dereference freed Rust memory.
//! - Every `extern "C"` callback entry point catches Rust panics via
//!   `catch_unwind` so unwinding never crosses the Carbon ABI boundary.
//! - Dropping [`MacOsCarbonEventHandler`] removes the token from the global
//!   registry, calls `RemoveEventHandler`, and waits for any cross-thread
//!   in-flight callback before dropping the closure (deferring drop if called
//!   re-entrantly on the dispatching thread).
//! - Dropping [`MacOsShortcutManager`] unregisters all active `EventHotKeyRef`
//!   handles via `UnregisterEventHotKey` and removes the Carbon event handler.

use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, ThreadId},
};
use voxa_platform::{
    Unavailable,
    shortcuts::{
        BackendError, KeyChord, KeyCode, Modifiers, RawKeyEdge, ShortcutBackend, ShortcutId,
        ShortcutManager,
    },
};

const VOXA_HOTKEY_SIGNATURE: u32 = u32::from_be_bytes(*b"Voxa");
const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
const K_EVENT_HOT_KEY_RELEASED: u32 = 6;
const K_EVENT_PARAM_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
const TYPE_EVENT_HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");

/// Carbon `OSStatus` returned when another app or macOS owns the hotkey chord.
pub const EVENT_HOTKEY_EXISTS_ERR: i32 = -9878;
const EVENT_NOT_HANDLED_ERR: i32 = -9874;
const NO_ERR: i32 = 0;

// Carbon modifier flags (`Events.h`).
const CMD_KEY: u32 = 0x0100;
const SHIFT_KEY: u32 = 0x0200;
const OPTION_KEY: u32 = 0x0800;
const CONTROL_KEY: u32 = 0x1000;

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

type EventHandlerProc = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn RegisterEventHotKey(
        in_hot_key_code: u32,
        in_hot_key_modifiers: u32,
        in_hot_key_id: EventHotKeyId,
        in_target: *mut c_void,
        in_options: u32,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(in_hot_key: *mut c_void) -> i32;
    fn InstallEventHandler(
        in_target: *mut c_void,
        in_handler: EventHandlerProc,
        in_num_types: u32,
        in_list: *const EventTypeSpec,
        in_user_data: *mut c_void,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn RemoveEventHandler(in_handler_ref: *mut c_void) -> i32;
    fn GetEventKind(in_event: *mut c_void) -> u32;
    fn GetEventParameter(
        in_event: *mut c_void,
        in_name: u32,
        in_desired_type: u32,
        out_actual_type: *mut u32,
        in_buffer_size: usize,
        out_actual_size: *mut usize,
        out_data: *mut c_void,
    ) -> i32;
}

/// Convert portable [`Modifiers`] into Carbon `RegisterEventHotKey` modifier flags.
pub const fn macos_modifiers(modifiers: Modifiers) -> u32 {
    let mut out = 0u32;
    if modifiers.contains(Modifiers::SUPER) {
        out |= CMD_KEY;
    }
    if modifiers.contains(Modifiers::SHIFT) {
        out |= SHIFT_KEY;
    }
    if modifiers.contains(Modifiers::ALT) {
        out |= OPTION_KEY;
    }
    if modifiers.contains(Modifiers::CONTROL) {
        out |= CONTROL_KEY;
    }
    out
}

/// Convert a portable [`KeyCode`] into a macOS ANSI virtual key code (`kVK_*`).
pub const fn macos_key_code(key: KeyCode) -> Option<u32> {
    match key {
        KeyCode::A => Some(0x00),
        KeyCode::S => Some(0x01),
        KeyCode::D => Some(0x02),
        KeyCode::F => Some(0x03),
        KeyCode::H => Some(0x04),
        KeyCode::G => Some(0x05),
        KeyCode::Z => Some(0x06),
        KeyCode::X => Some(0x07),
        KeyCode::C => Some(0x08),
        KeyCode::V => Some(0x09),
        KeyCode::B => Some(0x0B),
        KeyCode::Q => Some(0x0C),
        KeyCode::W => Some(0x0D),
        KeyCode::E => Some(0x0E),
        KeyCode::R => Some(0x0F),
        KeyCode::Y => Some(0x10),
        KeyCode::T => Some(0x11),
        KeyCode::Digit1 => Some(0x12),
        KeyCode::Digit2 => Some(0x13),
        KeyCode::Digit3 => Some(0x14),
        KeyCode::Digit4 => Some(0x15),
        KeyCode::Digit6 => Some(0x16),
        KeyCode::Digit5 => Some(0x17),
        KeyCode::Equal => Some(0x18),
        KeyCode::Digit9 => Some(0x19),
        KeyCode::Digit7 => Some(0x1A),
        KeyCode::Minus => Some(0x1B),
        KeyCode::Digit8 => Some(0x1C),
        KeyCode::Digit0 => Some(0x1D),
        KeyCode::BracketRight => Some(0x1E),
        KeyCode::O => Some(0x1F),
        KeyCode::U => Some(0x20),
        KeyCode::BracketLeft => Some(0x21),
        KeyCode::I => Some(0x22),
        KeyCode::P => Some(0x23),
        KeyCode::Enter => Some(0x24),
        KeyCode::L => Some(0x25),
        KeyCode::J => Some(0x26),
        KeyCode::Quote => Some(0x27),
        KeyCode::K => Some(0x28),
        KeyCode::Semicolon => Some(0x29),
        KeyCode::Backslash => Some(0x2A),
        KeyCode::Comma => Some(0x2B),
        KeyCode::Slash => Some(0x2C),
        KeyCode::N => Some(0x2D),
        KeyCode::M => Some(0x2E),
        KeyCode::Period => Some(0x2F),
        KeyCode::Tab => Some(0x30),
        KeyCode::Space => Some(0x31),
        KeyCode::Grave => Some(0x32),
        KeyCode::Backspace => Some(0x33),
        KeyCode::Escape => Some(0x35),
        KeyCode::F17 => Some(0x40),
        KeyCode::F18 => Some(0x4F),
        KeyCode::F19 => Some(0x50),
        KeyCode::F20 => Some(0x5A),
        KeyCode::F5 => Some(0x60),
        KeyCode::F6 => Some(0x61),
        KeyCode::F7 => Some(0x62),
        KeyCode::F3 => Some(0x63),
        KeyCode::F8 => Some(0x64),
        KeyCode::F9 => Some(0x65),
        KeyCode::F11 => Some(0x67),
        KeyCode::F13 => Some(0x69),
        KeyCode::F16 => Some(0x6A),
        KeyCode::F14 => Some(0x6B),
        KeyCode::F10 => Some(0x6D),
        KeyCode::F12 => Some(0x6F),
        KeyCode::F15 => Some(0x71),
        KeyCode::Insert => Some(0x72), // kVK_Help
        KeyCode::Home => Some(0x73),
        KeyCode::PageUp => Some(0x74),
        KeyCode::Delete => Some(0x75),
        KeyCode::F4 => Some(0x76),
        KeyCode::End => Some(0x77),
        KeyCode::F2 => Some(0x78),
        KeyCode::PageDown => Some(0x79),
        KeyCode::F1 => Some(0x7A),
        KeyCode::ArrowLeft => Some(0x7B),
        KeyCode::ArrowRight => Some(0x7C),
        KeyCode::ArrowDown => Some(0x7D),
        KeyCode::ArrowUp => Some(0x7E),
    }
}

/// Callback invoked when Carbon dispatches a global hotkey press or release.
pub type HotKeyEdgeCallback = Box<dyn FnMut(ShortcutId, RawKeyEdge) + Send + 'static>;

struct HotKeyCallbackSlot {
    active: AtomicBool,
    running_thread: Mutex<Option<ThreadId>>,
    callback: Mutex<Option<HotKeyEdgeCallback>>,
}

impl HotKeyCallbackSlot {
    fn new(callback: HotKeyEdgeCallback) -> Self {
        Self {
            active: AtomicBool::new(true),
            running_thread: Mutex::new(None),
            callback: Mutex::new(Some(callback)),
        }
    }

    fn dispatch(&self, id: ShortcutId, edge: RawKeyEdge) -> bool {
        if !self.active.load(Ordering::Acquire) {
            return false;
        }
        let mut guard = match self.callback.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !self.active.load(Ordering::Acquire) {
            *guard = None;
            return false;
        }
        let Some(callback) = guard.as_mut() else {
            return false;
        };

        {
            let mut running = match self.running_thread.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *running = Some(thread::current().id());
        }

        // Catch panics so unwinding never crosses the Carbon C ABI boundary.
        let _ = catch_unwind(AssertUnwindSafe(|| callback(id, edge)));

        {
            let mut running = match self.running_thread.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *running = None;
        }

        if !self.active.load(Ordering::Acquire) {
            *guard = None;
        }
        true
    }

    fn teardown(&self) {
        self.active.store(false, Ordering::Release);
        let on_running_thread = {
            let running = match self.running_thread.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *running == Some(thread::current().id())
        };
        if !on_running_thread {
            let mut guard = match self.callback.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = None;
        }
    }
}

static NEXT_HANDLER_TOKEN: AtomicU64 = AtomicU64::new(1);
static HANDLER_REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<HotKeyCallbackSlot>>>> = OnceLock::new();

fn handler_registry() -> &'static Mutex<HashMap<u64, Arc<HotKeyCallbackSlot>>> {
    HANDLER_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dispatch_registered_token(token: u64, id: ShortcutId, edge: RawKeyEdge) -> bool {
    let slot = {
        let guard = match handler_registry().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(&token).cloned()
    };
    slot.is_some_and(|slot| slot.dispatch(id, edge))
}

/// Carbon `EventHandlerProc` entry point for `kEventHotKeyPressed` and
/// `kEventHotKeyReleased`.
///
/// # Safety
/// Invoked by Carbon on the application event target with a valid `event`
/// reference and the opaque `u64` registry token passed as `user_data`.
unsafe extern "C" fn carbon_hotkey_handler(
    _next: *mut c_void,
    event: *mut c_void,
    user_data: *mut c_void,
) -> i32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if event.is_null() {
            return EVENT_NOT_HANDLED_ERR;
        }
        // SAFETY: `event` is a valid non-null Carbon `EventRef` borrowed for
        // the duration of this handler call.
        let kind = unsafe { GetEventKind(event) };
        let edge = match kind {
            K_EVENT_HOT_KEY_PRESSED => RawKeyEdge::Pressed,
            K_EVENT_HOT_KEY_RELEASED => RawKeyEdge::Released,
            _ => return EVENT_NOT_HANDLED_ERR,
        };

        let mut hot_key_id = EventHotKeyId {
            signature: 0,
            id: 0,
        };
        // SAFETY: Reads `EventHotKeyId` into a stack-allocated struct with
        // exact byte size from the borrowed `EventRef`.
        let status = unsafe {
            GetEventParameter(
                event,
                K_EVENT_PARAM_DIRECT_OBJECT,
                TYPE_EVENT_HOT_KEY_ID,
                ptr::null_mut(),
                size_of::<EventHotKeyId>(),
                ptr::null_mut(),
                ptr::addr_of_mut!(hot_key_id).cast::<c_void>(),
            )
        };
        if status != NO_ERR || hot_key_id.signature != VOXA_HOTKEY_SIGNATURE {
            return EVENT_NOT_HANDLED_ERR;
        }

        let token = user_data as usize as u64;
        if dispatch_registered_token(token, ShortcutId::new(hot_key_id.id), edge) {
            NO_ERR
        } else {
            EVENT_NOT_HANDLED_ERR
        }
    }));

    result.unwrap_or(EVENT_NOT_HANDLED_ERR)
}

/// Owned Carbon global hotkey event handler installed on the application event
/// target. Removes the handler and drops its callback deterministically on drop.
pub struct MacOsCarbonEventHandler {
    token: u64,
    slot: Arc<HotKeyCallbackSlot>,
    handler_ref: *mut c_void,
}

impl MacOsCarbonEventHandler {
    /// Installs a Carbon handler for `kEventHotKeyPressed` and
    /// `kEventHotKeyReleased` on `GetApplicationEventTarget()`.
    pub fn install(
        callback: impl FnMut(ShortcutId, RawKeyEdge) + Send + 'static,
    ) -> Result<Self, Unavailable> {
        // SAFETY: Passive accessor for the process's Carbon event target.
        let target = unsafe { GetApplicationEventTarget() };
        if target.is_null() {
            return Err(Unavailable::Unsupported);
        }

        let token = NEXT_HANDLER_TOKEN.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(HotKeyCallbackSlot::new(Box::new(callback)));
        {
            let mut guard = match handler_registry().lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.insert(token, Arc::clone(&slot));
        }

        let specs = [
            EventTypeSpec {
                event_class: K_EVENT_CLASS_KEYBOARD,
                event_kind: K_EVENT_HOT_KEY_PRESSED,
            },
            EventTypeSpec {
                event_class: K_EVENT_CLASS_KEYBOARD,
                event_kind: K_EVENT_HOT_KEY_RELEASED,
            },
        ];
        let mut handler_ref: *mut c_void = ptr::null_mut();

        // SAFETY: `target` is non-null, `specs` is a valid 2-element array for
        // the duration of `InstallEventHandler`, and `token` is an opaque
        // integer ID rather than a Rust pointer.
        let status = unsafe {
            InstallEventHandler(
                target,
                carbon_hotkey_handler,
                specs.len() as u32,
                specs.as_ptr(),
                token as usize as *mut c_void,
                &mut handler_ref,
            )
        };

        if status != NO_ERR || handler_ref.is_null() {
            let mut guard = match handler_registry().lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.remove(&token);
            slot.teardown();
            return Err(Unavailable::TemporarilyUnavailable);
        }

        Ok(Self {
            token,
            slot,
            handler_ref,
        })
    }

    /// Explicitly removes the Carbon event handler and tears down its callback.
    pub fn teardown(mut self) {
        self.teardown_inner();
    }

    fn teardown_inner(&mut self) {
        {
            let mut guard = match handler_registry().lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.remove(&self.token);
        }
        if !self.handler_ref.is_null() {
            // SAFETY: `self.handler_ref` was returned by `InstallEventHandler`
            // and is removed at most once.
            unsafe {
                let _ = RemoveEventHandler(self.handler_ref);
            }
            self.handler_ref = ptr::null_mut();
        }
        self.slot.teardown();
    }
}

impl Drop for MacOsCarbonEventHandler {
    fn drop(&mut self) {
        self.teardown_inner();
    }
}

/// Low-level Carbon hotkey operations abstracted for deterministic unit tests
/// (conflict codes, unavailable event target) alongside live Carbon execution.
pub trait CarbonHotKeyOps {
    type Handle;

    fn event_target_available(&self) -> bool;

    fn register_hot_key(
        &mut self,
        id: u32,
        key_code: u32,
        modifiers: u32,
    ) -> Result<Self::Handle, i32>;

    fn unregister_hot_key(&mut self, handle: Self::Handle);
}

/// Owned native Carbon `EventHotKeyRef` handle.
pub struct CarbonHotKeyHandle {
    raw: *mut c_void,
}

/// Live macOS Carbon hotkey operations backed by `RegisterEventHotKey` /
/// `UnregisterEventHotKey`.
#[derive(Debug, Default)]
pub struct LiveCarbonOps;

impl CarbonHotKeyOps for LiveCarbonOps {
    type Handle = CarbonHotKeyHandle;

    fn event_target_available(&self) -> bool {
        // SAFETY: Passive Carbon accessor; never registers or mutates state.
        unsafe { !GetApplicationEventTarget().is_null() }
    }

    fn register_hot_key(
        &mut self,
        id: u32,
        key_code: u32,
        modifiers: u32,
    ) -> Result<Self::Handle, i32> {
        // SAFETY: `GetApplicationEventTarget` returns the process's Carbon
        // event target. `RegisterEventHotKey` writes an owned `EventHotKeyRef`
        // into `ref_out` when it returns `noErr` (0).
        unsafe {
            let target = GetApplicationEventTarget();
            if target.is_null() {
                return Err(-50); // paramErr
            }
            let mut ref_out: *mut c_void = ptr::null_mut();
            let hot_key_id = EventHotKeyId {
                signature: VOXA_HOTKEY_SIGNATURE,
                id,
            };
            let status =
                RegisterEventHotKey(key_code, modifiers, hot_key_id, target, 0, &mut ref_out);
            if status == NO_ERR && !ref_out.is_null() {
                Ok(CarbonHotKeyHandle { raw: ref_out })
            } else if status != NO_ERR {
                Err(status)
            } else {
                Err(-50)
            }
        }
    }

    fn unregister_hot_key(&mut self, handle: Self::Handle) {
        if !handle.raw.is_null() {
            // SAFETY: `handle.raw` was returned by `RegisterEventHotKey` and
            // is unregistered exactly once when this owned handle is consumed.
            unsafe {
                let _ = UnregisterEventHotKey(handle.raw);
            }
        }
    }
}

/// macOS implementation of [`ShortcutBackend`].
pub struct MacOsShortcutBackend<O: CarbonHotKeyOps = LiveCarbonOps> {
    ops: O,
}

impl MacOsShortcutBackend<LiveCarbonOps> {
    pub const fn new() -> Self {
        Self { ops: LiveCarbonOps }
    }
}

impl Default for MacOsShortcutBackend<LiveCarbonOps> {
    fn default() -> Self {
        Self::new()
    }
}

impl<O: CarbonHotKeyOps> MacOsShortcutBackend<O> {
    pub const fn with_ops(ops: O) -> Self {
        Self { ops }
    }

    pub fn ops(&self) -> &O {
        &self.ops
    }

    pub fn ops_mut(&mut self) -> &mut O {
        &mut self.ops
    }
}

impl<O: CarbonHotKeyOps> ShortcutBackend for MacOsShortcutBackend<O> {
    type Token = O::Handle;

    fn availability(&self) -> Result<(), Unavailable> {
        if self.ops.event_target_available() {
            Ok(())
        } else {
            Err(Unavailable::Unsupported)
        }
    }

    fn register_native(
        &mut self,
        native_id: ShortcutId,
        chord: KeyChord,
    ) -> Result<Self::Token, BackendError> {
        if !self.ops.event_target_available() {
            return Err(BackendError::Unavailable(Unavailable::Unsupported));
        }
        let key_code =
            macos_key_code(chord.key).ok_or(BackendError::Unavailable(Unavailable::Unsupported))?;
        let modifiers = macos_modifiers(chord.modifiers);

        self.ops
            .register_hot_key(native_id.raw(), key_code, modifiers)
            .map_err(|status| {
                if status == EVENT_HOTKEY_EXISTS_ERR {
                    BackendError::SystemConflict
                } else {
                    BackendError::Unavailable(Unavailable::TemporarilyUnavailable)
                }
            })
    }

    fn unregister_native(&mut self, token: Self::Token) {
        self.ops.unregister_hot_key(token);
    }
}

/// Convenience alias for a macOS global [`ShortcutManager`].
pub type MacOsShortcutManager<O = LiveCarbonOps> = ShortcutManager<MacOsShortcutBackend<O>>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicUsize;
    use voxa_platform::{
        Fallback, Shortcut,
        shortcuts::{ShortcutError, ShortcutEvent, ShortcutEventKind, ShortcutMode, ShortcutSpec},
    };

    #[derive(Default)]
    struct MockCarbonOps {
        available: bool,
        system_conflicts: HashSet<(u32, u32)>,
        registered: HashMap<u32, (u32, u32)>,
        unregistered: usize,
    }

    impl MockCarbonOps {
        fn available() -> Self {
            Self {
                available: true,
                ..Self::default()
            }
        }
    }

    impl CarbonHotKeyOps for MockCarbonOps {
        type Handle = u32;

        fn event_target_available(&self) -> bool {
            self.available
        }

        fn register_hot_key(
            &mut self,
            id: u32,
            key_code: u32,
            modifiers: u32,
        ) -> Result<Self::Handle, i32> {
            if !self.available {
                return Err(-50);
            }
            if self.system_conflicts.contains(&(key_code, modifiers))
                || self
                    .registered
                    .values()
                    .any(|&v| v == (key_code, modifiers))
            {
                return Err(EVENT_HOTKEY_EXISTS_ERR);
            }
            self.registered.insert(id, (key_code, modifiers));
            Ok(id)
        }

        fn unregister_hot_key(&mut self, handle: Self::Handle) {
            self.unregistered += 1;
            self.registered.remove(&handle);
        }
    }

    #[test]
    fn key_and_modifier_mapping_matches_carbon_constants() {
        assert_eq!(macos_key_code(KeyCode::A), Some(0x00));
        assert_eq!(macos_key_code(KeyCode::Space), Some(0x31));
        assert_eq!(macos_key_code(KeyCode::F19), Some(0x50));
        assert_eq!(
            macos_modifiers(
                Modifiers::SUPER | Modifiers::SHIFT | Modifiers::ALT | Modifiers::CONTROL
            ),
            CMD_KEY | SHIFT_KEY | OPTION_KEY | CONTROL_KEY
        );
    }

    #[test]
    fn live_carbon_register_rebind_and_handler_install_teardown() {
        // Install and cleanly tear down a real Carbon event handler.
        let handler = MacOsCarbonEventHandler::install(|_, _| {}).unwrap();
        let token = handler.token;
        handler.teardown();
        assert!(!dispatch_registered_token(
            token,
            ShortcutId::new(1),
            RawKeyEdge::Pressed
        ));

        // Register obscure F19/F20 chords with all four modifiers so they
        // never conflict with macOS system shortcuts, then rebind and drop.
        let all_mods = Modifiers::SUPER | Modifiers::SHIFT | Modifiers::ALT | Modifiers::CONTROL;
        let chord1 = KeyChord::new(all_mods, KeyCode::F19);
        let chord2 = KeyChord::new(all_mods, KeyCode::F20);

        let mut mgr = MacOsShortcutManager::new(MacOsShortcutBackend::new());
        assert_eq!(mgr.availability(), Ok(()));

        let id = mgr
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                chord1,
                ShortcutMode::PressAndRelease,
            ))
            .unwrap();
        assert_eq!(mgr.len(), 1);

        // Rebind live Carbon hotkey from F19 to F20.
        assert_eq!(
            mgr.rebind(
                id,
                ShortcutSpec::new(Shortcut::HoldToTalk, chord2, ShortcutMode::PressAndRelease),
            ),
            Ok(None)
        );
        assert_eq!(mgr.get(id).unwrap().chord, chord2);

        drop(mgr);
    }

    #[test]
    fn carbon_system_conflict_rebind_rollback_and_focus_loss() {
        let mut ops = MockCarbonOps::available();
        let system_chord = KeyChord::new(Modifiers::SUPER, KeyCode::Space);
        ops.system_conflicts.insert((
            macos_key_code(system_chord.key).unwrap(),
            macos_modifiers(system_chord.modifiers),
        ));

        let mut mgr = MacOsShortcutManager::new(MacOsShortcutBackend::with_ops(ops));
        let hold_chord = KeyChord::new(Modifiers::ALT, KeyCode::Space);
        let id = mgr
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                hold_chord,
                ShortcutMode::PressAndRelease,
            ))
            .unwrap();

        // System conflict (`eventHotKeyExistsErr`) during rebind preserves existing binding.
        let err = mgr
            .rebind(
                id,
                ShortcutSpec::new(
                    Shortcut::HoldToTalk,
                    system_chord,
                    ShortcutMode::PressAndRelease,
                ),
            )
            .unwrap_err();
        assert_eq!(
            err,
            ShortcutError::SystemConflict {
                chord: system_chord
            }
        );
        assert_eq!(err.fallback(), Fallback::SelectAnotherShortcut);
        assert_eq!(mgr.get(id).unwrap().chord, hold_chord);
        assert_eq!(mgr.backend().ops().unregistered, 0);

        // Press and lose focus -> synthetic release without stuck key.
        let native_id = mgr.native_id(id).unwrap();
        assert_eq!(
            mgr.handle_edge(native_id, RawKeyEdge::Pressed)
                .unwrap()
                .kind,
            ShortcutEventKind::Pressed
        );
        assert_eq!(
            mgr.on_focus_lost(),
            vec![ShortcutEvent {
                id,
                action: Shortcut::HoldToTalk,
                chord: hold_chord,
                kind: ShortcutEventKind::Released,
                synthetic: true,
            }]
        );
        assert!(!mgr.is_pressed(id));
    }

    #[test]
    fn unavailable_carbon_event_target_reports_use_app_controls_fallback() {
        let ops = MockCarbonOps::default(); // available = false
        let mut mgr = MacOsShortcutManager::new(MacOsShortcutBackend::with_ops(ops));
        assert_eq!(mgr.availability(), Err(Unavailable::Unsupported));
        assert_eq!(mgr.fallback(), Some(Fallback::UseAppControls));

        let err = mgr
            .register(ShortcutSpec::new(
                Shortcut::ToggleRecording,
                KeyChord::new(Modifiers::NONE, KeyCode::F19),
                ShortcutMode::Toggle,
            ))
            .unwrap_err();
        assert_eq!(err, ShortcutError::Unavailable(Unavailable::Unsupported));
        assert_eq!(err.fallback(), Fallback::UseAppControls);
    }

    #[test]
    fn callback_slot_reentrant_teardown_and_late_dispatch_are_safe() {
        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let slot = Arc::new(HotKeyCallbackSlot::new(Box::new(move |_, _| {
            count_cb.fetch_add(1, Ordering::Relaxed);
        })));

        assert!(slot.dispatch(ShortcutId::new(1), RawKeyEdge::Pressed));
        assert_eq!(count.load(Ordering::Relaxed), 1);

        slot.teardown();
        assert!(!slot.dispatch(ShortcutId::new(1), RawKeyEdge::Released));
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
