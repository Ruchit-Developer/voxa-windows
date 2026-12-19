//! Native macOS platform bootstrap and deterministic lifecycle callbacks.
//!
//! Subscribes to AppKit (`NSNotificationCenter.defaultCenter`) and Workspace
//! (`NSWorkspace.sharedWorkspace.notificationCenter`) notifications via a
//! lightweight Objective-C observer class registered once per process.
//!
//! ## Teardown & FFI Safety
//! - The Objective-C observer stores only an opaque `u64` token — never a raw
//!   Rust pointer — so even if AppKit retains the observer across a concurrent
//!   dispatch, a late notification cannot dereference freed Rust memory.
//! - Dropping a [`LifecycleHandle`] (or calling [`LifecycleHandle::teardown`])
//!   marks the slot inactive, removes the token from the global registry,
//!   unregisters the observer from both notification centers, and waits for any
//!   in-flight cross-thread callback to finish before dropping the closure.
//! - Re-entrant teardown from inside the callback itself marks the slot
//!   inactive without deadlocking and drops the closure as soon as the
//!   callback returns.
//! - Every `extern "C"` callback entry point catches Rust panics so unwinding
//!   never crosses the Objective-C ABI boundary.

use std::{
    collections::HashMap,
    ffi::{CStr, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, ThreadId},
};
use voxa_platform::{Unavailable, paths::AppPaths, permissions::Desktop};

use crate::{
    objc::{
        AutoreleasePool, RetainedObject, class_addIvar, class_addMethod, class_getInstanceVariable,
        is_main_thread, ivar_getOffset, ns_string_from_cstr, ns_string_to_rust,
        objc_allocateClassPair, objc_getClass, objc_msgSend, objc_registerClassPair,
        sel_registerName,
    },
    platform::MacOsPlatform,
};

const OBSERVER_CLASS_NAME: &CStr = c"VoxaLifecycleObserver";
const TOKEN_IVAR_NAME: &CStr = c"_voxaToken";
const HANDLE_SELECTOR_NAME: &CStr = c"handleNotification:";

/// macOS desktop and application lifecycle notifications surfaced to Voxa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleEvent {
    ActiveApplicationChanged,
    SystemWillSleep,
    SystemDidWake,
    SessionDidResignActive,
    SessionDidBecomeActive,
    ApplicationDidBecomeActive,
    ApplicationDidResignActive,
    ApplicationWillTerminate,
}

const WORKSPACE_NOTIFICATIONS: [&CStr; 5] = [
    c"NSWorkspaceDidActivateApplicationNotification",
    c"NSWorkspaceWillSleepNotification",
    c"NSWorkspaceDidWakeNotification",
    c"NSWorkspaceSessionDidResignActiveNotification",
    c"NSWorkspaceSessionDidBecomeActiveNotification",
];

const APP_NOTIFICATIONS: [&CStr; 3] = [
    c"NSApplicationDidBecomeActiveNotification",
    c"NSApplicationDidResignActiveNotification",
    c"NSApplicationWillTerminateNotification",
];

impl LifecycleEvent {
    /// Maps an AppKit/Workspace notification name to a [`LifecycleEvent`].
    pub(crate) fn from_notification_name(name: &str) -> Option<Self> {
        match name {
            "NSWorkspaceDidActivateApplicationNotification" => Some(Self::ActiveApplicationChanged),
            "NSWorkspaceWillSleepNotification" => Some(Self::SystemWillSleep),
            "NSWorkspaceDidWakeNotification" => Some(Self::SystemDidWake),
            "NSWorkspaceSessionDidResignActiveNotification" => Some(Self::SessionDidResignActive),
            "NSWorkspaceSessionDidBecomeActiveNotification" => Some(Self::SessionDidBecomeActive),
            "NSApplicationDidBecomeActiveNotification" => Some(Self::ApplicationDidBecomeActive),
            "NSApplicationDidResignActiveNotification" => Some(Self::ApplicationDidResignActive),
            "NSApplicationWillTerminateNotification" => Some(Self::ApplicationWillTerminate),
            _ => None,
        }
    }
}

