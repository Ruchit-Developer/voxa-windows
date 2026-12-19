//! Windows global keyboard shortcuts backed by Win32 `RegisterHotKey` /
//! `UnregisterHotKey` and `WM_HOTKEY` message dispatch.
//!
//! Pure key-chord translation, conflict reporting, rebinding, `WM_HOTKEY`
//! dispatch, and lost-focus/session-lock release synthesis compile and run
//! tests on any host OS. Direct `user32` FFI is gated behind
//! `#[cfg(target_os = "windows")]`.

use voxa_platform::{
    Fallback, Unavailable,
    shortcuts::{
        BackendError, KeyChord, KeyCode, Modifiers, RawKeyEdge, ShortcutBackend, ShortcutError,
        ShortcutEvent, ShortcutId, ShortcutManager, ShortcutSpec,
    },
};

use crate::capabilities::SessionSnapshot;
use crate::messages::{RawMessage, WindowMessage, decode_message};

// Win32 `RegisterHotKey` modifier flags (`winuser.h`).
pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Win32 error code returned by `GetLastError()` when `RegisterHotKey` fails
/// because another window or Windows itself owns the hotkey chord.
pub const ERROR_HOTKEY_ALREADY_REGISTERED: u32 = 1409;

/// Convert portable [`Modifiers`] into Win32 `RegisterHotKey` modifier flags
/// (including `MOD_NOREPEAT` so OS key-repeat does not flood `WM_HOTKEY`).
pub const fn windows_modifiers(modifiers: Modifiers) -> u32 {
    let mut out = MOD_NOREPEAT;
    if modifiers.contains(Modifiers::ALT) {
        out |= MOD_ALT;
    }
    if modifiers.contains(Modifiers::CONTROL) {
        out |= MOD_CONTROL;
    }
    if modifiers.contains(Modifiers::SHIFT) {
        out |= MOD_SHIFT;
    }
    if modifiers.contains(Modifiers::SUPER) {
        out |= MOD_WIN;
    }
    out
}

/// Convert a portable [`KeyCode`] into a Win32 virtual-key code (`VK_*`).
pub const fn windows_virtual_key(key: KeyCode) -> Option<u32> {
    match key {
        KeyCode::A => Some(0x41),
        KeyCode::B => Some(0x42),
        KeyCode::C => Some(0x43),
        KeyCode::D => Some(0x44),
        KeyCode::E => Some(0x45),
        KeyCode::F => Some(0x46),
        KeyCode::G => Some(0x47),
        KeyCode::H => Some(0x48),
        KeyCode::I => Some(0x49),
        KeyCode::J => Some(0x4A),
        KeyCode::K => Some(0x4B),
        KeyCode::L => Some(0x4C),
        KeyCode::M => Some(0x4D),
        KeyCode::N => Some(0x4E),
        KeyCode::O => Some(0x4F),
        KeyCode::P => Some(0x50),
        KeyCode::Q => Some(0x51),
        KeyCode::R => Some(0x52),
        KeyCode::S => Some(0x53),
        KeyCode::T => Some(0x54),
        KeyCode::U => Some(0x55),
        KeyCode::V => Some(0x56),
        KeyCode::W => Some(0x57),
        KeyCode::X => Some(0x58),
        KeyCode::Y => Some(0x59),
        KeyCode::Z => Some(0x5A),
        KeyCode::Digit0 => Some(0x30),
        KeyCode::Digit1 => Some(0x31),
        KeyCode::Digit2 => Some(0x32),
        KeyCode::Digit3 => Some(0x33),
        KeyCode::Digit4 => Some(0x34),
        KeyCode::Digit5 => Some(0x35),
        KeyCode::Digit6 => Some(0x36),
        KeyCode::Digit7 => Some(0x37),
        KeyCode::Digit8 => Some(0x38),
        KeyCode::Digit9 => Some(0x39),
        KeyCode::F1 => Some(0x70),
        KeyCode::F2 => Some(0x71),
        KeyCode::F3 => Some(0x72),
        KeyCode::F4 => Some(0x73),
        KeyCode::F5 => Some(0x74),
        KeyCode::F6 => Some(0x75),
        KeyCode::F7 => Some(0x76),
        KeyCode::F8 => Some(0x77),
        KeyCode::F9 => Some(0x78),
        KeyCode::F10 => Some(0x79),
        KeyCode::F11 => Some(0x7A),
        KeyCode::F12 => Some(0x7B),
        KeyCode::F13 => Some(0x7C),
        KeyCode::F14 => Some(0x7D),
        KeyCode::F15 => Some(0x7E),
        KeyCode::F16 => Some(0x7F),
        KeyCode::F17 => Some(0x80),
        KeyCode::F18 => Some(0x81),
        KeyCode::F19 => Some(0x82),
        KeyCode::F20 => Some(0x83),
        KeyCode::Space => Some(0x20),
        KeyCode::Enter => Some(0x0D),
        KeyCode::Escape => Some(0x1B),
        KeyCode::Tab => Some(0x09),
        KeyCode::Backspace => Some(0x08),
        KeyCode::Delete => Some(0x2E),
        KeyCode::Insert => Some(0x2D),
        KeyCode::Home => Some(0x24),
        KeyCode::End => Some(0x23),
        KeyCode::PageUp => Some(0x21),
        KeyCode::PageDown => Some(0x22),
        KeyCode::ArrowLeft => Some(0x25),
        KeyCode::ArrowUp => Some(0x26),
        KeyCode::ArrowRight => Some(0x27),
        KeyCode::ArrowDown => Some(0x28),
        KeyCode::Minus => Some(0xBD),        // VK_OEM_MINUS
        KeyCode::Equal => Some(0xBB),        // VK_OEM_PLUS
        KeyCode::BracketLeft => Some(0xDB),  // VK_OEM_4
        KeyCode::BracketRight => Some(0xDD), // VK_OEM_6
        KeyCode::Backslash => Some(0xDC),    // VK_OEM_5
        KeyCode::Semicolon => Some(0xBA),    // VK_OEM_1
        KeyCode::Quote => Some(0xDE),        // VK_OEM_7
        KeyCode::Comma => Some(0xBC),        // VK_OEM_COMMA
        KeyCode::Period => Some(0xBE),       // VK_OEM_PERIOD
        KeyCode::Slash => Some(0xBF),        // VK_OEM_2
        KeyCode::Grave => Some(0xC0),        // VK_OEM_3
    }
}

