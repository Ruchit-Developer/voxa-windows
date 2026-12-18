#![cfg(any(target_os = "linux", test))]
//! Linux paste gestures. Bind on the desktop service thread before delivery.
//! A compositor portal is not a focus oracle. The caller must independently
//! verify destination, protection and modifiers or fall back to manual copy.

//! Once V-down is attempted, success means the paste may have been sent.
//! Keep the lease armed even if key release or the portal reply failed.

use voxa_platform::Unavailable;
const CONTROL_L: i32 = 0xffe3;
const V: i32 = b'v' as i32;

// A failed press may have reached the desktop before its reply was lost.
// Always attempt releases in reverse order and never retry a press.
fn chord(
    still_current: &mut dyn FnMut() -> bool,
    mut emit: impl FnMut(i32, bool) -> bool,
) -> Result<(), Unavailable> {
    if !still_current() {
        return Err(Unavailable::TemporarilyUnavailable);
    }
    let ctrl = emit(CONTROL_L, true);
    let try_v = ctrl && still_current();
    if try_v {
        // Once V-down has been submitted a lost reply or failed key-up
        // cannot rule out a pending paste. Keep the lease armed for the
        // read grace period even if the transport reports an error.
        emit(V, true);
        emit(V, false);
    }
    emit(CONTROL_L, false);
    if try_v {
        Ok(())
    } else {
        Err(Unavailable::TemporarilyUnavailable)
    }
}

#[cfg(target_os = "linux")]
pub use native::{WaylandPortal, XTest};

#[cfg(target_os = "linux")]
mod native {
    use super::{CONTROL_L, V, chord};
    use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
    use std::ptr::{NonNull, null_mut};
    use voxa_platform::{
        Unavailable,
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

    type QueryExtension =
        unsafe extern "C" fn(Handle, *mut i32, *mut i32, *mut i32, *mut i32) -> i32;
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
                let keycode = std::mem::transmute::<NonNull<c_void>, Keycode>(
                    lib.symbol(c"XKeysymToKeycode")?,
                );
                let keysym = std::mem::transmute::<NonNull<c_void>, Keysym>(
                    lib.symbol(c"XkbKeycodeToKeysym")?,
                );
                let fake = std::mem::transmute::<NonNull<c_void>, FakeKey>(
                    lib.symbol(c"XTestFakeKeyEvent")?,
                );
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
        pub unsafe fn bind(
            proxy: Handle,
            session: &CStr,
            devices: u32,
        ) -> Result<Self, Unavailable> {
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
                let variant = std::mem::transmute::<NonNull<c_void>, NewVariant>(
                    lib.symbol(c"g_variant_new")?,
                );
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
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_lease_sends_no_events() {
        assert!(chord(&mut || false, |_, _| panic!("unexpected key event")).is_err());
    }

    #[test]
    fn loss_between_keys_releases_only_control() {
        let mut events = vec![];
        let mut checks = [true, false].into_iter();
        assert!(
            chord(&mut || checks.next().unwrap(), |key, down| {
                events.push((key, down));
                true
            })
            .is_err()
        );
        assert_eq!(events, [(CONTROL_L, true), (CONTROL_L, false)]);
    }

    #[test]
    fn uncertain_paste_keeps_lease_and_never_retries() {
        for fail in 0..=4 {
            let mut events = vec![];
            let result = chord(&mut || true, |key, down| {
                events.push((key, down));
                events.len() != fail
            });
            assert_eq!(result.is_ok(), fail != 1);
            if fail == 1 {
                assert_eq!(events, [(CONTROL_L, true), (CONTROL_L, false)]);
            } else {
                assert_eq!(
                    events,
                    [(CONTROL_L, true), (V, true), (V, false), (CONTROL_L, false)]
                );
            }
        }
    }
}