/// Callback type invoked for native macOS lifecycle notifications.
pub type LifecycleCallback = Box<dyn FnMut(LifecycleEvent) + Send + 'static>;

struct CallbackSlot {
    active: AtomicBool,
    running_thread: Mutex<Option<ThreadId>>,
    callback: Mutex<Option<LifecycleCallback>>,
}

impl CallbackSlot {
    fn new(callback: LifecycleCallback) -> Self {
        Self {
            active: AtomicBool::new(true),
            running_thread: Mutex::new(None),
            callback: Mutex::new(Some(callback)),
        }
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn dispatch(&self, event: LifecycleEvent) -> bool {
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

        // Never allow a Rust panic to unwind across the Objective-C FFI
        // boundary.
        let _ = catch_unwind(AssertUnwindSafe(|| callback(event)));

        {
            let mut running = match self.running_thread.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *running = None;
        }

        // If the callback triggered re-entrant teardown on this thread, drop
        // the closure now that it has returned.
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

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
static REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<CallbackSlot>>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<u64, Arc<CallbackSlot>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dispatch_token(token: u64, event: LifecycleEvent) -> bool {
    let slot = {
        let map = match registry().lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        map.get(&token).cloned()
    };
    match slot {
        Some(slot) => slot.dispatch(event),
        None => false,
    }
}

#[derive(Clone, Copy)]
struct ObserverClass {
    cls: usize,
    token_offset: isize,
}

static OBSERVER_CLASS: OnceLock<Option<ObserverClass>> = OnceLock::new();

/// Objective-C IMP for `-[VoxaLifecycleObserver handleNotification:]`.
///
/// # Safety
/// Invoked by Objective-C `NSNotificationCenter` with a valid live
/// `VoxaLifecycleObserver` `this`, selector `_cmd`, and `NSNotification*`
/// `notification`.
unsafe extern "C" fn handle_notification(
    this: *mut c_void,
    _cmd: *mut c_void,
    notification: *mut c_void,
) {
    let _ = catch_unwind(|| {
        if this.is_null() || notification.is_null() {
            return;
        }
        let Some(info) = observer_class() else {
            return;
        };
        // SAFETY: `this` is an instance of `VoxaLifecycleObserver` whose
        // `_voxaToken` ivar sits at `info.token_offset` with type `u64`.
        let token = unsafe {
            this.cast::<u8>()
                .offset(info.token_offset)
                .cast::<u64>()
                .read_unaligned()
        };
        let _pool = AutoreleasePool::push();
        // SAFETY: `notification` is a live `NSNotification` and `name` returns
        // an `NSString*` valid for the current autorelease pool.
        let name = unsafe {
            let sel_name = sel_registerName(c"name".as_ptr());
            let msg_name: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let ns_name = msg_name(notification, sel_name);
            ns_string_to_rust(ns_name)
        };
        if let Some(name) = name
            && let Some(event) = LifecycleEvent::from_notification_name(&name)
        {
            let _ = dispatch_token(token, event);
        }
    });
}

fn observer_class() -> Option<ObserverClass> {
    *OBSERVER_CLASS.get_or_init(|| {
        // SAFETY: Registers a single subclass of `NSObject` once per process
        // with one `u64` ivar and one `handleNotification:` method matching
        // type encoding `v@:@`.
        unsafe {
            let existing = objc_getClass(OBSERVER_CLASS_NAME.as_ptr());
            let cls = if !existing.is_null() {
                existing
            } else {
                let superclass = objc_getClass(c"NSObject".as_ptr());
                if superclass.is_null() {
                    return None;
                }
                let allocated = objc_allocateClassPair(superclass, OBSERVER_CLASS_NAME.as_ptr(), 0);
                if allocated.is_null() {
                    return None;
                }
                // `Q` is unsigned long long (`u64`) on 64-bit macOS (arm64 and x86_64).
                // Alignment is log2(align_of::<u64>()) = 3.
                if class_addIvar(
                    allocated,
                    TOKEN_IVAR_NAME.as_ptr(),
                    std::mem::size_of::<u64>(),
                    3,
                    c"Q".as_ptr(),
                ) == 0
                {
                    return None;
                }
                let sel = sel_registerName(HANDLE_SELECTOR_NAME.as_ptr());
                if class_addMethod(
                    allocated,
                    sel,
                    handle_notification as *const c_void,
                    c"v@:@".as_ptr(),
                ) == 0
                {
                    return None;
                }
                objc_registerClassPair(allocated);
                allocated
            };

            let ivar = class_getInstanceVariable(cls, TOKEN_IVAR_NAME.as_ptr());
            if ivar.is_null() {
                return None;
            }
            let token_offset = ivar_getOffset(ivar);
            Some(ObserverClass {
                cls: cls as usize,
                token_offset,
            })
        }
    })
}

fn default_notification_center() -> Option<*mut c_void> {
    // SAFETY: Standard Foundation singleton accessor inside an active pool.
    unsafe {
        let cls = objc_getClass(c"NSNotificationCenter".as_ptr());
        if cls.is_null() {
            return None;
        }
        let sel = sel_registerName(c"defaultCenter".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let ptr = msg(cls, sel);
        (!ptr.is_null()).then_some(ptr)
    }
}

fn workspace_notification_center() -> Option<*mut c_void> {
    // SAFETY: Standard AppKit `NSWorkspace.sharedWorkspace.notificationCenter`
    // accessor inside an active autorelease pool.
    unsafe {
        let cls = objc_getClass(c"NSWorkspace".as_ptr());
        if cls.is_null() {
            return None;
        }
        let sel_shared = sel_registerName(c"sharedWorkspace".as_ptr());
        let sel_center = sel_registerName(c"notificationCenter".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let workspace = msg(cls, sel_shared);
        if workspace.is_null() {
            return None;
        }
        let center = msg(workspace, sel_center);
        (!center.is_null()).then_some(center)
    }
}

/// # Safety
/// `center` must be a live `NSNotificationCenter`, `observer` must be a live
/// `VoxaLifecycleObserver`, and an autorelease pool must be active.
unsafe fn add_observer(center: *mut c_void, observer: *mut c_void, name: &CStr) {
    let Some(ns_name) = ns_string_from_cstr(name) else {
        return;
    };
    // SAFETY: Caller guarantees `center` and `observer` are valid live objects.
    unsafe {
        let sel_add = sel_registerName(c"addObserver:selector:name:object:".as_ptr());
        let sel_handle = sel_registerName(HANDLE_SELECTOR_NAME.as_ptr());
        let msg: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) = std::mem::transmute(objc_msgSend as *const ());
        msg(
            center,
            sel_add,
            observer,
            sel_handle,
            ns_name,
            std::ptr::null_mut(),
        );
    }
}

/// # Safety
/// `center` must be a live `NSNotificationCenter` and `observer` must be a live
/// Objective-C object.
unsafe fn remove_observer(center: *mut c_void, observer: *mut c_void) {
    // SAFETY: Caller guarantees `center` and `observer` are valid live objects.
    unsafe {
        let sel_remove = sel_registerName(c"removeObserver:".as_ptr());
        let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());
        msg(center, sel_remove, observer);
    }
}

/// RAII handle owning one native macOS lifecycle observer registration.
///
/// Dropping this handle (or calling [`Self::teardown`]) deterministically
/// unregisters the observer from AppKit and Workspace notification centers and
/// invalidates the Rust callback so no late events can fire.
pub struct LifecycleHandle {
    token: u64,
    slot: Arc<CallbackSlot>,
    observer: Option<RetainedObject>,
}

// SAFETY: `LifecycleHandle` owns a retained `VoxaLifecycleObserver` whose only
// mutable state is managed behind Rust `Mutex`/`AtomicBool`. On macOS 10.11+,
// `NSNotificationCenter` `removeObserver:` and `objc_release` are thread-safe.
unsafe impl Send for LifecycleHandle {}

impl LifecycleHandle {
    /// Returns `true` if this registration is still active.
    pub fn is_active(&self) -> bool {
        self.observer.is_some() && self.slot.is_active()
    }

    /// Deterministically unregisters the native observer and invalidates the
    /// callback. Safe to call multiple times or re-entrantly from inside the
    /// callback.
    pub fn teardown(&mut self) {
        let Some(observer) = self.observer.take() else {
            self.slot.teardown();
            return;
        };

        // 1. Prevent any new dispatch from starting before touching ObjC.
        self.slot.active.store(false, Ordering::Release);
        {
            let mut map = match registry().lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            map.remove(&self.token);
        }

        // 2. Remove from both notification centers while `observer` is still
        // retained, then release it.
        {
            let _pool = AutoreleasePool::push();
            if let Some(center) = default_notification_center() {
                // SAFETY: `center` and `observer` are live objects.
                unsafe { remove_observer(center, observer.as_ptr()) };
            }
            if let Some(center) = workspace_notification_center() {
                // SAFETY: `center` and `observer` are live objects.
                unsafe { remove_observer(center, observer.as_ptr()) };
            }
            drop(observer);
        }

        // 3. Wait for any in-flight cross-thread callback and drop the closure.
        self.slot.teardown();
    }
}

impl Drop for LifecycleHandle {
    fn drop(&mut self) {
        self.teardown();
    }
}

/// Native macOS notification observer factory.
pub struct LifecycleObserver;

impl LifecycleObserver {
    /// Registers `callback` for macOS AppKit and Workspace lifecycle
    /// notifications. The returned [`LifecycleHandle`] unregisters cleanly on
    /// drop.
    pub fn register<F>(callback: F) -> Result<LifecycleHandle, Unavailable>
    where
        F: FnMut(LifecycleEvent) + Send + 'static,
    {
        let info = observer_class().ok_or(Unavailable::TemporarilyUnavailable)?;
        let _pool = AutoreleasePool::push();

        let default_center =
            default_notification_center().ok_or(Unavailable::TemporarilyUnavailable)?;
        let workspace_center = workspace_notification_center();

        // Allocate `[[VoxaLifecycleObserver alloc] init]`.
        // SAFETY: `info.cls` is a registered `NSObject` subclass; `alloc`/`init`
        // returns a +1 owned instance that we wrap in `RetainedObject`.
        let observer = unsafe {
            let sel_alloc = sel_registerName(c"alloc".as_ptr());
            let sel_init = sel_registerName(c"init".as_ptr());
            let msg: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let raw = msg(info.cls as *mut c_void, sel_alloc);
            if raw.is_null() {
                return Err(Unavailable::TemporarilyUnavailable);
            }
            let initialized = msg(raw, sel_init);
            RetainedObject::from_owned(initialized).ok_or(Unavailable::TemporarilyUnavailable)?
        };

        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(CallbackSlot::new(Box::new(callback)));

        // SAFETY: `observer` is a newly initialized `VoxaLifecycleObserver`
        // with exclusive ownership; writing its `_voxaToken` ivar before
        // registering with any notification center is race-free.
        unsafe {
            observer
                .as_ptr()
                .cast::<u8>()
                .offset(info.token_offset)
                .cast::<u64>()
                .write_unaligned(token);
        }

        {
            let mut map = match registry().lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            map.insert(token, Arc::clone(&slot));
        }

        for name in APP_NOTIFICATIONS {
            // SAFETY: `default_center` and `observer` are live objects in an
            // active autorelease pool.
            unsafe { add_observer(default_center, observer.as_ptr(), name) };
        }
        if let Some(ws_center) = workspace_center {
            for name in WORKSPACE_NOTIFICATIONS {
                // SAFETY: `ws_center` and `observer` are live objects in an
                // active autorelease pool.
                unsafe { add_observer(ws_center, observer.as_ptr(), name) };
            }
        }

        Ok(LifecycleHandle {
            token,
            slot,
            observer: Some(observer),
        })
    }
}

/// macOS `NSApplicationActivationPolicy` values for native bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationPolicy {
    /// Regular foreground app with Dock icon and menu bar (`0`).
    Regular = 0,
    /// Menu-bar / background accessory app without Dock icon (`1`).
    Accessory = 1,
    /// Background-only process with no UI (`2`).
    Prohibited = 2,
}

/// Configuration for [`MacOsBootstrap::start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootstrapOptions {
    /// Optional `NSApplication` activation policy to apply during bootstrap.
    /// Leave `None` for passive/headless startup or when GPUI owns `NSApp`.
    pub activation_policy: Option<ActivationPolicy>,
    /// Whether to install native AppKit/Workspace lifecycle callbacks.
    pub observe_lifecycle: bool,
}

impl Default for BootstrapOptions {
    fn default() -> Self {
        Self {
            activation_policy: None,
            observe_lifecycle: true,
        }
    }
}

fn apply_activation_policy(policy: ActivationPolicy) -> Result<(), Unavailable> {
    // `NSApplication` initialization and activation policy changes must occur
    // on the macOS main thread.
    if !is_main_thread() {
        return Err(Unavailable::TemporarilyUnavailable);
    }
    let _pool = AutoreleasePool::push();
    // SAFETY: Verified we are on the main thread inside an active autorelease
    // pool. `sharedApplication` and `setActivationPolicy:` are standard AppKit
    // selectors with exact C ABI types.
    unsafe {
        let cls = objc_getClass(c"NSApplication".as_ptr());
        if cls.is_null() {
            return Err(Unavailable::Unsupported);
        }
        let sel_shared = sel_registerName(c"sharedApplication".as_ptr());
        let sel_policy = sel_registerName(c"setActivationPolicy:".as_ptr());
        let msg_shared: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_policy: unsafe extern "C" fn(*mut c_void, *mut c_void, isize) -> u8 =
            std::mem::transmute(objc_msgSend as *const ());
        let app = msg_shared(cls, sel_shared);
        if app.is_null() {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        if msg_policy(app, sel_policy, policy as isize) != 0 {
            Ok(())
        } else {
            Err(Unavailable::TemporarilyUnavailable)
        }
    }
}

/// Native macOS platform bootstrap entry point.
pub struct MacOsBootstrap;

impl MacOsBootstrap {
    /// Bootstraps native macOS platform services: resolves per-user paths,
    /// optionally configures `NSApplication` activation policy on the main
    /// thread, constructs [`MacOsPlatform`], and installs lifecycle callbacks.
    pub fn start<F>(
        options: BootstrapOptions,
        callback: F,
    ) -> Result<MacOsPlatformServices, Unavailable>
    where
        F: FnMut(LifecycleEvent) + Send + 'static,
    {
        let paths = AppPaths::current().map_err(|_| Unavailable::TemporarilyUnavailable)?;
        if let Some(policy) = options.activation_policy {
            apply_activation_policy(policy)?;
        }
        let lifecycle = if options.observe_lifecycle {
            Some(LifecycleObserver::register(callback)?)
        } else {
            None
        };
        Ok(MacOsPlatformServices {
            paths,
            platform: MacOsPlatform::new(),
            lifecycle,
        })
    }
}

/// Active macOS platform service bundle owned by the application.
///
/// Tears down native lifecycle callbacks deterministically on [`Self::shutdown`]
/// or `Drop`.
pub struct MacOsPlatformServices {
    paths: AppPaths,
    platform: MacOsPlatform,
    lifecycle: Option<LifecycleHandle>,
}

impl MacOsPlatformServices {
    /// Returns [`Desktop::MacOS`].
    pub const fn desktop(&self) -> Desktop {
        Desktop::MacOS
    }

    /// Returns resolved per-user macOS application directories.
    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// Returns a shared reference to the native [`MacOsPlatform`] adapter.
    pub fn platform(&self) -> &MacOsPlatform {
        &self.platform
    }

    /// Returns a mutable reference to the native [`MacOsPlatform`] adapter.
    pub fn platform_mut(&mut self) -> &mut MacOsPlatform {
        &mut self.platform
    }

    /// Returns `true` if lifecycle notification callbacks are currently active.
    pub fn lifecycle_active(&self) -> bool {
        self.lifecycle
            .as_ref()
            .is_some_and(LifecycleHandle::is_active)
    }

    /// Deterministically tears down native lifecycle callbacks. Idempotent.
    pub fn shutdown(&mut self) {
        if let Some(mut handle) = self.lifecycle.take() {
            handle.teardown();
        }
    }
}

impl Drop for MacOsPlatformServices {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    // Tests that post to the process-global `NSNotificationCenter.defaultCenter`
    // serialize on this lock so parallel test threads do not observe each
    // other's synthetic notifications.
    static NOTIFICATION_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn post_default_notification(name: &CStr) {
        let _pool = AutoreleasePool::push();
        let center = default_notification_center().unwrap();
        let ns_name = ns_string_from_cstr(name).unwrap();
        // SAFETY: `center` is `NSNotificationCenter.defaultCenter` and
        // `ns_name` is a valid autoreleased `NSString`.
        unsafe {
            let sel = sel_registerName(c"postNotificationName:object:".as_ptr());
            let msg: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());
            msg(center, sel, ns_name, std::ptr::null_mut());
        }
    }

    #[test]
    fn notification_names_map_to_expected_lifecycle_events() {
        assert_eq!(
            LifecycleEvent::from_notification_name("NSWorkspaceDidActivateApplicationNotification"),
            Some(LifecycleEvent::ActiveApplicationChanged)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSWorkspaceWillSleepNotification"),
            Some(LifecycleEvent::SystemWillSleep)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSWorkspaceDidWakeNotification"),
            Some(LifecycleEvent::SystemDidWake)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSWorkspaceSessionDidResignActiveNotification"),
            Some(LifecycleEvent::SessionDidResignActive)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSWorkspaceSessionDidBecomeActiveNotification"),
            Some(LifecycleEvent::SessionDidBecomeActive)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSApplicationDidBecomeActiveNotification"),
            Some(LifecycleEvent::ApplicationDidBecomeActive)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSApplicationDidResignActiveNotification"),
            Some(LifecycleEvent::ApplicationDidResignActive)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("NSApplicationWillTerminateNotification"),
            Some(LifecycleEvent::ApplicationWillTerminate)
        );
        assert_eq!(
            LifecycleEvent::from_notification_name("UnknownNotification"),
            None
        );
    }

    #[test]
    fn lifecycle_observer_delivers_native_notifications_and_stops_after_drop() {
        let _serial = NOTIFICATION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&events);

        let handle = LifecycleObserver::register(move |event| {
            recorded.lock().unwrap().push(event);
        })
        .unwrap();
        assert!(handle.is_active());

        post_default_notification(c"NSApplicationDidBecomeActiveNotification");
        post_default_notification(c"NSApplicationDidResignActiveNotification");

        assert_eq!(
            *events.lock().unwrap(),
            vec![
                LifecycleEvent::ApplicationDidBecomeActive,
                LifecycleEvent::ApplicationDidResignActive,
            ]
        );

        let token = handle.token;
        drop(handle);

        // Late notifications after drop must not invoke the callback.
        post_default_notification(c"NSApplicationDidBecomeActiveNotification");
        assert!(!dispatch_token(
            token,
            LifecycleEvent::ApplicationDidBecomeActive
        ));
        assert_eq!(events.lock().unwrap().len(), 2);
    }