/// Low-level Win32 hotkey operations abstracted for deterministic cross-OS
/// testing alongside native Win32 `RegisterHotKey` / `UnregisterHotKey`.
pub trait WindowsHotKeyOps {
    /// Passive snapshot of the current Windows desktop session.
    fn session_snapshot(&self) -> SessionSnapshot;

    /// Call `RegisterHotKey(hwnd, id, modifiers, vk)`.
    /// Returns `Err(win32_error_code)` on failure.
    fn register_hot_key(&mut self, id: i32, modifiers: u32, vk: u32) -> Result<(), u32>;

    /// Call `UnregisterHotKey(hwnd, id)`.
    fn unregister_hot_key(&mut self, id: i32);
}

/// Owned token representing a registered Win32 hotkey ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsHotKeyToken {
    pub id: i32,
}

/// Windows implementation of [`ShortcutBackend`].
pub struct WindowsShortcutBackend<O: WindowsHotKeyOps> {
    ops: O,
}

impl<O: WindowsHotKeyOps> WindowsShortcutBackend<O> {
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

impl<O: WindowsHotKeyOps> ShortcutBackend for WindowsShortcutBackend<O> {
    type Token = WindowsHotKeyToken;

    fn availability(&self) -> Result<(), Unavailable> {
        let snapshot = self.ops.session_snapshot();
        if !snapshot.interactive_desktop {
            return Err(Unavailable::Unsupported);
        }
        if snapshot.session_locked {
            return Err(Unavailable::TemporarilyUnavailable);
        }
        Ok(())
    }

    fn register_native(
        &mut self,
        native_id: ShortcutId,
        chord: KeyChord,
    ) -> Result<Self::Token, BackendError> {
        self.availability().map_err(BackendError::Unavailable)?;

        let vk = windows_virtual_key(chord.key)
            .ok_or(BackendError::Unavailable(Unavailable::Unsupported))?;
        let modifiers = windows_modifiers(chord.modifiers);
        let id = i32::try_from(native_id.raw())
            .map_err(|_| BackendError::Unavailable(Unavailable::TemporarilyUnavailable))?;

        self.ops
            .register_hot_key(id, modifiers, vk)
            .map(|()| WindowsHotKeyToken { id })
            .map_err(|code| {
                if code == ERROR_HOTKEY_ALREADY_REGISTERED {
                    BackendError::SystemConflict
                } else {
                    BackendError::Unavailable(Unavailable::TemporarilyUnavailable)
                }
            })
    }

