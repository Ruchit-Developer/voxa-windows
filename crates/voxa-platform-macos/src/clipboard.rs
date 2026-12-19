//! AppKit `NSPasteboard` adapter implementing [`voxa_platform::Clipboard`].
//!
//! Temporary dictation staging uses `NSPasteboardContentsCurrentHostOnly` so
//! staged text stays local to this host and tracks ownership solely via
//! `NSPasteboard.changeCount` (never by comparing clipboard text). Overlapping
//! leases are rejected with `Unavailable::TemporarilyUnavailable`, and dropping
//! a lease performs the same conditional restoration as `restore_if_current`.
//!
//! Clipboard contents are never logged; [`MacOsClipboardLease`] deliberately
//! omits `Debug` and `Display`.

use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use voxa_platform::{Clipboard, Restoration, Unavailable};

use crate::objc::{
    AutoreleasePool, RetainedObject, ns_string_from_cstr, ns_string_from_str, objc_getClass,
    objc_msgSend, sel_registerName,
};

const NS_PASTEBOARD_CONTENTS_CURRENT_HOST_ONLY: usize = 1 << 0;
const PASTEBOARD_TYPE_STRING: &std::ffi::CStr = c"public.utf8-plain-text";

/// Checks passively whether `NSPasteboard.generalPasteboard` is available.
pub(crate) fn general_pasteboard_available() -> bool {
    let _pool = AutoreleasePool::push();
    general_pasteboard_ptr().is_some()
}

