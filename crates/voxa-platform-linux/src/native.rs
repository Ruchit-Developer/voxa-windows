//! Linux native FFI bindings for X11/Wayland paste gestures and passive
//! session/portal capability probing.
//!
//! Libraries are loaded dynamically via `dlopen` for the selected backend only
//! so missing X11, Wayland, or GIO libraries never prevent startup or crash.

use crate::capabilities::{
    PortalInterface, RemoteDesktopPortal, SystemCapabilities, WaylandCapabilities, X11Capabilities,
};
use crate::session::{SessionBackend, SessionEnv, SessionInfo};
use crate::{CONTROL_L, V, chord};
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};
use voxa_platform::{
    Authorization, Unavailable,
    insertion::{InsertionFacility, PasteGesture},
};

type Handle = *mut c_void;

// Load only the selected backend. A missing XTest or GIO must not prevent
// startup on a different desktop.
#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> Handle;
    fn dlsym(handle: Handle, name: *const c_char) -> Handle;
    fn dlclose(handle: Handle) -> c_int;
}

struct Library(NonNull<c_void>);

impl Library {
    fn open(name: &CStr) -> Result<Self, Unavailable> {
        // SAFETY: NUL-terminated constant soname, RTLD_NOW.
        NonNull::new(unsafe { dlopen(name.as_ptr(), 2) })
            .map(Self)
            .ok_or(Unavailable::Unsupported)
    }

    fn symbol(&self, name: &CStr) -> Result<NonNull<c_void>, Unavailable> {
        // SAFETY: library stays open while looking up the static symbol.
        NonNull::new(unsafe { dlsym(self.0.as_ptr(), name.as_ptr()) })
            .ok_or(Unavailable::Unsupported)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: balance the successful dlopen once, after all calls.
        unsafe { dlclose(self.0.as_ptr()) };
    }
}

type QueryExtension = unsafe extern "C" fn(Handle, *mut i32, *mut i32, *mut i32, *mut i32) -> i32;
type Keycode = unsafe extern "C" fn(Handle, c_ulong) -> u8;
type Keysym = unsafe extern "C" fn(Handle, u8, c_int, c_int) -> c_ulong;
type FakeKey = unsafe extern "C" fn(Handle, c_uint, c_int, c_ulong) -> c_int;
type Flush = unsafe extern "C" fn(Handle) -> c_int;

/// X11 only. Rebind after XKB group or mapping changes. Never use Xwayland
/// as a substitute for an authorized Wayland session.
pub struct XTest {
    _lib: Library,
    display: Handle,
    ctrl: u8,
    v: u8,
    fake: FakeKey,
    flush: Flush,
}

impl XTest {
    /// Bind the desktop's existing connection and effective XKB group before
    /// staging text. Invalidate the binding if the layout changes.
    ///
    /// # Safety
    /// `display` must be a live Xlib Display on its owning thread from
    /// the same system Xlib, valid and exclusively usable during each call
    /// until this gesture is dropped.
    pub unsafe fn bind(display: Handle, group: u8) -> Result<Self, Unavailable> {
        if display.is_null() || group > 3 {
            return Err(Unavailable::Unsupported);
        }
        let lib = Library::open(c"libXtst.so.6")?;
        // SAFETY: these are the XTest and Xlib ABIs, resolved from libXtst
        // and its Xlib dependency. The library is retained by the gesture.
        unsafe {
            let query = std::mem::transmute::<NonNull<c_void>, QueryExtension>(
                lib.symbol(c"XTestQueryExtension")?,
            );
            let keycode =
                std::mem::transmute::<NonNull<c_void>, Keycode>(lib.symbol(c"XKeysymToKeycode")?);
            let keysym =
                std::mem::transmute::<NonNull<c_void>, Keysym>(lib.symbol(c"XkbKeycodeToKeysym")?);
            let fake =
                std::mem::transmute::<NonNull<c_void>, FakeKey>(lib.symbol(c"XTestFakeKeyEvent")?);
            let flush = std::mem::transmute::<NonNull<c_void>, Flush>(lib.symbol(c"XFlush")?);
            let (mut event, mut error, mut major, mut minor) = (0, 0, 0, 0);
            if query(display, &mut event, &mut error, &mut major, &mut minor) == 0 {
                return Err(Unavailable::Unsupported);
            }
            let ctrl = keycode(display, CONTROL_L as c_ulong);
            let v = keycode(display, V as c_ulong);
            // XKeysymToKeycode can find V on another layout or shift
            // level. Refuse to post a different shortcut in this group.
            if ctrl == 0
                || v == 0
                || ctrl == v
                || keysym(display, ctrl, group.into(), 0) != CONTROL_L as c_ulong
                || keysym(display, v, group.into(), 0) != V as c_ulong
            {
                return Err(Unavailable::Unsupported);
            }
            Ok(Self {
                _lib: lib,
                display,
                ctrl,
                v,
                fake,
                flush,
            })
        }
    }
}