    fn unregister_native(&mut self, token: Self::Token) {
        self.ops.unregister_hot_key(token.id);
    }
}

/// High-level Windows global shortcut controller that pairs [`ShortcutManager`]
/// with Win32 `WM_HOTKEY` and focus/session-change message dispatch.
pub struct WindowsShortcutController<O: WindowsHotKeyOps> {
    manager: ShortcutManager<WindowsShortcutBackend<O>>,
}

impl<O: WindowsHotKeyOps> WindowsShortcutController<O> {
    pub fn new(ops: O) -> Self {
        Self {
            manager: ShortcutManager::new(WindowsShortcutBackend::new(ops)),
        }
    }

    pub fn manager(&self) -> &ShortcutManager<WindowsShortcutBackend<O>> {
        &self.manager
    }

    pub fn manager_mut(&mut self) -> &mut ShortcutManager<WindowsShortcutBackend<O>> {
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

    /// Dispatch a raw Win32 message into the shortcut state machine.
    ///
    /// - `WM_HOTKEY` emits the configured press/toggle transition.
    /// - Focus loss (`WM_ACTIVATEAPP` with `active == false`), session lock,
    ///   session disconnect, and system suspend synthesize releases for any
    ///   held shortcuts so push-to-talk never gets stuck.
    pub fn handle_message(&mut self, raw: RawMessage) -> Vec<ShortcutEvent> {
        match decode_message(raw) {
            WindowMessage::HotKey { id, .. } => {
                if id <= 0 {
                    return Vec::new();
                }
                self.manager
                    .handle_edge(ShortcutId::new(id as u32), RawKeyEdge::Pressed)
                    .into_iter()
                    .collect()
            }
            WindowMessage::ActivateApp { active: false, .. }
            | WindowMessage::SessionLock
            | WindowMessage::SessionDisconnect { .. }
            | WindowMessage::PowerSuspend => self.manager.on_focus_lost(),
            _ => Vec::new(),
        }
    }

    /// Deliver a physical key-up edge observed for `id` (e.g. from key-state
    /// polling or a low-level hook complementing `WM_HOTKEY`).
    pub fn notify_key_released(&mut self, id: ShortcutId) -> Option<ShortcutEvent> {
        let native_id = self.manager.native_id(id)?;
        self.manager.handle_edge(native_id, RawKeyEdge::Released)
    }

    /// Synthesize releases and clear held state for all pressed shortcuts.
    pub fn on_focus_lost(&mut self) -> Vec<ShortcutEvent> {
        self.manager.on_focus_lost()
    }
}

#[cfg(target_os = "windows")]
mod native_win32 {
    use super::WindowsHotKeyOps;
    use crate::capabilities::SessionSnapshot;
    use crate::native::probe_live_session;
    use std::ffi::c_void;
    use std::marker::PhantomData;
    use std::ptr::null_mut;

    type Bool = i32;
    type Dword = u32;
    type Uint = u32;
    type Hwnd = *mut c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(hwnd: Hwnd, id: i32, fs_modifiers: Uint, vk: Uint) -> Bool;
        fn UnregisterHotKey(hwnd: Hwnd, id: i32) -> Bool;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> Dword;
    }

    /// Native Win32 `RegisterHotKey` / `UnregisterHotKey` adapter.
    ///
    /// Thread-affine (`!Send`, `!Sync`) because Win32 hotkeys registered for a
    /// window or thread must be unregistered on the same owning thread.
    pub struct Win32HotKeyOps {
        hwnd: Hwnd,
        _not_send_sync: PhantomData<*mut ()>,
    }

    impl Win32HotKeyOps {
        /// Register hotkeys on the current thread's message queue (`hwnd = NULL`).
        pub const fn for_current_thread() -> Self {
            Self {
                hwnd: null_mut(),
                _not_send_sync: PhantomData,
            }
        }

        /// Register hotkeys associated with an existing `HWND` on the current thread.
        ///
        /// # Safety
        /// `hwnd` must be either null or a valid window handle owned by the
        /// current thread that outlives this [`Win32HotKeyOps`] and every
        /// shortcut registered through it.
        pub const unsafe fn for_hwnd(hwnd: Hwnd) -> Self {
            Self {
                hwnd,
                _not_send_sync: PhantomData,
            }
        }
    }

    impl WindowsHotKeyOps for Win32HotKeyOps {
        fn session_snapshot(&self) -> SessionSnapshot {
            probe_live_session()
        }

        fn register_hot_key(&mut self, id: i32, modifiers: u32, vk: u32) -> Result<(), u32> {
            // SAFETY: `self.hwnd` is either null (thread-queue hotkey) or a
            // caller-guaranteed live `HWND` owned by the current thread.
            let ok = unsafe { RegisterHotKey(self.hwnd, id, modifiers, vk) };
            if ok != 0 {
                Ok(())
            } else {
                // SAFETY: Thread-local Win32 error query with no pointer args.
                Err(unsafe { GetLastError() })
            }
        }

