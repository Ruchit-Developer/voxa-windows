//! Linux global keyboard shortcuts for X11 (`XGrabKey` / `XUngrabKey`) and
//! Wayland (`org.freedesktop.portal.GlobalShortcuts`).
//!
//! Wayland sessions with an unavailable `GlobalShortcuts` portal fail closed
//! with [`Unavailable::Unsupported`] (`Fallback::UseAppControls`) and never
//! fall back to XWayland `XGrabKey`.
//!
//! Pure key-chord translation, X11/Wayland routing, conflict reporting,
//! atomic rebinding, and lost-focus release synthesis compile and run tests on
//! any host OS. Dynamic `dlopen` FFI (`libX11.so.6` and `libgio-2.0.so.0`) is
//! gated behind `#[cfg(target_os = "linux")]`.

use voxa_platform::{
    Capability, Fallback, Unavailable,
    shortcuts::{
        BackendError, KeyChord, KeyCode, Modifiers, RawKeyEdge, ShortcutBackend, ShortcutError,
        ShortcutEvent, ShortcutId, ShortcutManager, ShortcutSpec,
    },
};

use crate::capabilities::LinuxCapabilities;
use crate::session::SessionBackend;

// X11 modifier masks (`X11/X.h`).
pub const X11_SHIFT_MASK: u32 = 1 << 0;
pub const X11_LOCK_MASK: u32 = 1 << 1;
pub const X11_CONTROL_MASK: u32 = 1 << 2;
pub const X11_MOD1_MASK: u32 = 1 << 3;
pub const X11_MOD2_MASK: u32 = 1 << 4;
pub const X11_MOD4_MASK: u32 = 1 << 6;

/// X11 `BadAccess` protocol error code returned when another X11 client owns a
/// passive key grab.
pub const X11_BAD_ACCESS: u8 = 10;

/// Convert portable [`Modifiers`] into X11 modifier mask bits.
pub const fn x11_modifiers(modifiers: Modifiers) -> u32 {
    let mut out = 0u32;
    if modifiers.contains(Modifiers::SHIFT) {
        out |= X11_SHIFT_MASK;
    }
    if modifiers.contains(Modifiers::CONTROL) {
        out |= X11_CONTROL_MASK;
    }
    if modifiers.contains(Modifiers::ALT) {
        out |= X11_MOD1_MASK;
    }
    if modifiers.contains(Modifiers::SUPER) {
        out |= X11_MOD4_MASK;
    }
    out
}

/// Convert a portable [`KeyCode`] into an X11 KeySym (`keysymdef.h`).
pub const fn x11_keysym(key: KeyCode) -> u32 {
    match key {
        KeyCode::A => 0x0061,
        KeyCode::B => 0x0062,
        KeyCode::C => 0x0063,
        KeyCode::D => 0x0064,
        KeyCode::E => 0x0065,
        KeyCode::F => 0x0066,
        KeyCode::G => 0x0067,
        KeyCode::H => 0x0068,
        KeyCode::I => 0x0069,
        KeyCode::J => 0x006a,
        KeyCode::K => 0x006b,
        KeyCode::L => 0x006c,
        KeyCode::M => 0x006d,
        KeyCode::N => 0x006e,
        KeyCode::O => 0x006f,
        KeyCode::P => 0x0070,
        KeyCode::Q => 0x0071,
        KeyCode::R => 0x0072,
        KeyCode::S => 0x0073,
        KeyCode::T => 0x0074,
        KeyCode::U => 0x0075,
        KeyCode::V => 0x0076,
        KeyCode::W => 0x0077,
        KeyCode::X => 0x0078,
        KeyCode::Y => 0x0079,
        KeyCode::Z => 0x007a,
        KeyCode::Digit0 => 0x0030,
        KeyCode::Digit1 => 0x0031,
        KeyCode::Digit2 => 0x0032,
        KeyCode::Digit3 => 0x0033,
        KeyCode::Digit4 => 0x0034,
        KeyCode::Digit5 => 0x0035,
        KeyCode::Digit6 => 0x0036,
        KeyCode::Digit7 => 0x0037,
        KeyCode::Digit8 => 0x0038,
        KeyCode::Digit9 => 0x0039,
        KeyCode::F1 => 0xffbe,
        KeyCode::F2 => 0xffbf,
        KeyCode::F3 => 0xffc0,
        KeyCode::F4 => 0xffc1,
        KeyCode::F5 => 0xffc2,
        KeyCode::F6 => 0xffc3,
        KeyCode::F7 => 0xffc4,
        KeyCode::F8 => 0xffc5,
        KeyCode::F9 => 0xffc6,
        KeyCode::F10 => 0xffc7,
        KeyCode::F11 => 0xffc8,
        KeyCode::F12 => 0xffc9,
        KeyCode::F13 => 0xffca,
        KeyCode::F14 => 0xffcb,
        KeyCode::F15 => 0xffcc,
        KeyCode::F16 => 0xffcd,
        KeyCode::F17 => 0xffce,
        KeyCode::F18 => 0xffcf,
        KeyCode::F19 => 0xffd0,
        KeyCode::F20 => 0xffd1,
        KeyCode::Space => 0x0020,
        KeyCode::Enter => 0xff0d,
        KeyCode::Escape => 0xff1b,
        KeyCode::Tab => 0xff09,
        KeyCode::Backspace => 0xff08,
        KeyCode::Delete => 0xffff,
        KeyCode::Insert => 0xff63,
        KeyCode::Home => 0xff50,
        KeyCode::End => 0xff57,
        KeyCode::PageUp => 0xff55,
        KeyCode::PageDown => 0xff56,
        KeyCode::ArrowLeft => 0xff51,
        KeyCode::ArrowUp => 0xff52,
        KeyCode::ArrowRight => 0xff53,
        KeyCode::ArrowDown => 0xff54,
        KeyCode::Minus => 0x002d,
        KeyCode::Equal => 0x003d,
        KeyCode::BracketLeft => 0x005b,
        KeyCode::BracketRight => 0x005d,
        KeyCode::Backslash => 0x005c,
        KeyCode::Semicolon => 0x003b,
        KeyCode::Quote => 0x0027,
        KeyCode::Comma => 0x002c,
        KeyCode::Period => 0x002e,
        KeyCode::Slash => 0x002f,
        KeyCode::Grave => 0x0060,
    }
}