impl PasteGesture for XTest {
    fn facility(&self) -> InsertionFacility {
        InsertionFacility::X11XTest
    }
    fn post(&mut self, still_current: &mut dyn FnMut() -> bool) -> Result<(), Unavailable> {
        // SAFETY: bind keeps the library loaded and requires a live Display.
        let result = chord(still_current, |sym, down| unsafe {
            let key = if sym == CONTROL_L { self.ctrl } else { self.v };
            (self.fake)(self.display, key.into(), down.into(), 0) != 0
        });
        // SAFETY: flush releases even if an earlier event failed.
        unsafe { (self.flush)(self.display) };
        result
    }
}

type NewVariant = unsafe extern "C" fn(*const c_char, ...) -> Handle;
type ValidPath = unsafe extern "C" fn(*const c_char) -> c_int;
type Call = unsafe extern "C" fn(
    Handle,
    *const c_char,
    Handle,
    c_int,
    c_int,
    Handle,
    *mut Handle,
) -> Handle;
type Unref = unsafe extern "C" fn(Handle);

/// A keyboard-enabled RemoteDesktop session. Use off the UI thread since
/// each NotifyKeyboardKeysym request waits for a bounded portal reply.
pub struct WaylandPortal {
    _lib: Library,
    proxy: Handle,
    session: CString,
    variant: NewVariant,
    call: Call,
    unref: Unref,
}

impl WaylandPortal {
    /// Bind after a successful RemoteDesktop.Start with KEYBOARD granted.
    /// Discard when the session closes. Never prompt during delivery.
    ///
    /// # Safety
    /// `proxy` must be a live GDBusProxy from system GIO for
    /// org.freedesktop.portal.RemoteDesktop on the same connection used
    /// to start the session. The caller keeps it alive until drop.
    pub unsafe fn bind(proxy: Handle, session: &CStr, devices: u32) -> Result<Self, Unavailable> {
        if proxy.is_null() || devices & 1 == 0 {
            return Err(Unavailable::Unsupported);
        }
        let lib = Library::open(c"libgio-2.0.so.0")?;
        // SAFETY: signatures match GIO and its GLib dependency. Keep the
        // library loaded for the entire lifetime of these pointers.
        unsafe {
            let valid = std::mem::transmute::<NonNull<c_void>, ValidPath>(
                lib.symbol(c"g_variant_is_object_path")?,
            );
            if valid(session.as_ptr()) == 0 {
                return Err(Unavailable::Unsupported);
            }
            let variant =
                std::mem::transmute::<NonNull<c_void>, NewVariant>(lib.symbol(c"g_variant_new")?);
            let call = std::mem::transmute::<NonNull<c_void>, Call>(
                lib.symbol(c"g_dbus_proxy_call_sync")?,
            );
            let unref =
                std::mem::transmute::<NonNull<c_void>, Unref>(lib.symbol(c"g_variant_unref")?);
            Ok(Self {
                _lib: lib,
                proxy,
                session: session.into(),
                variant,
                call,
                unref,
            })
        }
    }
}