        fn unregister_hot_key(&mut self, id: i32) {
            // SAFETY: Unregisters a hotkey previously registered with the same
            // `self.hwnd` on this owning thread.
            unsafe {
                let _ = UnregisterHotKey(self.hwnd, id);
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use native_win32::Win32HotKeyOps;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use voxa_platform::{
        Shortcut,
        shortcuts::{ShortcutEventKind, ShortcutMode},
    };

    use crate::messages::{
        PBT_APMSUSPEND, WM_ACTIVATEAPP, WM_HOTKEY, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
        WTS_SESSION_LOCK,
    };

    struct MockWin32Ops {
        snapshot: SessionSnapshot,
        system_conflicts: HashSet<(u32, u32)>,
        registered: HashMap<i32, (u32, u32)>,
        unregistered: usize,
    }

    impl MockWin32Ops {
        fn interactive() -> Self {
            Self {
                snapshot: SessionSnapshot::interactive_default(),
                system_conflicts: HashSet::new(),
                registered: HashMap::new(),
                unregistered: 0,
            }
        }
    }

    impl WindowsHotKeyOps for MockWin32Ops {
        fn session_snapshot(&self) -> SessionSnapshot {
            self.snapshot
        }

        fn register_hot_key(&mut self, id: i32, modifiers: u32, vk: u32) -> Result<(), u32> {
            if self.system_conflicts.contains(&(modifiers, vk))
                || self.registered.values().any(|&v| v == (modifiers, vk))
            {
                return Err(ERROR_HOTKEY_ALREADY_REGISTERED);
            }
            self.registered.insert(id, (modifiers, vk));
            Ok(())
        }

        fn unregister_hot_key(&mut self, id: i32) {
            self.unregistered += 1;
            self.registered.remove(&id);
        }
    }

    #[test]
    fn maps_win32_virtual_keys_modifiers_and_wm_hotkey_messages() {
        assert_eq!(windows_virtual_key(KeyCode::Space), Some(0x20));
        assert_eq!(windows_virtual_key(KeyCode::F19), Some(0x82));
        assert_eq!(
            windows_modifiers(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
            MOD_NOREPEAT | MOD_CONTROL | MOD_ALT | MOD_SHIFT
        );

        let lparam = ((0x82usize) << 16) | ((MOD_CONTROL | MOD_ALT) as usize);
        assert_eq!(
            decode_message(RawMessage::new(WM_HOTKEY, 7, lparam as isize)),
            WindowMessage::HotKey {
                id: 7,
                modifiers: (MOD_CONTROL | MOD_ALT) as u16,
                virtual_key: 0x82,
            }
        );
    }

    #[test]
    fn press_release_toggle_and_wm_hotkey_dispatch_work_end_to_end() {
        let mut ctrl = WindowsShortcutController::new(MockWin32Ops::interactive());
        let hold_chord = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::Space);
        let toggle_chord = KeyChord::new(Modifiers::CONTROL | Modifiers::SHIFT, KeyCode::D);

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

        let hold_native = ctrl.manager().native_id(hold_id).unwrap().raw() as usize;
        let toggle_native = ctrl.manager().native_id(toggle_id).unwrap().raw() as usize;

        // WM_HOTKEY press for hold shortcut.
        let events = ctrl.handle_message(RawMessage::new(WM_HOTKEY, hold_native, 0));
        assert_eq!(
            events,
            vec![ShortcutEvent {
                id: hold_id,
                action: Shortcut::HoldToTalk,
                chord: hold_chord,
                kind: ShortcutEventKind::Pressed,
                synthetic: false,
            }]
        );

        // Key-up notification emits physical Released.
        assert_eq!(
            ctrl.notify_key_released(hold_id),
            Some(ShortcutEvent {
                id: hold_id,
                action: Shortcut::HoldToTalk,
                chord: hold_chord,
                kind: ShortcutEventKind::Released,
                synthetic: false,
            })
        );

        // WM_HOTKEY press for toggle shortcut flips active true -> false.
        let events = ctrl.handle_message(RawMessage::new(WM_HOTKEY, toggle_native, 0));
        assert_eq!(events[0].kind, ShortcutEventKind::Toggled { active: true });
        ctrl.notify_key_released(toggle_id);
        let events = ctrl.handle_message(RawMessage::new(WM_HOTKEY, toggle_native, 0));
        assert_eq!(events[0].kind, ShortcutEventKind::Toggled { active: false });
    }

    #[test]
    fn conflict_reporting_and_safe_rebind_rollback_on_win32_error_1409() {
        let mut ops = MockWin32Ops::interactive();
        let os_taken = KeyChord::new(Modifiers::SUPER, KeyCode::L);
        ops.system_conflicts.insert((
            windows_modifiers(os_taken.modifiers),
            windows_virtual_key(os_taken.key).unwrap(),
        ));

        let mut ctrl = WindowsShortcutController::new(ops);
        let chord_a = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::F1);
        let chord_b = KeyChord::new(Modifiers::CONTROL | Modifiers::ALT, KeyCode::F2);

        let id = ctrl
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                chord_a,
                ShortcutMode::PressAndRelease,
            ))
            .unwrap();

