//! Portable Win32 window message constants and pure decoding.
//!
//! Keeping message decoding independent of `user32` allows every lifecycle
//! message path to be unit-tested on macOS and Linux while sharing the exact
//! constants used by the native Windows message-only window procedure.

pub const WM_DESTROY: u32 = 0x0002;
pub const WM_CLOSE: u32 = 0x0010;
pub const WM_QUERYENDSESSION: u32 = 0x0011;
pub const WM_QUIT: u32 = 0x0012;
pub const WM_ENDSESSION: u32 = 0x0016;
pub const WM_ACTIVATEAPP: u32 = 0x001C;
pub const WM_NCDESTROY: u32 = 0x0082;
pub const WM_POWERBROADCAST: u32 = 0x0218;
pub const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
pub const WM_HOTKEY: u32 = 0x0312;
pub const WM_APP: u32 = 0x8000;

/// Application-private wakeup message posted across threads via `PostMessageW`.
pub const WM_VOXA_WAKEUP: u32 = WM_APP + 1;
/// Application-private shutdown request posted via `PostMessageW`.
pub const WM_VOXA_SHUTDOWN: u32 = WM_APP + 2;

// WM_POWERBROADCAST wParam values.
pub const PBT_APMSUSPEND: usize = 0x0004;
pub const PBT_APMRESUMESUSPEND: usize = 0x0007;
pub const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

// WM_WTSSESSION_CHANGE wParam values.
pub const WTS_CONSOLE_CONNECT: usize = 0x1;
pub const WTS_CONSOLE_DISCONNECT: usize = 0x2;
pub const WTS_REMOTE_CONNECT: usize = 0x3;
pub const WTS_REMOTE_DISCONNECT: usize = 0x4;
pub const WTS_SESSION_LOGON: usize = 0x5;
pub const WTS_SESSION_LOGOFF: usize = 0x6;
pub const WTS_SESSION_LOCK: usize = 0x7;
pub const WTS_SESSION_UNLOCK: usize = 0x8;

/// Raw Win32 message parameters passed to a window procedure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawMessage {
    pub msg: u32,
    pub wparam: usize,
    pub lparam: isize,
}

impl RawMessage {
    pub const fn new(msg: u32, wparam: usize, lparam: isize) -> Self {
        Self {
            msg,
            wparam,
            lparam,
        }
    }
}

/// Typed representation of the Win32 messages Voxa handles for app lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMessage {
    ActivateApp {
        active: bool,
        other_thread_id: u32,
    },
    PowerSuspend,
    PowerResume {
        automatic: bool,
    },
    SessionLock,
    SessionUnlock,
    SessionConnect {
        remote: bool,
    },
    SessionDisconnect {
        remote: bool,
    },
    SessionLogon,
    SessionLogoff,
    QueryEndSession,
    EndSession {
        ending: bool,
    },
    Close,
    Destroy,
    NcDestroy,
    Wakeup,
    Shutdown,
    HotKey {
        id: i32,
        modifiers: u16,
        virtual_key: u16,
    },
    Unhandled {
        msg: u32,
    },
}

/// How the native `WndProc` should complete a dispatched message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageDisposition {
    /// Return `lresult` directly from `WndProc` without calling `DefWindowProcW`.
    Handled {
        lresult: isize,
        destroy_window: bool,
        post_quit: bool,
    },
    /// Delegate to `DefWindowProcW`.
    DefaultWindowProc,
}

impl MessageDisposition {
    pub const fn handled(lresult: isize) -> Self {
        Self::Handled {
            lresult,
            destroy_window: false,
            post_quit: false,
        }
    }
}