impl PasteGesture for WaylandPortal {
    fn facility(&self) -> InsertionFacility {
        InsertionFacility::WaylandRemoteDesktopPortal
    }

    fn post(&mut self, still_current: &mut dyn FnMut() -> bool) -> Result<(), Unavailable> {
        chord(still_current, |sym, down| {
            // SAFETY: validated session object path, null builder for empty
            // options, signed keysym and unsigned state match (oa{sv}iu).
            // GIO sinks the floating argument and returns an owned reply.
            unsafe {
                let args = (self.variant)(
                    c"(oa{sv}iu)".as_ptr(),
                    self.session.as_ptr(),
                    null_mut::<c_void>(),
                    sym,
                    u32::from(down),
                );
                if args.is_null() {
                    return false;
                }
                let reply = (self.call)(
                    self.proxy,
                    c"NotifyKeyboardKeysym".as_ptr(),
                    args,
                    1,
                    250,
                    null_mut(),
                    null_mut(),
                );
                if reply.is_null() {
                    return false;
                }
                (self.unref)(reply);
                true
            }
        })
    }
}

type OpenDisplay = unsafe extern "C" fn(*const c_char) -> Handle;
type CloseDisplay = unsafe extern "C" fn(Handle) -> c_int;
type XFixesQueryExtension = unsafe extern "C" fn(Handle, *mut c_int, *mut c_int) -> c_int;

struct OwnedXDisplay {
    display: NonNull<c_void>,
    close: CloseDisplay,
    // Kept last so Drop closes the display before dlclose runs.
    _lib: Library,
}

impl OwnedXDisplay {
    fn open() -> Option<Self> {
        let lib = Library::open(c"libX11.so.6").ok()?;
        // SAFETY: signatures match libX11.so.6. Passing NULL opens the default
        // DISPLAY from the environment without mutating server state.
        unsafe {
            let open = std::mem::transmute::<NonNull<c_void>, OpenDisplay>(
                lib.symbol(c"XOpenDisplay").ok()?,
            );
            let close = std::mem::transmute::<NonNull<c_void>, CloseDisplay>(
                lib.symbol(c"XCloseDisplay").ok()?,
            );
            let display = NonNull::new(open(null()))?;
            Some(Self {
                display,
                close,
                _lib: lib,
            })
        }
    }
}

impl Drop for OwnedXDisplay {
    fn drop(&mut self) {
        // SAFETY: `self.display` was opened by `XOpenDisplay` from `_lib`,
        // which remains loaded until after this `Drop` returns.
        unsafe {
            (self.close)(self.display.as_ptr());
        }
    }
}

/// Passively probe X11 display reachability, XTest, and XFixes availability.
pub(crate) fn probe_x11(env: &SessionEnv) -> X11Capabilities {
    if env.display.is_none() {
        return X11Capabilities::default();
    }
    let Some(display) = OwnedXDisplay::open() else {
        return X11Capabilities::default();
    };
    let xtest_available = Library::open(c"libXtst.so.6")
        .ok()
        .and_then(|lib| {
            // SAFETY: `display.display` is a live Xlib Display and `lib` stays
            // loaded for the duration of the query call.
            unsafe {
                let query = std::mem::transmute::<NonNull<c_void>, QueryExtension>(
                    lib.symbol(c"XTestQueryExtension").ok()?,
                );
                let (mut event, mut error, mut major, mut minor) = (0, 0, 0, 0);
                Some(
                    query(
                        display.display.as_ptr(),
                        &mut event,
                        &mut error,
                        &mut major,
                        &mut minor,
                    ) != 0,
                )
            }
        })
        .unwrap_or(false);

    let xfixes_available = Library::open(c"libXfixes.so.3")
        .ok()
        .and_then(|lib| {
            // SAFETY: `display.display` is a live Xlib Display and `lib` stays
            // loaded for the duration of the query call.
            unsafe {
                let query = std::mem::transmute::<NonNull<c_void>, XFixesQueryExtension>(
                    lib.symbol(c"XFixesQueryExtension").ok()?,
                );
                let (mut event, mut error) = (0, 0);
                Some(query(display.display.as_ptr(), &mut event, &mut error) != 0)
            }
        })
        .unwrap_or(false);

    X11Capabilities {
        display_openable: true,
        xtest_available,
        xfixes_available,
        clipboard_available: true,
        global_shortcuts_available: true,
    }
}