    #[test]
    fn reentrant_teardown_inside_callback_does_not_deadlock_and_blocks_future_events() {
        let _serial = NOTIFICATION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let count = Arc::new(AtomicU64::new(0));
        let count_cb = Arc::clone(&count);
        let handle_holder: Arc<Mutex<Option<LifecycleHandle>>> = Arc::new(Mutex::new(None));
        let holder_cb = Arc::clone(&handle_holder);

        let handle = LifecycleObserver::register(move |_event| {
            count_cb.fetch_add(1, Ordering::SeqCst);
            if let Some(mut h) = holder_cb.lock().unwrap().take() {
                h.teardown();
            }
        })
        .unwrap();
        *handle_holder.lock().unwrap() = Some(handle);

        post_default_notification(c"NSApplicationDidBecomeActiveNotification");
        post_default_notification(c"NSApplicationDidResignActiveNotification");

        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cross_thread_teardown_waits_for_inflight_callback_and_suppresses_late_dispatch() {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let entered_cb = Arc::clone(&entered);
        let release_cb = Arc::clone(&release);
        let finished = Arc::new(AtomicBool::new(false));
        let finished_cb = Arc::clone(&finished);

        let mut handle = LifecycleObserver::register(move |_event| {
            entered_cb.wait();
            release_cb.wait();
            finished_cb.store(true, Ordering::SeqCst);
        })
        .unwrap();
        let token = handle.token;

        let dispatcher = thread::spawn(move || {
            dispatch_token(token, LifecycleEvent::SystemWillSleep);
        });

        // Wait until the callback is actively running on `dispatcher`.
        entered.wait();

        let teardown_done = Arc::new(AtomicBool::new(false));
        let teardown_done_bg = Arc::clone(&teardown_done);
        let tearer = thread::spawn(move || {
            handle.teardown();
            teardown_done_bg.store(true, Ordering::SeqCst);
        });

        // Let the callback finish; teardown must only complete once the
        // in-flight callback has returned.
        release.wait();
        dispatcher.join().unwrap();
        tearer.join().unwrap();

        assert!(finished.load(Ordering::SeqCst));
        assert!(teardown_done.load(Ordering::SeqCst));
        assert!(!dispatch_token(token, LifecycleEvent::SystemDidWake));
    }

    #[test]
    fn bootstrap_supports_multiple_start_and_shutdown_cycles() {
        let _serial = NOTIFICATION_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let events = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..3 {
            let recorded = Arc::clone(&events);
            let mut services = MacOsBootstrap::start(BootstrapOptions::default(), move |event| {
                recorded.lock().unwrap().push(event);
            })
            .unwrap();
            assert_eq!(services.desktop(), Desktop::MacOS);
            assert!(services.lifecycle_active());

            post_default_notification(c"NSApplicationDidBecomeActiveNotification");
            services.shutdown();
            assert!(!services.lifecycle_active());

            // Idempotent second shutdown and late notification after shutdown.
            services.shutdown();
            post_default_notification(c"NSApplicationDidResignActiveNotification");
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                LifecycleEvent::ApplicationDidBecomeActive,
                LifecycleEvent::ApplicationDidBecomeActive,
                LifecycleEvent::ApplicationDidBecomeActive,
            ]
        );
    }

    #[test]
    fn activation_policy_off_main_thread_fails_closed() {
        let result = thread::spawn(|| {
            MacOsBootstrap::start(
                BootstrapOptions {
                    activation_policy: Some(ActivationPolicy::Accessory),
                    observe_lifecycle: false,
                },
                |_| {},
            )
            .map(|_| ())
        })
        .join()
        .unwrap();
        assert_eq!(result, Err(Unavailable::TemporarilyUnavailable));
    }
}