/// Format a [`KeyChord`] into an `org.freedesktop.portal.GlobalShortcuts`
/// preferred trigger string (XDG Shortcuts specification, e.g. `CTRL+ALT+space`).
pub fn xdg_portal_trigger(chord: KeyChord) -> String {
    let mut parts = Vec::new();
    if chord.modifiers.contains(Modifiers::SUPER) {
        parts.push("LOGO");
    }
    if chord.modifiers.contains(Modifiers::CONTROL) {
        parts.push("CTRL");
    }
    if chord.modifiers.contains(Modifiers::ALT) {
        parts.push("ALT");
    }
    if chord.modifiers.contains(Modifiers::SHIFT) {
        parts.push("SHIFT");
    }
    parts.push(xdg_key_name(chord.key));
    parts.join("+")
}

const fn xdg_key_name(key: KeyCode) -> &'static str {
    match key {
        KeyCode::A => "a",
        KeyCode::B => "b",
        KeyCode::C => "c",
        KeyCode::D => "d",
        KeyCode::E => "e",
        KeyCode::F => "f",
        KeyCode::G => "g",
        KeyCode::H => "h",
        KeyCode::I => "i",
        KeyCode::J => "j",
        KeyCode::K => "k",
        KeyCode::L => "l",
        KeyCode::M => "m",
        KeyCode::N => "n",
        KeyCode::O => "o",
        KeyCode::P => "p",
        KeyCode::Q => "q",
        KeyCode::R => "r",
        KeyCode::S => "s",
        KeyCode::T => "t",
        KeyCode::U => "u",
        KeyCode::V => "v",
        KeyCode::W => "w",
        KeyCode::X => "x",
        KeyCode::Y => "y",
        KeyCode::Z => "z",
        KeyCode::Digit0 => "0",
        KeyCode::Digit1 => "1",
        KeyCode::Digit2 => "2",
        KeyCode::Digit3 => "3",
        KeyCode::Digit4 => "4",
        KeyCode::Digit5 => "5",
        KeyCode::Digit6 => "6",
        KeyCode::Digit7 => "7",
        KeyCode::Digit8 => "8",
        KeyCode::Digit9 => "9",
        KeyCode::F1 => "F1",
        KeyCode::F2 => "F2",
        KeyCode::F3 => "F3",
        KeyCode::F4 => "F4",
        KeyCode::F5 => "F5",
        KeyCode::F6 => "F6",
        KeyCode::F7 => "F7",
        KeyCode::F8 => "F8",
        KeyCode::F9 => "F9",
        KeyCode::F10 => "F10",
        KeyCode::F11 => "F11",
        KeyCode::F12 => "F12",
        KeyCode::F13 => "F13",
        KeyCode::F14 => "F14",
        KeyCode::F15 => "F15",
        KeyCode::F16 => "F16",
        KeyCode::F17 => "F17",
        KeyCode::F18 => "F18",
        KeyCode::F19 => "F19",
        KeyCode::F20 => "F20",
        KeyCode::Space => "space",
        KeyCode::Enter => "Return",
        KeyCode::Escape => "Escape",
        KeyCode::Tab => "Tab",
        KeyCode::Backspace => "BackSpace",
        KeyCode::Delete => "Delete",
        KeyCode::Insert => "Insert",
        KeyCode::Home => "Home",
        KeyCode::End => "End",
        KeyCode::PageUp => "Page_Up",
        KeyCode::PageDown => "Page_Down",
        KeyCode::ArrowLeft => "Left",
        KeyCode::ArrowUp => "Up",
        KeyCode::ArrowRight => "Right",
        KeyCode::ArrowDown => "Down",
        KeyCode::Minus => "minus",
        KeyCode::Equal => "equal",
        KeyCode::BracketLeft => "bracketleft",
        KeyCode::BracketRight => "bracketright",
        KeyCode::Backslash => "backslash",
        KeyCode::Semicolon => "semicolon",
        KeyCode::Quote => "apostrophe",
        KeyCode::Comma => "comma",
        KeyCode::Period => "period",
        KeyCode::Slash => "slash",
        KeyCode::Grave => "grave",
    }
}

/// Errors returned by native Linux X11 or Wayland portal shortcut operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxNativeError {
    /// X11 `BadAccess` or Wayland GlobalShortcuts portal conflict.
    Conflict,
    /// Backend or portal is unavailable.
    Unavailable(Unavailable),
}