type WlDisplayConnect = unsafe extern "C" fn(*const c_char) -> Handle;
type WlDisplayDisconnect = unsafe extern "C" fn(Handle);

struct OwnedWlDisplay {
    display: NonNull<c_void>,
    disconnect: WlDisplayDisconnect,
    // Kept last so Drop disconnects before dlclose runs.
    _lib: Library,
}

impl OwnedWlDisplay {
    fn connect() -> Option<Self> {
        let lib = Library::open(c"libwayland-client.so.0").ok()?;
        // SAFETY: signatures match libwayland-client.so.0. Passing NULL
        // connects passively to WAYLAND_DISPLAY and returns NULL on failure.
        unsafe {
            let connect = std::mem::transmute::<NonNull<c_void>, WlDisplayConnect>(
                lib.symbol(c"wl_display_connect").ok()?,
            );
            let disconnect = std::mem::transmute::<NonNull<c_void>, WlDisplayDisconnect>(
                lib.symbol(c"wl_display_disconnect").ok()?,
            );
            let display = NonNull::new(connect(null()))?;
            Some(Self {
                display,
                disconnect,
                _lib: lib,
            })
        }
    }
}

impl Drop for OwnedWlDisplay {
    fn drop(&mut self) {
        // SAFETY: `self.display` was returned by `wl_display_connect` from
        // `_lib`, which remains loaded until after this `Drop` returns.
        unsafe {
            (self.disconnect)(self.display.as_ptr());
        }
    }
}

const G_BUS_TYPE_SESSION: c_int = 2;
const G_DBUS_CALL_FLAGS_NONE: c_int = 0;
const PORTAL_PROBE_TIMEOUT_MS: c_int = 250;

type BusGetSync = unsafe extern "C" fn(c_int, Handle, *mut Handle) -> Handle;
type ConnectionCallSync = unsafe extern "C" fn(
    Handle,
    *const c_char,
    *const c_char,
    *const c_char,
    *const c_char,
    Handle,
    Handle,
    c_int,
    c_int,
    Handle,
    *mut Handle,
) -> Handle;
type VariantGetChildValue = unsafe extern "C" fn(Handle, usize) -> Handle;
type VariantGetVariant = unsafe extern "C" fn(Handle) -> Handle;
type VariantIsOfType = unsafe extern "C" fn(Handle, *const c_char) -> c_int;
type VariantGetUint32 = unsafe extern "C" fn(Handle) -> u32;
type ErrorFree = unsafe extern "C" fn(Handle);

struct OwnedGPtr {
    ptr: NonNull<c_void>,
    release: Unref,
}

impl Drop for OwnedGPtr {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is an owned GLib/GObject pointer paired with its
        // matching unref function while `libgio-2.0.so.0` remains loaded.
        unsafe {
            (self.release)(self.ptr.as_ptr());
        }
    }
}

struct GioPortalProbe {
    bus_get_sync: BusGetSync,
    call_sync: ConnectionCallSync,
    variant_new: NewVariant,
    variant_get_child: VariantGetChildValue,
    variant_get_variant: VariantGetVariant,
    variant_is_of_type: VariantIsOfType,
    variant_get_uint32: VariantGetUint32,
    variant_unref: Unref,
    object_unref: Unref,
    error_free: ErrorFree,
    // Kept last so all owned GLib objects are released before dlclose.
    _lib: Library,
}