        // System conflict (ERROR_HOTKEY_ALREADY_REGISTERED) leaves original binding intact.
        let err = ctrl
            .rebind(
                id,
                ShortcutSpec::new(
                    Shortcut::HoldToTalk,
                    os_taken,
                    ShortcutMode::PressAndRelease,
                ),
            )
            .unwrap_err();
        assert_eq!(err, ShortcutError::SystemConflict { chord: os_taken });
        assert_eq!(err.fallback(), Fallback::SelectAnotherShortcut);
        assert_eq!(ctrl.manager().get(id).unwrap().chord, chord_a);
        assert_eq!(ctrl.manager().backend().ops().unregistered, 0);

        // Successful rebind unregisters old hotkey and activates new one.
        assert_eq!(
            ctrl.rebind(
                id,
                ShortcutSpec::new(Shortcut::HoldToTalk, chord_b, ShortcutMode::PressAndRelease),
            ),
            Ok(None)
        );
        assert_eq!(ctrl.manager().get(id).unwrap().chord, chord_b);
        assert_eq!(ctrl.manager().backend().ops().unregistered, 1);
    }

    #[test]
    fn focus_loss_session_lock_and_suspend_release_held_shortcuts() {
        let mut ctrl = WindowsShortcutController::new(MockWin32Ops::interactive());
        let chord = KeyChord::new(Modifiers::NONE, KeyCode::F19);
        let id = ctrl
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                chord,
                ShortcutMode::PressAndRelease,
            ))
            .unwrap();
        let native = ctrl.manager().native_id(id).unwrap().raw() as usize;

        for interrupting_msg in [
            RawMessage::new(WM_ACTIVATEAPP, 0, 0),
            RawMessage::new(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 1),
            RawMessage::new(WM_POWERBROADCAST, PBT_APMSUSPEND, 0),
        ] {
            let pressed = ctrl.handle_message(RawMessage::new(WM_HOTKEY, native, 0));
            assert_eq!(pressed.len(), 1);
            assert!(ctrl.manager().is_pressed(id));

            let released = ctrl.handle_message(interrupting_msg);
            assert_eq!(
                released,
                vec![ShortcutEvent {
                    id,
                    action: Shortcut::HoldToTalk,
                    chord,
                    kind: ShortcutEventKind::Released,
                    synthetic: true,
                }]
            );
            assert!(!ctrl.manager().is_pressed(id));
        }
    }

    #[test]
    fn non_interactive_and_locked_sessions_report_unavailable_fallbacks() {
        let mut ops = MockWin32Ops::interactive();
        ops.snapshot = SessionSnapshot::non_interactive();
        let mut ctrl = WindowsShortcutController::new(ops);

        assert_eq!(ctrl.availability(), Err(Unavailable::Unsupported));
        assert_eq!(ctrl.fallback(), Some(Fallback::UseAppControls));
        let err = ctrl
            .register(ShortcutSpec::new(
                Shortcut::HoldToTalk,
                KeyChord::new(Modifiers::NONE, KeyCode::F19),
                ShortcutMode::PressAndRelease,
            ))
            .unwrap_err();
        assert_eq!(err, ShortcutError::Unavailable(Unavailable::Unsupported));
        assert_eq!(err.fallback(), Fallback::UseAppControls);

        // Locked interactive desktop reports TemporarilyUnavailable -> Retry.
        ctrl.manager_mut().backend_mut().ops_mut().snapshot = SessionSnapshot {
            session_locked: true,
            ..SessionSnapshot::interactive_default()
        };
        assert_eq!(
            ctrl.availability(),
            Err(Unavailable::TemporarilyUnavailable)
        );
        assert_eq!(ctrl.fallback(), Some(Fallback::Retry));
    }
}