/// Signal emitted by `org.freedesktop.portal.GlobalShortcuts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalShortcutSignal {
    Activated(ShortcutId),
    Deactivated(ShortcutId),
}

/// Low-level Linux shortcut operations abstracted for deterministic cross-OS
/// testing across X11, Wayland portal, and unavailable-portal sessions.
pub trait LinuxShortcutOps {
    /// Passive snapshot of the active Linux session and capabilities.
    fn capabilities(&self) -> LinuxCapabilities;

    /// Grab `keysym` + `modifiers` on the X11 root window; returns the grabbed
    /// X11 keycode on success.
    fn x11_grab_key(&mut self, keysym: u32, modifiers: u32) -> Result<u32, LinuxNativeError>;

    /// Ungrab a previously grabbed X11 keycode + modifier mask.
    fn x11_ungrab_key(&mut self, keycode: u32, modifiers: u32);

    /// Bind a shortcut through `org.freedesktop.portal.GlobalShortcuts`.
    fn wayland_bind_shortcut(
        &mut self,
        shortcut_id: &str,
        preferred_trigger: &str,
    ) -> Result<(), LinuxNativeError>;

    /// Unbind a previously bound Wayland GlobalShortcuts portal entry.
    fn wayland_unbind_shortcut(&mut self, shortcut_id: &str);
}

/// Owned registration token for either X11 or Wayland GlobalShortcuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxShortcutToken {
    X11 { keycode: u32, modifiers: u32 },
    Wayland { shortcut_id: String },
}

/// Linux implementation of [`ShortcutBackend`] supporting X11 and Wayland.
pub struct LinuxShortcutBackend<O: LinuxShortcutOps> {
    ops: O,
}

impl<O: LinuxShortcutOps> LinuxShortcutBackend<O> {
    pub const fn new(ops: O) -> Self {
        Self { ops }
    }

    pub fn ops(&self) -> &O {
        &self.ops
    }

    pub fn ops_mut(&mut self) -> &mut O {
        &mut self.ops
    }
}

impl<O: LinuxShortcutOps> ShortcutBackend for LinuxShortcutBackend<O> {
    type Token = LinuxShortcutToken;

    fn availability(&self) -> Result<(), Unavailable> {
        self.ops.capabilities().probe(Capability::GlobalShortcuts)
    }

    fn register_native(
        &mut self,
        native_id: ShortcutId,
        chord: KeyChord,
    ) -> Result<Self::Token, BackendError> {
        let caps = self.ops.capabilities();
        caps.probe(Capability::GlobalShortcuts)
            .map_err(BackendError::Unavailable)?;

        match caps.session.backend {
            SessionBackend::X11 => {
                let keysym = x11_keysym(chord.key);
                let modifiers = x11_modifiers(chord.modifiers);
                let keycode = self
                    .ops
                    .x11_grab_key(keysym, modifiers)
                    .map_err(map_native_error)?;
                Ok(LinuxShortcutToken::X11 { keycode, modifiers })
            }
            SessionBackend::Wayland => {
                // Never fall back to X11/XWayland on Wayland sessions.
                let shortcut_id = format!("voxa-shortcut-{}", native_id.raw());
                let trigger = xdg_portal_trigger(chord);
                self.ops
                    .wayland_bind_shortcut(&shortcut_id, &trigger)
                    .map_err(map_native_error)?;
                Ok(LinuxShortcutToken::Wayland { shortcut_id })
            }
            SessionBackend::Unavailable => Err(BackendError::Unavailable(Unavailable::Unsupported)),
        }
    }

    fn unregister_native(&mut self, token: Self::Token) {
        match token {
            LinuxShortcutToken::X11 { keycode, modifiers } => {
                self.ops.x11_ungrab_key(keycode, modifiers);
            }
            LinuxShortcutToken::Wayland { shortcut_id } => {
                self.ops.wayland_unbind_shortcut(&shortcut_id);
            }
        }
    }
}

fn map_native_error(err: LinuxNativeError) -> BackendError {
    match err {
        LinuxNativeError::Conflict => BackendError::SystemConflict,
        LinuxNativeError::Unavailable(reason) => BackendError::Unavailable(reason),
    }
}

/// High-level Linux global shortcut controller wrapping [`ShortcutManager`]
/// with X11 key-event and Wayland GlobalShortcuts portal signal dispatch.
pub struct LinuxShortcutController<O: LinuxShortcutOps> {
    manager: ShortcutManager<LinuxShortcutBackend<O>>,
}

impl<O: LinuxShortcutOps> LinuxShortcutController<O> {
    pub fn new(ops: O) -> Self {
        Self {
            manager: ShortcutManager::new(LinuxShortcutBackend::new(ops)),
        }
    }

    pub fn manager(&self) -> &ShortcutManager<LinuxShortcutBackend<O>> {
        &self.manager
    }

    pub fn manager_mut(&mut self) -> &mut ShortcutManager<LinuxShortcutBackend<O>> {
        &mut self.manager
    }

    pub fn availability(&self) -> Result<(), Unavailable> {
        self.manager.availability()
    }

    pub fn fallback(&self) -> Option<Fallback> {
        self.manager.fallback()
    }

    pub fn register(&mut self, spec: ShortcutSpec) -> Result<ShortcutId, ShortcutError> {
        self.manager.register(spec)
    }

    pub fn unregister(&mut self, id: ShortcutId) -> Result<Option<ShortcutEvent>, ShortcutError> {
        self.manager.unregister(id)
    }