fn general_pasteboard_ptr() -> Option<*mut c_void> {
    // SAFETY: `NSPasteboard` and `generalPasteboard` are standard AppKit APIs
    // called inside an active autorelease pool.
    unsafe {
        let cls = objc_getClass(c"NSPasteboard".as_ptr());
        if cls.is_null() {
            return None;
        }
        let sel = sel_registerName(c"generalPasteboard".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let board = msg(cls, sel);
        (!board.is_null()).then_some(board)
    }
}

/// # Safety
/// `board` must be a valid live `NSPasteboard` pointer.
unsafe fn pasteboard_change_count(board: *mut c_void) -> isize {
    // SAFETY: Caller guarantees `board` is a live `NSPasteboard`.
    unsafe {
        let sel = sel_registerName(c"changeCount".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
            std::mem::transmute(objc_msgSend as *const ());
        msg(board, sel)
    }
}

/// # Safety
/// `board` must be a valid live `NSPasteboard` pointer.
unsafe fn pasteboard_clear_contents(board: *mut c_void) -> isize {
    // SAFETY: Caller guarantees `board` is a live `NSPasteboard`.
    unsafe {
        let sel = sel_registerName(c"clearContents".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize =
            std::mem::transmute(objc_msgSend as *const ());
        msg(board, sel)
    }
}

/// # Safety
/// `board` must be a valid live `NSPasteboard` pointer.
unsafe fn pasteboard_prepare_local(board: *mut c_void) -> isize {
    // SAFETY: Caller guarantees `board` is a live `NSPasteboard`.
    unsafe {
        let sel = sel_registerName(c"prepareForNewContentsWithOptions:".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> isize =
            std::mem::transmute(objc_msgSend as *const ());
        msg(board, sel, NS_PASTEBOARD_CONTENTS_CURRENT_HOST_ONLY)
    }
}

/// # Safety
/// `board` must be a valid live `NSPasteboard` pointer and an autorelease pool
/// must be active on the current thread.
unsafe fn pasteboard_set_string(board: *mut c_void, text: &str) -> bool {
    let Some(ns_text) = ns_string_from_str(text) else {
        return false;
    };
    let Some(ns_type) = ns_string_from_cstr(PASTEBOARD_TYPE_STRING) else {
        return false;
    };
    // SAFETY: Caller guarantees `board` is live; both `NSString` arguments are
    // valid autoreleased objects in the active pool.
    unsafe {
        let sel = sel_registerName(c"setString:forType:".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> u8 =
            std::mem::transmute(objc_msgSend as *const ());
        msg(board, sel, ns_text, ns_type) != 0
    }
}

/// Deep-copies all current items on `board` into a retained `NSMutableArray` of
/// `NSPasteboardItem`s so prior clipboard formats can be restored verbatim.
///
/// # Safety
/// `board` must be a valid live `NSPasteboard` pointer and an autorelease pool
/// must be active on the current thread.
unsafe fn snapshot_items(board: *mut c_void) -> Option<(isize, RetainedObject)> {
    // SAFETY: Standard AppKit/Foundation selectors invoked with exact C ABI
    // signatures while an autorelease pool is active.
    unsafe {
        let before = pasteboard_change_count(board);

        let sel_items = sel_registerName(c"pasteboardItems".as_ptr());
        let sel_count = sel_registerName(c"count".as_ptr());
        let sel_object_at = sel_registerName(c"objectAtIndex:".as_ptr());
        let sel_types = sel_registerName(c"types".as_ptr());
        let sel_data_for_type = sel_registerName(c"dataForType:".as_ptr());
        let sel_set_data = sel_registerName(c"setData:forType:".as_ptr());
        let sel_alloc = sel_registerName(c"alloc".as_ptr());
        let sel_init = sel_registerName(c"init".as_ptr());
        let sel_array_cap = sel_registerName(c"arrayWithCapacity:".as_ptr());
        let sel_add_object = sel_registerName(c"addObject:".as_ptr());

        let msg_ptr: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_count: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_idx: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_arg1: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_set_data: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> u8 = std::mem::transmute(objc_msgSend as *const ());
        let msg_add: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());

        let items = msg_ptr(board, sel_items);
        if items.is_null() {
            return None;
        }
        let item_count = msg_count(items, sel_count);

        let arr_cls = objc_getClass(c"NSMutableArray".as_ptr());
        let item_cls = objc_getClass(c"NSPasteboardItem".as_ptr());
        if arr_cls.is_null() || item_cls.is_null() {
            return None;
        }
        let saved_raw = msg_idx(arr_cls, sel_array_cap, item_count);
        let saved = RetainedObject::retain(saved_raw)?;

        for i in 0..item_count {
            let original = msg_idx(items, sel_object_at, i);
            if original.is_null() {
                return None;
            }
            let types = msg_ptr(original, sel_types);
            if types.is_null() {
                return None;
            }
            let type_count = msg_count(types, sel_count);
            if type_count == 0 {
                return None;
            }
            let clone_raw = msg_ptr(msg_ptr(item_cls, sel_alloc), sel_init);
            let clone = RetainedObject::from_owned(clone_raw)?;
            for t in 0..type_count {
                let uti = msg_idx(types, sel_object_at, t);
                if uti.is_null() {
                    return None;
                }
                let data = msg_arg1(original, sel_data_for_type, uti);
                if data.is_null() || msg_set_data(clone.as_ptr(), sel_set_data, data, uti) == 0 {
                    return None;
                }
            }
            msg_add(saved.as_ptr(), sel_add_object, clone.as_ptr());
        }

        // Materializing another application's promised data can re-enter AppKit.
        // Fail closed if the pasteboard changed while snapshotting.
        if pasteboard_change_count(board) != before {
            return None;
        }

        Some((before, saved))
    }
}

/// Restores `saved_items` onto `board` if `board.changeCount == expected_token`.
///
/// # Safety
/// `board` must be a valid live `NSPasteboard` pointer and `saved_items` must
/// be a valid `NSArray<NSPasteboardItem*>`.
unsafe fn restore_items_if_current(
    board: *mut c_void,
    expected_token: isize,
    saved_items: &RetainedObject,
) -> Restoration {
    let _pool = AutoreleasePool::push();
    // SAFETY: Caller guarantees `board` and `saved_items` are live objects.
    unsafe {
        if pasteboard_change_count(board) != expected_token {
            return Restoration::PreservedNewerCopy;
        }
        let restore_token = pasteboard_prepare_local(board);
        let sel_count = sel_registerName(c"count".as_ptr());
        let msg_count: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
            std::mem::transmute(objc_msgSend as *const ());
        let count = msg_count(saved_items.as_ptr(), sel_count);
        if count > 0 && pasteboard_change_count(board) == restore_token {
            let sel_write = sel_registerName(c"writeObjects:".as_ptr());
            let msg_write: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> u8 =
                std::mem::transmute(objc_msgSend as *const ());
            let _ = msg_write(board, sel_write, saved_items.as_ptr());
        }
        Restoration::Restored
    }
}

/// Private clipboard lease holding the prior pasteboard items and change
/// generation.
///
/// Deliberately omits `Debug` and `Display` so clipboard contents never enter
/// logs. Dropping an unrestored lease performs the same conditional restoration
/// as [`Clipboard::restore_if_current`].
pub struct MacOsClipboardLease {
    board: RetainedObject,
    change_count: isize,
    saved_items: RetainedObject,
    leased: Arc<AtomicBool>,
    finished: bool,
}

impl MacOsClipboardLease {
    fn restore_inner(&mut self) -> Restoration {
        if self.finished {
            return Restoration::PreservedNewerCopy;
        }
        self.finished = true;
        // SAFETY: `self.board` and `self.saved_items` are retained for the
        // lifetime of `self`.
        let outcome = unsafe {
            restore_items_if_current(self.board.as_ptr(), self.change_count, &self.saved_items)
        };
        self.leased.store(false, Ordering::Release);
        outcome
    }
}

impl Drop for MacOsClipboardLease {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.restore_inner();
        }
    }
}

/// Native AppKit `NSPasteboard` service.
pub struct MacOsClipboard {
    /// When `Some`, operates on a dedicated pasteboard (used for isolated tests).
    /// When `None`, resolves `NSPasteboard.generalPasteboard` on each call.
    custom_board: Option<RetainedObject>,
    release_globally: bool,
    leased: Arc<AtomicBool>,
}

impl Default for MacOsClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsClipboard {
    /// Creates a clipboard adapter targeting `NSPasteboard.generalPasteboard`.
    pub fn new() -> Self {
        Self {
            custom_board: None,
            release_globally: false,
            leased: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Creates an isolated clipboard backed by `[NSPasteboard pasteboardWithUniqueName]`
    /// so tests never read or modify the user's general pasteboard.
    #[cfg(test)]
    pub(crate) fn new_isolated() -> Option<Self> {
        let _pool = AutoreleasePool::push();
        // SAFETY: `pasteboardWithUniqueName` returns an autoreleased
        // `NSPasteboard` that we retain and release globally on drop.
        unsafe {
            let cls = objc_getClass(c"NSPasteboard".as_ptr());
            if cls.is_null() {
                return None;
            }
            let sel = sel_registerName(c"pasteboardWithUniqueName".as_ptr());
            let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let board = RetainedObject::retain(msg(cls, sel))?;
            Some(Self {
                custom_board: Some(board),
                release_globally: true,
                leased: Arc::new(AtomicBool::new(false)),
            })
        }
    }

    fn resolve_board(&self) -> Result<RetainedObject, Unavailable> {
        if let Some(board) = &self.custom_board {
            // SAFETY: `board.as_ptr()` is a live retained `NSPasteboard`.
            return unsafe { RetainedObject::retain(board.as_ptr()) }
                .ok_or(Unavailable::TemporarilyUnavailable);
        }
        let ptr = general_pasteboard_ptr().ok_or(Unavailable::TemporarilyUnavailable)?;
        // SAFETY: `generalPasteboard` returned a live `NSPasteboard` in the
        // active autorelease pool.
        unsafe { RetainedObject::retain(ptr) }.ok_or(Unavailable::TemporarilyUnavailable)
    }

    #[cfg(test)]
    pub(crate) fn read_string(&self) -> Option<String> {
        let _pool = AutoreleasePool::push();
        let board = self.resolve_board().ok()?;
        let ns_type = ns_string_from_cstr(PASTEBOARD_TYPE_STRING)?;
        // SAFETY: `board` is retained and `ns_type` is an autoreleased `NSString`.
        unsafe {
            let sel = sel_registerName(c"stringForType:".as_ptr());
            let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let value = msg(board.as_ptr(), sel, ns_type);
            crate::objc::ns_string_to_rust(value)
        }
    }
}

impl Drop for MacOsClipboard {
    fn drop(&mut self) {
        if self.release_globally
            && let Some(board) = &self.custom_board
        {
            let _pool = AutoreleasePool::push();
            // SAFETY: `board` was created with `pasteboardWithUniqueName` and
            // is still retained until after `releaseGlobally` returns.
            unsafe {
                let sel = sel_registerName(c"releaseGlobally".as_ptr());
                let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                    std::mem::transmute(objc_msgSend as *const ());
                msg(board.as_ptr(), sel);
            }
        }
    }
}

impl Clipboard for MacOsClipboard {
    type Lease = MacOsClipboardLease;

    fn copy(&mut self, text: &str) -> Result<(), Unavailable> {
        let _pool = AutoreleasePool::push();
        let board = self.resolve_board()?;
        // SAFETY: `board` is a retained live `NSPasteboard` in an active pool.
        unsafe {
            pasteboard_clear_contents(board.as_ptr());
            if pasteboard_set_string(board.as_ptr(), text) {
                Ok(())
            } else {
                Err(Unavailable::TemporarilyUnavailable)
            }
        }
    }

    fn stage_local(&mut self, text: &str) -> Result<Self::Lease, Unavailable> {
        if self
            .leased
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(Unavailable::TemporarilyUnavailable);
        }

        let _pool = AutoreleasePool::push();
        let result = (|| {
            let board = self.resolve_board()?;
            // SAFETY: `board` is a retained live `NSPasteboard` in an active pool.
            let (before, saved_items) = unsafe { snapshot_items(board.as_ptr()) }
                .ok_or(Unavailable::TemporarilyUnavailable)?;

            // SAFETY: `board` is live; check changeCount before mutating.
            let token = unsafe {
                if pasteboard_change_count(board.as_ptr()) != before {
                    return Err(Unavailable::TemporarilyUnavailable);
                }
                pasteboard_prepare_local(board.as_ptr())
            };

            // SAFETY: `board` is live in an active autorelease pool.
            let wrote = unsafe {
                pasteboard_change_count(board.as_ptr()) == token
                    && pasteboard_set_string(board.as_ptr(), text)
                    && pasteboard_change_count(board.as_ptr()) == token
            };
            if !wrote {
                // SAFETY: Restore prior items if we still own `token`.
                unsafe {
                    let _ = restore_items_if_current(board.as_ptr(), token, &saved_items);
                }
                return Err(Unavailable::TemporarilyUnavailable);
            }

            Ok(MacOsClipboardLease {
                board,
                change_count: token,
                saved_items,
                leased: Arc::clone(&self.leased),
                finished: false,
            })
        })();

        if result.is_err() {
            self.leased.store(false, Ordering::Release);
        }
        result
    }

    fn is_current(&mut self, lease: &Self::Lease) -> Result<bool, Unavailable> {
        if lease.finished {
            return Ok(false);
        }
        // SAFETY: `lease.board` is a retained live `NSPasteboard`.
        let current = unsafe { pasteboard_change_count(lease.board.as_ptr()) };
        Ok(current == lease.change_count)
    }

    fn restore_if_current(&mut self, mut lease: Self::Lease) -> Result<Restoration, Unavailable> {
        Ok(lease.restore_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_local_restores_original_text_when_still_current() {
        let mut clipboard = MacOsClipboard::new_isolated().unwrap();
        clipboard.copy("original").unwrap();
        assert_eq!(clipboard.read_string().as_deref(), Some("original"));

        let lease = clipboard.stage_local("temporary dictation").unwrap();
        assert_eq!(
            clipboard.read_string().as_deref(),
            Some("temporary dictation")
        );
        assert_eq!(clipboard.is_current(&lease), Ok(true));

        assert_eq!(
            clipboard.restore_if_current(lease),
            Ok(Restoration::Restored)
        );
        assert_eq!(clipboard.read_string().as_deref(), Some("original"));
    }

    #[test]
    fn newer_copy_is_preserved_even_when_text_is_identical() {
        let mut clipboard = MacOsClipboard::new_isolated().unwrap();
        clipboard.copy("original").unwrap();

        let lease = clipboard.stage_local("same text").unwrap();
        clipboard.copy("same text").unwrap();
        assert_eq!(clipboard.is_current(&lease), Ok(false));

        assert_eq!(
            clipboard.restore_if_current(lease),
            Ok(Restoration::PreservedNewerCopy)
        );
        assert_eq!(clipboard.read_string().as_deref(), Some("same text"));
    }

    #[test]
    fn overlapping_leases_are_rejected_until_restored() {
        let mut clipboard = MacOsClipboard::new_isolated().unwrap();
        clipboard.copy("original").unwrap();

        let first = clipboard.stage_local("first").unwrap();
        assert!(matches!(
            clipboard.stage_local("second"),
            Err(Unavailable::TemporarilyUnavailable)
        ));
        assert_eq!(clipboard.read_string().as_deref(), Some("first"));

        assert_eq!(
            clipboard.restore_if_current(first),
            Ok(Restoration::Restored)
        );
        assert_eq!(clipboard.read_string().as_deref(), Some("original"));

        // After restoration, a new lease can be acquired.
        let second = clipboard.stage_local("second").unwrap();
        assert_eq!(
            clipboard.restore_if_current(second),
            Ok(Restoration::Restored)
        );
        assert_eq!(clipboard.read_string().as_deref(), Some("original"));
    }

    #[test]
    fn dropping_lease_performs_conditional_restoration() {
        let mut clipboard = MacOsClipboard::new_isolated().unwrap();
        clipboard.copy("before drop").unwrap();

        {
            let _lease = clipboard.stage_local("staged").unwrap();
            assert_eq!(clipboard.read_string().as_deref(), Some("staged"));
        }
        assert_eq!(clipboard.read_string().as_deref(), Some("before drop"));

        // Dropping after a newer copy preserves the newer copy.
        {
            let _lease = clipboard.stage_local("staged again").unwrap();
            clipboard.copy("user copy").unwrap();
        }
        assert_eq!(clipboard.read_string().as_deref(), Some("user copy"));
    }
}