impl GioPortalProbe {
    fn open() -> Option<Self> {
        let lib = Library::open(c"libgio-2.0.so.0").ok()?;
        // SAFETY: all symbol signatures match GIO/GLib/GObject C ABIs.
        // `_lib` is retained on `Self` for the entire lifetime of these pointers.
        unsafe {
            Some(Self {
                bus_get_sync: std::mem::transmute::<NonNull<c_void>, BusGetSync>(
                    lib.symbol(c"g_bus_get_sync").ok()?,
                ),
                call_sync: std::mem::transmute::<NonNull<c_void>, ConnectionCallSync>(
                    lib.symbol(c"g_dbus_connection_call_sync").ok()?,
                ),
                variant_new: std::mem::transmute::<NonNull<c_void>, NewVariant>(
                    lib.symbol(c"g_variant_new").ok()?,
                ),
                variant_get_child: std::mem::transmute::<NonNull<c_void>, VariantGetChildValue>(
                    lib.symbol(c"g_variant_get_child_value").ok()?,
                ),
                variant_get_variant: std::mem::transmute::<NonNull<c_void>, VariantGetVariant>(
                    lib.symbol(c"g_variant_get_variant").ok()?,
                ),
                variant_is_of_type: std::mem::transmute::<NonNull<c_void>, VariantIsOfType>(
                    lib.symbol(c"g_variant_is_of_type").ok()?,
                ),
                variant_get_uint32: std::mem::transmute::<NonNull<c_void>, VariantGetUint32>(
                    lib.symbol(c"g_variant_get_uint32").ok()?,
                ),
                variant_unref: std::mem::transmute::<NonNull<c_void>, Unref>(
                    lib.symbol(c"g_variant_unref").ok()?,
                ),
                object_unref: std::mem::transmute::<NonNull<c_void>, Unref>(
                    lib.symbol(c"g_object_unref").ok()?,
                ),
                error_free: std::mem::transmute::<NonNull<c_void>, ErrorFree>(
                    lib.symbol(c"g_error_free").ok()?,
                ),
                _lib: lib,
            })
        }
    }

    fn connect_session_bus(&self) -> Option<OwnedGPtr> {
        let mut error = null_mut();
        // SAFETY: `g_bus_get_sync` returns an owned GDBusConnection or sets `error`.
        let conn = unsafe { (self.bus_get_sync)(G_BUS_TYPE_SESSION, null_mut(), &mut error) };
        if !error.is_null() {
            // SAFETY: non-null GError returned by GIO must be freed once.
            unsafe { (self.error_free)(error) };
        }
        NonNull::new(conn).map(|ptr| OwnedGPtr {
            ptr,
            release: self.object_unref,
        })
    }