    pub fn rebind(
        &mut self,
        id: ShortcutId,
        new_spec: ShortcutSpec,
    ) -> Result<Option<ShortcutEvent>, ShortcutError> {
        self.manager.rebind(id, new_spec)
    }

    /// Dispatch a native X11 `KeyPress` (`pressed == true`) or `KeyRelease`
    /// (`pressed == false`) event for `native_id`.
    pub fn handle_x11_key(
        &mut self,
        native_id: ShortcutId,
        pressed: bool,
    ) -> Option<ShortcutEvent> {
        let edge = if pressed {
            RawKeyEdge::Pressed
        } else {
            RawKeyEdge::Released
        };
        self.manager.handle_edge(native_id, edge)
    }

    /// Dispatch a `org.freedesktop.portal.GlobalShortcuts` `Activated` or
    /// `Deactivated` signal.
    pub fn handle_portal_signal(&mut self, signal: PortalShortcutSignal) -> Option<ShortcutEvent> {
        match signal {
            PortalShortcutSignal::Activated(native_id) => {
                self.manager.handle_edge(native_id, RawKeyEdge::Pressed)
            }
            PortalShortcutSignal::Deactivated(native_id) => {
                self.manager.handle_edge(native_id, RawKeyEdge::Released)
            }
        }
    }

    /// Synthesize releases and clear held state when X11 focus is lost,
    /// keymap changes (`MappingNotify`), or the Wayland compositor/session
    /// interrupts input.
    pub fn on_focus_lost(&mut self) -> Vec<ShortcutEvent> {
        self.manager.on_focus_lost()
    }
}

