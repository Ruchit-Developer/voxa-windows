//! Minimal Objective-C runtime and threading helpers shared across macOS
//! platform adapters.
//!
//! All raw pointers are wrapped in small RAII owners (`AutoreleasePool`,
//! `RetainedObject`) and every `objc_msgSend` call casts to the exact C ABI
//! function signature for the target selector.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::NonNull;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

#[link(name = "objc")]
unsafe extern "C" {
    pub(crate) fn objc_autoreleasePoolPush() -> *mut c_void;
    pub(crate) fn objc_autoreleasePoolPop(pool: *mut c_void);
    pub(crate) fn objc_getClass(name: *const c_char) -> *mut c_void;
    pub(crate) fn sel_registerName(name: *const c_char) -> *mut c_void;
    pub(crate) fn objc_msgSend();
    pub(crate) fn objc_retain(obj: *mut c_void) -> *mut c_void;
    pub(crate) fn objc_release(obj: *mut c_void);
    pub(crate) fn objc_allocateClassPair(
        superclass: *mut c_void,
        name: *const c_char,
        extra_bytes: usize,
    ) -> *mut c_void;
    pub(crate) fn objc_registerClassPair(cls: *mut c_void);
    pub(crate) fn class_addMethod(
        cls: *mut c_void,
        name: *mut c_void,
        imp: *const c_void,
        types: *const c_char,
    ) -> u8;
    pub(crate) fn class_addIvar(
        cls: *mut c_void,
        name: *const c_char,
        size: usize,
        alignment: u8,
        types: *const c_char,
    ) -> u8;
    pub(crate) fn class_getInstanceVariable(cls: *mut c_void, name: *const c_char) -> *mut c_void;
    pub(crate) fn ivar_getOffset(ivar: *mut c_void) -> isize;
}

unsafe extern "C" {
    fn pthread_main_np() -> c_int;
}

/// Returns `true` if the current thread is the macOS main thread.
pub(crate) fn is_main_thread() -> bool {
    // SAFETY: `pthread_main_np` is a thread-safe, argument-free libc query on
    // macOS returning 1 on the main thread, 0 on other threads, or -1 on error.
    unsafe { pthread_main_np() == 1 }
}

/// Scoped Objective-C autorelease pool for the current thread.
pub(crate) struct AutoreleasePool(*mut c_void);

impl AutoreleasePool {
    pub(crate) fn push() -> Self {
        // SAFETY: Paired with `objc_autoreleasePoolPop` in `Drop` on the same
        // thread.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `objc_autoreleasePoolPush` on this
        // thread and is popped exactly once.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

/// Owned, retained Objective-C object pointer that balances retain/release on
/// drop.
pub(crate) struct RetainedObject(NonNull<c_void>);

impl RetainedObject {
    /// Takes ownership of an already-retained (`alloc`/`new`/`copy`) pointer.
    ///
    /// # Safety
    /// `ptr` must be a valid Objective-C object with a +1 retain count owned
    /// by the caller.
    pub(crate) unsafe fn from_owned(ptr: *mut c_void) -> Option<Self> {
        NonNull::new(ptr).map(Self)
    }

    /// Retains a borrowed or autoreleased Objective-C object pointer.
    ///
    /// # Safety
    /// `ptr` must be null or a valid live Objective-C object pointer.
    pub(crate) unsafe fn retain(ptr: *mut c_void) -> Option<Self> {
        let non_null = NonNull::new(ptr)?;
        // SAFETY: Caller guarantees `ptr` is a live Objective-C object.
        let retained = unsafe { objc_retain(non_null.as_ptr()) };
        NonNull::new(retained).map(Self)
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for RetainedObject {
    fn drop(&mut self) {
        // SAFETY: `RetainedObject` exclusively owns one retain count on this
        // Objective-C object and releases it exactly once.
        unsafe { objc_release(self.0.as_ptr()) };
    }
}

/// Creates an autoreleased `NSString` from a Rust `&str`.
///
/// Must be called while an [`AutoreleasePool`] is active on the current thread.
pub(crate) fn ns_string_from_str(text: &str) -> Option<*mut c_void> {
    // SAFETY: `NSString` and `alloc` / `initWithBytes:length:encoding:` are
    // standard Foundation selectors invoked with exact C ABI types.
    // `NSUTF8StringEncoding` is 4.
    unsafe {
        let cls = objc_getClass(c"NSString".as_ptr());
        if cls.is_null() {
            return None;
        }
        let sel_alloc = sel_registerName(c"alloc".as_ptr());
        let sel_init = sel_registerName(c"initWithBytes:length:encoding:".as_ptr());
        let sel_autorelease = sel_registerName(c"autorelease".as_ptr());

        let msg_alloc: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_init: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const c_void,
            usize,
            usize,
        ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
        let msg_autorelease: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());

        let raw = msg_alloc(cls, sel_alloc);
        if raw.is_null() {
            return None;
        }
        const NS_UTF8_STRING_ENCODING: usize = 4;
        let initialized = msg_init(
            raw,
            sel_init,
            text.as_ptr().cast(),
            text.len(),
            NS_UTF8_STRING_ENCODING,
        );
        if initialized.is_null() {
            return None;
        }
        Some(msg_autorelease(initialized, sel_autorelease))
    }
}

/// Creates an autoreleased `NSString` from a static NUL-terminated C string.
///
/// Must be called while an [`AutoreleasePool`] is active on the current thread.
pub(crate) fn ns_string_from_cstr(text: &CStr) -> Option<*mut c_void> {
    // SAFETY: `NSString` and `stringWithUTF8String:` are standard Foundation
    // APIs; `text` is a valid NUL-terminated UTF-8 string.
    unsafe {
        let cls = objc_getClass(c"NSString".as_ptr());
        if cls.is_null() {
            return None;
        }
        let sel = sel_registerName(c"stringWithUTF8String:".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let ptr = msg(cls, sel, text.as_ptr());
        (!ptr.is_null()).then_some(ptr)
    }
}

/// Copies an `NSString`'s UTF-8 bytes into an owned `String`.
///
/// # Safety
/// `ns_string` must be null or a valid live `NSString` pointer.
pub(crate) unsafe fn ns_string_to_rust(ns_string: *mut c_void) -> Option<String> {
    if ns_string.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `ns_string` is a live `NSString`. `UTF8String`
    // returns an interior pointer valid for the duration of the active
    // autorelease pool, which we immediately copy into an owned `String`.
    unsafe {
        let sel = sel_registerName(c"UTF8String".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());
        let c_ptr = msg(ns_string, sel);
        if c_ptr.is_null() {
            return None;
        }
        CStr::from_ptr(c_ptr).to_str().ok().map(str::to_owned)
    }
}