    fn get_u32_property(
        &self,
        connection: &OwnedGPtr,
        interface: &CStr,
        property: &CStr,
    ) -> Option<u32> {
        // SAFETY: `(ss)` matches the two NUL-terminated CStr pointers.
        // GIO sinks the floating `params` variant during `call_sync`.
        let params =
            unsafe { (self.variant_new)(c"(ss)".as_ptr(), interface.as_ptr(), property.as_ptr()) };
        if params.is_null() {
            return None;
        }
        let mut error = null_mut();
        // SAFETY: read-only `org.freedesktop.DBus.Properties.Get` with a
        // bounded 250 ms timeout; never triggers a portal permission prompt.
        let reply = unsafe {
            (self.call_sync)(
                connection.ptr.as_ptr(),
                c"org.freedesktop.portal.Desktop".as_ptr(),
                c"/org/freedesktop/portal/desktop".as_ptr(),
                c"org.freedesktop.DBus.Properties".as_ptr(),
                c"Get".as_ptr(),
                params,
                null_mut(),
                G_DBUS_CALL_FLAGS_NONE,
                PORTAL_PROBE_TIMEOUT_MS,
                null_mut(),
                &mut error,
            )
        };
        if !error.is_null() {
            // SAFETY: free any returned GError without logging native strings.
            unsafe { (self.error_free)(error) };
        }
        let reply = OwnedGPtr {
            ptr: NonNull::new(reply)?,
            release: self.variant_unref,
        };
        // SAFETY: validate `(v)` container before extracting child 0.
        if unsafe { (self.variant_is_of_type)(reply.ptr.as_ptr(), c"(v)".as_ptr()) } == 0 {
            return None;
        }
        let boxed = OwnedGPtr {
            // SAFETY: `reply` is a verified 1-tuple `(v)`.
            ptr: NonNull::new(unsafe { (self.variant_get_child)(reply.ptr.as_ptr(), 0) })?,
            release: self.variant_unref,
        };
        let inner = OwnedGPtr {
            // SAFETY: `boxed` is a variant `v`.
            ptr: NonNull::new(unsafe { (self.variant_get_variant)(boxed.ptr.as_ptr()) })?,
            release: self.variant_unref,
        };
        // SAFETY: verify inner type is `u` (uint32) before reading.
        if unsafe { (self.variant_is_of_type)(inner.ptr.as_ptr(), c"u".as_ptr()) } == 0 {
            return None;
        }
        // SAFETY: `inner` is verified to have type `u`.
        Some(unsafe { (self.variant_get_uint32)(inner.ptr.as_ptr()) })
    }
}

/// Passively probe Wayland display reachability and `xdg-desktop-portal`
/// RemoteDesktop / GlobalShortcuts interfaces without prompting the user.
pub(crate) fn probe_wayland(env: &SessionEnv) -> WaylandCapabilities {
    if env.wayland_display.is_none() {
        return WaylandCapabilities::default();
    }
    let display_connectable = OwnedWlDisplay::connect().is_some();
    if !display_connectable {
        return WaylandCapabilities::default();
    }

    let mut caps = WaylandCapabilities {
        display_connectable: true,
        clipboard_available: true,
        local_clipboard_lease_available: false,
        remote_desktop_authorization: Authorization::NotDetermined,
        ..WaylandCapabilities::default()
    };

    if !env.has_session_bus_hint() {
        return caps;
    }

    let Some(gio) = GioPortalProbe::open() else {
        return caps;
    };
    let Some(connection) = gio.connect_session_bus() else {
        return caps;
    };
    caps.dbus_session_available = true;

    let remote_version = gio.get_u32_property(
        &connection,
        c"org.freedesktop.portal.RemoteDesktop",
        c"version",
    );
    let remote_devices = gio.get_u32_property(
        &connection,
        c"org.freedesktop.portal.RemoteDesktop",
        c"AvailableDeviceTypes",
    );
    if let (Some(version), Some(available_device_types)) = (remote_version, remote_devices) {
        caps.portal_service_available = true;
        caps.remote_desktop = RemoteDesktopPortal::Available {
            version,
            available_device_types,
        };
    }

    if let Some(version) = gio.get_u32_property(
        &connection,
        c"org.freedesktop.portal.GlobalShortcuts",
        c"version",
    ) {
        caps.portal_service_available = true;
        caps.global_shortcuts = PortalInterface::Available { version };
    }

    // Explicitly drop `connection` before `gio` (`_lib`) goes out of scope.
    drop(connection);
    caps
}

/// Passively probe session-independent Linux host capabilities without
/// creating files or opening audio devices.
pub(crate) fn probe_system(env: &SessionEnv, session: SessionInfo) -> SystemCapabilities {
    let autostart_available = session.backend != SessionBackend::Unavailable
        && (env
            .xdg_config_home
            .as_deref()
            .is_some_and(|path| Path::new(path).is_absolute())
            || env
                .home
                .as_deref()
                .is_some_and(|path| Path::new(path).is_absolute()));
    SystemCapabilities {
        microphone: Err(Unavailable::Unsupported),
        autostart_available,
        permission_settings_available: false,
        playback_volume_available: false,
        media_pause_available: false,
    }
}