#[cfg(target_os = "linux")]
mod native_linux {
    use super::{LinuxNativeError, X11_BAD_ACCESS, X11_LOCK_MASK, X11_MOD2_MASK};
    use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
    use std::ptr::{NonNull, null_mut};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU8, Ordering};
    use voxa_platform::Unavailable;

    type Handle = *mut c_void;

    #[link(name = "dl")]
    unsafe extern "C" {
        fn dlopen(name: *const c_char, flags: c_int) -> Handle;
        fn dlsym(handle: Handle, name: *const c_char) -> Handle;
        fn dlclose(handle: Handle) -> c_int;
    }

    struct DynLib(NonNull<c_void>);

    impl DynLib {
        fn open(name: &CStr) -> Result<Self, Unavailable> {
            // SAFETY: NUL-terminated static soname with RTLD_NOW (2).
            NonNull::new(unsafe { dlopen(name.as_ptr(), 2) })
                .map(Self)
                .ok_or(Unavailable::Unsupported)
        }

        fn symbol(&self, name: &CStr) -> Result<NonNull<c_void>, Unavailable> {
            // SAFETY: Library handle stays open for the lifetime of `self`.
            NonNull::new(unsafe { dlsym(self.0.as_ptr(), name.as_ptr()) })
                .ok_or(Unavailable::Unsupported)
        }
    }

    impl Drop for DynLib {
        fn drop(&mut self) {
            // SAFETY: Matches the successful `dlopen` exactly once.
            unsafe {
                dlclose(self.0.as_ptr());
            }
        }
    }

    #[repr(C)]
    struct XErrorEvent {
        kind: c_int,
        display: Handle,
        resource_id: c_ulong,
        serial: c_ulong,
        error_code: u8,
        request_code: u8,
        minor_code: u8,
    }

    type XErrorHandler = unsafe extern "C" fn(Handle, *mut XErrorEvent) -> c_int;
    type XSetErrorHandler = unsafe extern "C" fn(Option<XErrorHandler>) -> Option<XErrorHandler>;
    type XKeysymToKeycode = unsafe extern "C" fn(Handle, c_ulong) -> u8;
    type XDefaultRootWindow = unsafe extern "C" fn(Handle) -> c_ulong;
    type XGrabKey =
        unsafe extern "C" fn(Handle, c_int, c_uint, c_ulong, c_int, c_int, c_int) -> c_int;
    type XUngrabKey = unsafe extern "C" fn(Handle, c_int, c_uint, c_ulong) -> c_int;
    type XSync = unsafe extern "C" fn(Handle, c_int) -> c_int;

    const GRAB_MODE_ASYNC: c_int = 1;
    const LOCK_COMBINATIONS: [u32; 4] = [
        0,
        X11_LOCK_MASK,
        X11_MOD2_MASK,
        X11_LOCK_MASK | X11_MOD2_MASK,
    ];

    static X11_ERROR_LOCK: Mutex<()> = Mutex::new(());
    static LAST_X11_ERROR: AtomicU8 = AtomicU8::new(0);

    unsafe extern "C" fn capture_x11_error(_display: Handle, event: *mut XErrorEvent) -> c_int {
        if !event.is_null() {
            // SAFETY: Xlib passes a valid `XErrorEvent` pointer to the error handler.
            let code = unsafe { (*event).error_code };
            LAST_X11_ERROR.store(code, Ordering::Release);
        }
        0
    }

    /// Native X11 passive key grabber using `dlopen("libX11.so.6")`.
    ///
    /// Thread-affine to the Xlib `Display` owner. Grabs across CapsLock/NumLock
    /// combinations and detects `BadAccess` synchronously via `XSync`.
    pub struct X11KeyGrabber {
        _lib: DynLib,
        display: Handle,
        root: c_ulong,
        keysym_to_keycode: XKeysymToKeycode,
        grab_key: XGrabKey,
        ungrab_key: XUngrabKey,
        sync: XSync,
        set_error_handler: XSetErrorHandler,
    }

    impl X11KeyGrabber {
        /// Bind an existing live Xlib `Display*` on its owning thread.
        ///
        /// # Safety
        /// `display` must be a live Xlib `Display*` owned by the current thread
        /// that outlives this [`X11KeyGrabber`].
        pub unsafe fn bind(display: Handle) -> Result<Self, Unavailable> {
            if display.is_null() {
                return Err(Unavailable::Unsupported);
            }
            let lib = DynLib::open(c"libX11.so.6")?;
            // SAFETY: All symbols match standard Xlib ABIs and `lib` is kept
            // loaded inside `Self` for the full lifetime of these function pointers.
            unsafe {
                let keysym_to_keycode = std::mem::transmute::<NonNull<c_void>, XKeysymToKeycode>(
                    lib.symbol(c"XKeysymToKeycode")?,
                );
                let default_root = std::mem::transmute::<NonNull<c_void>, XDefaultRootWindow>(
                    lib.symbol(c"XDefaultRootWindow")?,
                );
                let grab_key =
                    std::mem::transmute::<NonNull<c_void>, XGrabKey>(lib.symbol(c"XGrabKey")?);
                let ungrab_key =
                    std::mem::transmute::<NonNull<c_void>, XUngrabKey>(lib.symbol(c"XUngrabKey")?);
                let sync = std::mem::transmute::<NonNull<c_void>, XSync>(lib.symbol(c"XSync")?);
                let set_error_handler = std::mem::transmute::<NonNull<c_void>, XSetErrorHandler>(
                    lib.symbol(c"XSetErrorHandler")?,
                );
                let root = default_root(display);
                Ok(Self {
                    _lib: lib,
                    display,
                    root,
                    keysym_to_keycode,
                    grab_key,
                    ungrab_key,
                    sync,
                    set_error_handler,
                })
            }
        }

        /// Grab `keysym` + `modifiers` on the root window across lock masks.
        pub fn grab_key(&mut self, keysym: u32, modifiers: u32) -> Result<u32, LinuxNativeError> {
            // SAFETY: `self.display` is a live Xlib `Display*` guaranteed by `bind`.
            let keycode = unsafe { (self.keysym_to_keycode)(self.display, c_ulong::from(keysym)) };
            if keycode == 0 {
                return Err(LinuxNativeError::Unavailable(Unavailable::Unsupported));
            }

            let _guard = match X11_ERROR_LOCK.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            LAST_X11_ERROR.store(0, Ordering::Release);

            // SAFETY: Installs a temporary process-wide Xlib error handler while
            // holding `X11_ERROR_LOCK`, syncs the connection, and always restores
            // the previous handler before returning.
            let prev = unsafe { (self.set_error_handler)(Some(capture_x11_error)) };
            let mut grabbed_masks = Vec::with_capacity(LOCK_COMBINATIONS.len());
            let mut error_code = 0u8;

            for lock_mask in LOCK_COMBINATIONS {
                let mask = modifiers | lock_mask;
                // SAFETY: `self.display` and `self.root` are valid X11 handles.
                unsafe {
                    (self.grab_key)(
                        self.display,
                        c_int::from(keycode),
                        mask,
                        self.root,
                        0,
                        GRAB_MODE_ASYNC,
                        GRAB_MODE_ASYNC,
                    );
                    (self.sync)(self.display, 0);
                }
                let err = LAST_X11_ERROR.swap(0, Ordering::AcqRel);
                if err != 0 {
                    error_code = err;
                    break;
                }
                grabbed_masks.push(mask);
            }

            if error_code != 0 {
                for mask in grabbed_masks {
                    // SAFETY: Roll back any lock-mask grabs that succeeded prior
                    // to the error so no partial grabs leak.
                    unsafe {
                        (self.ungrab_key)(self.display, c_int::from(keycode), mask, self.root);
                    }
                }
                unsafe {
                    (self.sync)(self.display, 0);
                    let _ = (self.set_error_handler)(prev);
                }
                return if error_code == X11_BAD_ACCESS {
                    Err(LinuxNativeError::Conflict)
                } else {
                    Err(LinuxNativeError::Unavailable(
                        Unavailable::TemporarilyUnavailable,
                    ))
                };
            }

            // SAFETY: Restore previous Xlib error handler.
            unsafe {
                let _ = (self.set_error_handler)(prev);
            }
            Ok(u32::from(keycode))
        }

        /// Ungrab a previously grabbed `keycode` + `modifiers` across lock masks.
        pub fn ungrab_key(&mut self, keycode: u32, modifiers: u32) {
            for lock_mask in LOCK_COMBINATIONS {
                // SAFETY: Matches the masks grabbed in `grab_key`.
                unsafe {
                    (self.ungrab_key)(
                        self.display,
                        keycode as c_int,
                        modifiers | lock_mask,
                        self.root,
                    );
                }
            }
            // SAFETY: Flush ungrab requests to the X server.
            unsafe {
                (self.sync)(self.display, 0);
            }
        }
    }

    type ValidPath = unsafe extern "C" fn(*const c_char) -> c_int;
    type NewVariant = unsafe extern "C" fn(*const c_char, ...) -> Handle;
    type CallSync = unsafe extern "C" fn(
        Handle,
        *const c_char,
        Handle,
        c_int,
        c_int,
        Handle,
        *mut Handle,
    ) -> Handle;
    type VariantUnref = unsafe extern "C" fn(Handle);

    /// Native Wayland `org.freedesktop.portal.GlobalShortcuts` D-Bus client
    /// loaded dynamically via `dlopen("libgio-2.0.so.0")`.
    pub struct WaylandGlobalShortcutsClient {
        _lib: DynLib,
        proxy: Handle,
        session_handle: CString,
        variant_new: NewVariant,
        call_sync: CallSync,
        variant_unref: VariantUnref,
    }

    impl WaylandGlobalShortcutsClient {
        /// Bind an existing `GDBusProxy*` for `org.freedesktop.portal.GlobalShortcuts`
        /// and a live portal session object path.
        ///
        /// # Safety
        /// `proxy` must be a live `GDBusProxy*` from system GIO that outlives
        /// this [`WaylandGlobalShortcutsClient`].
        pub unsafe fn bind(proxy: Handle, session_handle: &CStr) -> Result<Self, Unavailable> {
            if proxy.is_null() {
                return Err(Unavailable::Unsupported);
            }
            let lib = DynLib::open(c"libgio-2.0.so.0")?;
            // SAFETY: Signatures match GIO/GLib ABIs; `lib` stays loaded for
            // the entire lifetime of `Self`.
            unsafe {
                let valid = std::mem::transmute::<NonNull<c_void>, ValidPath>(
                    lib.symbol(c"g_variant_is_object_path")?,
                );
                if valid(session_handle.as_ptr()) == 0 {
                    return Err(Unavailable::Unsupported);
                }
                let variant_new = std::mem::transmute::<NonNull<c_void>, NewVariant>(
                    lib.symbol(c"g_variant_new")?,
                );
                let call_sync = std::mem::transmute::<NonNull<c_void>, CallSync>(
                    lib.symbol(c"g_dbus_proxy_call_sync")?,
                );
                let variant_unref = std::mem::transmute::<NonNull<c_void>, VariantUnref>(
                    lib.symbol(c"g_variant_unref")?,
                );
                Ok(Self {
                    _lib: lib,
                    proxy,
                    session_handle: session_handle.to_owned(),
                    variant_new,
                    call_sync,
                    variant_unref,
                })
            }
        }

        /// Query `ListShortcuts` on the active GlobalShortcuts portal session.
        pub fn list_shortcuts(&mut self) -> Result<(), LinuxNativeError> {
            // SAFETY: Validated D-Bus object path and empty options dict
            // matching `(oa{sv})`. GIO consumes the floating `GVariant` and
            // returns an owned reply that is unreffed immediately.
            unsafe {
                let args = (self.variant_new)(
                    c"(oa{sv})".as_ptr(),
                    self.session_handle.as_ptr(),
                    null_mut::<c_void>(),
                );
                if args.is_null() {
                    return Err(LinuxNativeError::Unavailable(
                        Unavailable::TemporarilyUnavailable,
                    ));
                }
                let reply = (self.call_sync)(
                    self.proxy,
                    c"ListShortcuts".as_ptr(),
                    args,
                    0,
                    500,
                    null_mut(),
                    null_mut(),
                );
                if reply.is_null() {
                    return Err(LinuxNativeError::Unavailable(
                        Unavailable::TemporarilyUnavailable,
                    ));
                }
                (self.variant_unref)(reply);
                Ok(())
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use native_linux::{WaylandGlobalShortcutsClient, X11KeyGrabber};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use voxa_platform::{
        Shortcut,
        shortcuts::{ShortcutEventKind, ShortcutMode},
    };

    use crate::capabilities::{
        PortalInterface, SystemCapabilities, WaylandCapabilities, X11Capabilities,
    };
    use crate::session::{Compositor, SessionInfo};

    struct MockLinuxOps {
        caps: LinuxCapabilities,
        x11_conflicts: HashSet<(u32, u32)>,
        wayland_conflicts: HashSet<String>,
        x11_grabbed: HashMap<(u32, u32), u32>,
        wayland_bound: HashMap<String, String>,
        x11_calls: usize,
        wayland_calls: usize,
        ungrab_calls: usize,
    }

    impl MockLinuxOps {
        fn x11(available: bool) -> Self {
            Self {
                caps: LinuxCapabilities {
                    session: SessionInfo {
                        backend: SessionBackend::X11,
                        compositor: Compositor::Xfce,
                        xwayland_present: false,
                    },
                    x11: Some(X11Capabilities {
                        display_openable: true,
                        xtest_available: true,
                        xfixes_available: true,
                        clipboard_available: true,
                        global_shortcuts_available: available,
                    }),
                    wayland: None,
                    system: SystemCapabilities::default(),
                },
                x11_conflicts: HashSet::new(),
                wayland_conflicts: HashSet::new(),
                x11_grabbed: HashMap::new(),
                wayland_bound: HashMap::new(),
                x11_calls: 0,
                wayland_calls: 0,
                ungrab_calls: 0,
            }
        }

        fn wayland(portal_available: bool) -> Self {
            Self {
                caps: LinuxCapabilities {
                    session: SessionInfo {
                        backend: SessionBackend::Wayland,
                        compositor: Compositor::Gnome,
                        xwayland_present: true, // XWayland present, must never be used!
                    },
                    x11: Some(X11Capabilities {
                        display_openable: true,
                        xtest_available: true,
                        xfixes_available: true,
                        clipboard_available: true,
                        global_shortcuts_available: true,
                    }),
                    wayland: Some(WaylandCapabilities {
                        display_connectable: true,
                        dbus_session_available: portal_available,
                        portal_service_available: portal_available,
                        global_shortcuts: if portal_available {
                            PortalInterface::Available { version: 1 }
                        } else {
                            PortalInterface::Unavailable
                        },
                        ..WaylandCapabilities::default()
                    }),
                    system: SystemCapabilities::default(),
                },
                x11_conflicts: HashSet::new(),
                wayland_conflicts: HashSet::new(),
                x11_grabbed: HashMap::new(),
                wayland_bound: HashMap::new(),
                x11_calls: 0,
                wayland_calls: 0,
                ungrab_calls: 0,
            }
        }

        fn headless() -> Self {
            Self {
                caps: LinuxCapabilities {
                    session: SessionInfo {
                        backend: SessionBackend::Unavailable,
                        compositor: Compositor::Unknown,
                        xwayland_present: false,
                    },
                    x11: None,
                    wayland: None,
                    system: SystemCapabilities::default(),
                },
                x11_conflicts: HashSet::new(),
                wayland_conflicts: HashSet::new(),
                x11_grabbed: HashMap::new(),
                wayland_bound: HashMap::new(),
                x11_calls: 0,
                wayland_calls: 0,
                ungrab_calls: 0,
            }
        }
    }

    impl LinuxShortcutOps for MockLinuxOps {
        fn capabilities(&self) -> LinuxCapabilities {
            self.caps
        }

        fn x11_grab_key(&mut self, keysym: u32, modifiers: u32) -> Result<u32, LinuxNativeError> {
            self.x11_calls += 1;
            if self.x11_conflicts.contains(&(keysym, modifiers))
                || self.x11_grabbed.contains_key(&(keysym, modifiers))
            {
                return Err(LinuxNativeError::Conflict);
            }
            let keycode = (keysym & 0xFF).max(8);
            self.x11_grabbed.insert((keysym, modifiers), keycode);
            Ok(keycode)
        }

        fn x11_ungrab_key(&mut self, keycode: u32, modifiers: u32) {
            self.ungrab_calls += 1;
            self.x11_grabbed
                .retain(|&(_, m), &mut kc| !(kc == keycode && m == modifiers));
        }

        fn wayland_bind_shortcut(
            &mut self,
            shortcut_id: &str,
            preferred_trigger: &str,
        ) -> Result<(), LinuxNativeError> {
            self.wayland_calls += 1;
            if self.wayland_conflicts.contains(preferred_trigger)
                || self.wayland_bound.values().any(|t| t == preferred_trigger)
            {
                return Err(LinuxNativeError::Conflict);
            }
            self.wayland_bound
                .insert(shortcut_id.to_owned(), preferred_trigger.to_owned());
            Ok(())
        }

        fn wayland_unbind_shortcut(&mut self, shortcut_id: &str) {
            self.ungrab_calls += 1;
            self.wayland_bound.remove(shortcut_id);
        }
    }

    #[test]
    fn formats_x11_keysyms_and_xdg_portal_triggers() {
        assert_eq!(x11_keysym(KeyCode::Space), 0x0020);
        assert_eq!(x11_keysym(KeyCode::F19), 0xffd0);
        assert_eq!(
            x11_modifiers(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER),
            X11_CONTROL_MASK | X11_MOD1_MASK | X11_MOD4_MASK
        );
        assert_eq!(
            xdg_portal_trigger(KeyChord::new(
                Modifiers::CONTROL | Modifiers::ALT,
                KeyCode::Space
            )),
            "CTRL+ALT+space"
        );
        assert_eq!(
            xdg_portal_trigger(KeyChord::new(Modifiers::NONE, KeyCode::F19)),
            "F19"
        );
    }

    #[test]
    fn x11_press_release_toggle_bad_access_rebind_and_focus_loss() {
        let mut ops = MockLinuxOps::x11(true);
        let taken = KeyChord::new(Modifiers::ALT, KeyCode::F4);
        ops.x11_conflicts
            .insert((x11_keysym(taken.key), x11_modifiers(taken.modifiers)));

        let mut ctrl = LinuxShortcutController::new(ops);
        let hold_chord = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::Space);
        let toggle_chord = KeyChord::new(Modifiers::CONTROL | Modifiers::SHIFT, KeyCode::R);
        let rebound_chord = KeyChord::new(Modifiers::NONE, KeyCode::F18);

        let hold_id = ctrl
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                hold_chord,
                ShortcutMode::PressAndRelease,
            ))
            .unwrap();
        let toggle_id = ctrl
            .register(ShortcutSpec::new(
                Shortcut::ToggleRecording,
                toggle_chord,
                ShortcutMode::Toggle,
            ))
            .unwrap();
        assert_eq!(ctrl.manager().backend().ops().x11_calls, 2);
        assert_eq!(ctrl.manager().backend().ops().wayland_calls, 0);

        // X11 BadAccess during rebind leaves the old grab intact.
        let err = ctrl
            .rebind(
                hold_id,
                ShortcutSpec::new(Shortcut::HoldToTalk, taken, ShortcutMode::PressAndRelease),
            )
            .unwrap_err();
        assert_eq!(err, ShortcutError::SystemConflict { chord: taken });
        assert_eq!(err.fallback(), Fallback::SelectAnotherShortcut);
        assert_eq!(ctrl.manager().get(hold_id).unwrap().chord, hold_chord);
        assert_eq!(ctrl.manager().backend().ops().ungrab_calls, 0);

        // Press and lose focus -> synthetic release without stuck key.
        let hold_native = ctrl.manager().native_id(hold_id).unwrap();
        assert_eq!(
            ctrl.handle_x11_key(hold_native, true).unwrap().kind,
            ShortcutEventKind::Pressed
        );
        assert_eq!(
            ctrl.on_focus_lost(),
            vec![ShortcutEvent {
                id: hold_id,
                action: Shortcut::HoldToTalk,
                chord: hold_chord,
                kind: ShortcutEventKind::Released,
                synthetic: true,
            }]
        );

        // Toggle mode works via X11 key events.
        let toggle_native = ctrl.manager().native_id(toggle_id).unwrap();
        assert_eq!(
            ctrl.handle_x11_key(toggle_native, true).unwrap().kind,
            ShortcutEventKind::Toggled { active: true }
        );
        assert_eq!(ctrl.handle_x11_key(toggle_native, false), None);

        // Successful rebind ungrabs old chord and grabs new chord.
        assert_eq!(
            ctrl.rebind(
                hold_id,
                ShortcutSpec::new(
                    Shortcut::HoldToTalk,
                    rebound_chord,
                    ShortcutMode::PressAndRelease,
                ),
            ),
            Ok(None)
        );
        assert_eq!(ctrl.manager().get(hold_id).unwrap().chord, rebound_chord);
        assert_eq!(ctrl.manager().backend().ops().ungrab_calls, 1);
    }

    #[test]
    fn wayland_portal_registration_signals_rebind_and_focus_loss_never_touch_x11() {
        let mut ops = MockLinuxOps::wayland(true);
        let portal_conflict = KeyChord::new(Modifiers::SUPER, KeyCode::Space);
        ops.wayland_conflicts
            .insert(xdg_portal_trigger(portal_conflict));

        let mut ctrl = LinuxShortcutController::new(ops);
        let chord_a = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::V);
        let chord_b = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::B);

        let id = ctrl
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                chord_a,
                ShortcutMode::PressAndRelease,
            ))
            .unwrap();
        assert_eq!(ctrl.manager().backend().ops().wayland_calls, 1);
        assert_eq!(ctrl.manager().backend().ops().x11_calls, 0);

        // Portal conflict during rebind keeps chord_a active.
        let err = ctrl
            .rebind(
                id,
                ShortcutSpec::new(
                    Shortcut::HoldToTalk,
                    portal_conflict,
                    ShortcutMode::PressAndRelease,
                ),
            )
            .unwrap_err();
        assert_eq!(
            err,
            ShortcutError::SystemConflict {
                chord: portal_conflict
            }
        );
        assert_eq!(ctrl.manager().get(id).unwrap().chord, chord_a);

        // Portal Activated/Deactivated signals emit Pressed/Released.
        let native = ctrl.manager().native_id(id).unwrap();
        assert_eq!(
            ctrl.handle_portal_signal(PortalShortcutSignal::Activated(native))
                .unwrap()
                .kind,
            ShortcutEventKind::Pressed
        );
        assert_eq!(
            ctrl.handle_portal_signal(PortalShortcutSignal::Deactivated(native))
                .unwrap()
                .kind,
            ShortcutEventKind::Released
        );

        // Focus loss while activated synthesizes release.
        assert!(
            ctrl.handle_portal_signal(PortalShortcutSignal::Activated(native))
                .is_some()
        );
        assert_eq!(ctrl.on_focus_lost().len(), 1);

        // Successful portal rebind updates trigger.
        assert_eq!(
            ctrl.rebind(
                id,
                ShortcutSpec::new(Shortcut::HoldToTalk, chord_b, ShortcutMode::PressAndRelease),
            ),
            Ok(None)
        );
        assert_eq!(ctrl.manager().backend().ops().x11_calls, 0);
    }

    #[test]
    fn unavailable_wayland_portal_x11_and_headless_report_use_app_controls() {
        // Wayland without GlobalShortcuts portal must fail closed (never XWayland).
        let mut wayland_no_portal = LinuxShortcutController::new(MockLinuxOps::wayland(false));
        assert_eq!(
            wayland_no_portal.availability(),
            Err(Unavailable::Unsupported)
        );
        assert_eq!(wayland_no_portal.fallback(), Some(Fallback::UseAppControls));
        let err = wayland_no_portal
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                KeyChord::new(Modifiers::NONE, KeyCode::F19),
                ShortcutMode::PressAndRelease,
            ))
            .unwrap_err();
        assert_eq!(err, ShortcutError::Unavailable(Unavailable::Unsupported));
        assert_eq!(err.fallback(), Fallback::UseAppControls);
        assert_eq!(wayland_no_portal.manager().backend().ops().x11_calls, 0);

        // X11 with global shortcuts unavailable fails closed with UseAppControls.
        let x11_unavailable = LinuxShortcutController::new(MockLinuxOps::x11(false));
        assert_eq!(x11_unavailable.fallback(), Some(Fallback::UseAppControls));

        // Headless session fails closed with UseAppControls.
        let headless = LinuxShortcutController::new(MockLinuxOps::headless());
        assert_eq!(headless.fallback(), Some(Fallback::UseAppControls));
    }
}