/// Decode raw Win32 message parameters into a typed [`WindowMessage`].
pub const fn decode_message(raw: RawMessage) -> WindowMessage {
    match raw.msg {
        WM_ACTIVATEAPP => WindowMessage::ActivateApp {
            active: raw.wparam != 0,
            other_thread_id: raw.lparam as u32,
        },
        WM_POWERBROADCAST => match raw.wparam {
            PBT_APMSUSPEND => WindowMessage::PowerSuspend,
            PBT_APMRESUMESUSPEND => WindowMessage::PowerResume { automatic: false },
            PBT_APMRESUMEAUTOMATIC => WindowMessage::PowerResume { automatic: true },
            _ => WindowMessage::Unhandled { msg: raw.msg },
        },
        WM_WTSSESSION_CHANGE => match raw.wparam {
            WTS_SESSION_LOCK => WindowMessage::SessionLock,
            WTS_SESSION_UNLOCK => WindowMessage::SessionUnlock,
            WTS_CONSOLE_CONNECT => WindowMessage::SessionConnect { remote: false },
            WTS_REMOTE_CONNECT => WindowMessage::SessionConnect { remote: true },
            WTS_CONSOLE_DISCONNECT => WindowMessage::SessionDisconnect { remote: false },
            WTS_REMOTE_DISCONNECT => WindowMessage::SessionDisconnect { remote: true },
            WTS_SESSION_LOGON => WindowMessage::SessionLogon,
            WTS_SESSION_LOGOFF => WindowMessage::SessionLogoff,
            _ => WindowMessage::Unhandled { msg: raw.msg },
        },
        WM_QUERYENDSESSION => WindowMessage::QueryEndSession,
        WM_ENDSESSION => WindowMessage::EndSession {
            ending: raw.wparam != 0,
        },
        WM_CLOSE => WindowMessage::Close,
        WM_DESTROY => WindowMessage::Destroy,
        WM_NCDESTROY => WindowMessage::NcDestroy,
        WM_VOXA_WAKEUP => WindowMessage::Wakeup,
        WM_VOXA_SHUTDOWN => WindowMessage::Shutdown,
        WM_HOTKEY => WindowMessage::HotKey {
            id: raw.wparam as i32,
            modifiers: (raw.lparam as usize & 0xFFFF) as u16,
            virtual_key: ((raw.lparam as usize >> 16) & 0xFFFF) as u16,
        },
        _ => WindowMessage::Unhandled { msg: raw.msg },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_activation_power_session_and_shutdown_messages() {
        assert_eq!(
            decode_message(RawMessage::new(WM_ACTIVATEAPP, 1, 42)),
            WindowMessage::ActivateApp {
                active: true,
                other_thread_id: 42,
            }
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_ACTIVATEAPP, 0, 99)),
            WindowMessage::ActivateApp {
                active: false,
                other_thread_id: 99,
            }
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_POWERBROADCAST, PBT_APMSUSPEND, 0)),
            WindowMessage::PowerSuspend
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, 0)),
            WindowMessage::PowerResume { automatic: false }
        );
        assert_eq!(
            decode_message(RawMessage::new(
                WM_POWERBROADCAST,
                PBT_APMRESUMEAUTOMATIC,
                0
            )),
            WindowMessage::PowerResume { automatic: true }
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 1)),
            WindowMessage::SessionLock
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK, 1)),
            WindowMessage::SessionUnlock
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_WTSSESSION_CHANGE, WTS_REMOTE_CONNECT, 2)),
            WindowMessage::SessionConnect { remote: true }
        );
        assert_eq!(
            decode_message(RawMessage::new(
                WM_WTSSESSION_CHANGE,
                WTS_CONSOLE_DISCONNECT,
                2
            )),
            WindowMessage::SessionDisconnect { remote: false }
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_WTSSESSION_CHANGE, WTS_SESSION_LOGOFF, 1)),
            WindowMessage::SessionLogoff
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_QUERYENDSESSION, 0, 0)),
            WindowMessage::QueryEndSession
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_ENDSESSION, 1, 0)),
            WindowMessage::EndSession { ending: true }
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_ENDSESSION, 0, 0)),
            WindowMessage::EndSession { ending: false }
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_CLOSE, 0, 0)),
            WindowMessage::Close
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_DESTROY, 0, 0)),
            WindowMessage::Destroy
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_VOXA_WAKEUP, 0, 0)),
            WindowMessage::Wakeup
        );
        assert_eq!(
            decode_message(RawMessage::new(WM_VOXA_SHUTDOWN, 0, 0)),
            WindowMessage::Shutdown
        );
        assert_eq!(
            decode_message(RawMessage::new(0x0400, 0, 0)),
            WindowMessage::Unhandled { msg: 0x0400 }
        );
    }
}
