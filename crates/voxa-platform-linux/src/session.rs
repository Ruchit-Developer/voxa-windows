//! Passive Linux desktop session and compositor detection.
//!
//! Selection is deterministic and never falls back from a Wayland session to
//! XWayland (`DISPLAY`). Missing or unrecognized sessions resolve to
//! [`SessionBackend::Unavailable`] without crashing.

use std::env;
use voxa_platform::permissions::Desktop;

/// Environment variables relevant to Linux desktop session selection.
///
/// Use [`SessionEnv::from_env`] in production and [`SessionEnv::from_lookup`]
/// in tests so process-global environment variables are never mutated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnv {
    pub xdg_session_type: Option<String>,
    pub wayland_display: Option<String>,
    pub display: Option<String>,
    pub xdg_current_desktop: Option<String>,
    pub xdg_session_desktop: Option<String>,
    pub desktop_session: Option<String>,
    pub dbus_session_bus_address: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub xdg_config_home: Option<String>,
    pub home: Option<String>,
}

impl SessionEnv {
    /// Capture the current process environment passively.
    pub fn from_env() -> Self {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Build a snapshot from an injected lookup function.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |key: &str| {
            get(key)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            xdg_session_type: non_empty("XDG_SESSION_TYPE"),
            wayland_display: non_empty("WAYLAND_DISPLAY"),
            display: non_empty("DISPLAY"),
            xdg_current_desktop: non_empty("XDG_CURRENT_DESKTOP"),
            xdg_session_desktop: non_empty("XDG_SESSION_DESKTOP"),
            desktop_session: non_empty("DESKTOP_SESSION"),
            dbus_session_bus_address: non_empty("DBUS_SESSION_BUS_ADDRESS"),
            xdg_runtime_dir: non_empty("XDG_RUNTIME_DIR"),
            xdg_config_home: non_empty("XDG_CONFIG_HOME"),
            home: non_empty("HOME"),
        }
    }

    /// True when either `DBUS_SESSION_BUS_ADDRESS` or `XDG_RUNTIME_DIR` is set.
    pub fn has_session_bus_hint(&self) -> bool {
        self.dbus_session_bus_address.is_some() || self.xdg_runtime_dir.is_some()
    }
}

/// Active Linux display backend selected for the current session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionBackend {
    X11,
    Wayland,
    Unavailable,
}

impl SessionBackend {
    /// Map the selected Linux backend to the portable [`Desktop`] enum.
    pub const fn desktop(self) -> Option<Desktop> {
        match self {
            Self::X11 => Some(Desktop::X11),
            Self::Wayland => Some(Desktop::Wayland),
            Self::Unavailable => None,
        }
    }
}

/// Identified Linux desktop environment or Wayland compositor family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compositor {
    Gnome,
    Kde,
    Sway,
    Hyprland,
    Cosmic,
    Wlroots,
    Xfce,
    Cinnamon,
    Mate,
    Lxqt,
    Unknown,
}

/// Result of passive session and compositor detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionInfo {
    pub backend: SessionBackend,
    pub compositor: Compositor,
    /// True when a Wayland session also exposes an XWayland `DISPLAY`.
    /// XWayland must never be used as a fallback for Wayland text insertion.
    pub xwayland_present: bool,
}

impl SessionInfo {
    /// Portable desktop identifier for this session, if a desktop is active.
    pub const fn desktop(self) -> Option<Desktop> {
        self.backend.desktop()
    }
}

/// Deterministically select the Linux display backend and compositor from `env`.
///
/// Rules:
/// - Explicit `XDG_SESSION_TYPE=wayland` requires `WAYLAND_DISPLAY`; if missing,
///   returns [`SessionBackend::Unavailable`] rather than falling back to XWayland.
/// - Explicit `XDG_SESSION_TYPE=x11` requires `DISPLAY`; if missing, returns
///   [`SessionBackend::Unavailable`].
/// - Explicit non-graphical session types (`tty`, `unspecified`, etc.) return
///   [`SessionBackend::Unavailable`].
/// - When `XDG_SESSION_TYPE` is unset, `WAYLAND_DISPLAY` takes precedence over
///   `DISPLAY` so XWayland sessions never select X11.
pub fn detect_session(env: &SessionEnv) -> SessionInfo {
    let has_wayland = env
        .wayland_display
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    let has_x11 = env
        .display
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());

    let backend = match env
        .xdg_session_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(session_type) if session_type.eq_ignore_ascii_case("wayland") => {
            if has_wayland {
                SessionBackend::Wayland
            } else {
                SessionBackend::Unavailable
            }
        }
        Some(session_type) if session_type.eq_ignore_ascii_case("x11") => {
            if has_x11 {
                SessionBackend::X11
            } else {
                SessionBackend::Unavailable
            }
        }
        Some(_) => SessionBackend::Unavailable,
        None => {
            if has_wayland {
                SessionBackend::Wayland
            } else if has_x11 {
                SessionBackend::X11
            } else {
                SessionBackend::Unavailable
            }
        }
    };

    let compositor = detect_compositor(env);
    let xwayland_present = backend == SessionBackend::Wayland && has_x11;

    SessionInfo {
        backend,
        compositor,
        xwayland_present,
    }
}

fn detect_compositor(env: &SessionEnv) -> Compositor {
    for candidate in [
        env.xdg_current_desktop.as_deref(),
        env.xdg_session_desktop.as_deref(),
        env.desktop_session.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        for token in candidate.split(':') {
            if let Some(compositor) = match_compositor_token(token.trim()) {
                return compositor;
            }
        }
    }
    Compositor::Unknown
}

fn match_compositor_token(token: &str) -> Option<Compositor> {
    if token.is_empty() {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "gnome" | "gnome-classic" | "gnome-flashback" | "gnome-xorg" | "gnome-wayland"
        | "ubuntu" | "unity" | "pantheon" | "budgie" | "budgie-desktop" => Some(Compositor::Gnome),
        "kde" | "plasma" | "plasmawayland" | "plasmax11" => Some(Compositor::Kde),
        "sway" => Some(Compositor::Sway),
        "hyprland" => Some(Compositor::Hyprland),
        "cosmic" => Some(Compositor::Cosmic),
        "river" | "labwc" | "wayfire" | "niri" | "wlroots" | "cage" | "hikari" => {
            Some(Compositor::Wlroots)
        }
        "xfce" | "xfce4" | "xubuntu" => Some(Compositor::Xfce),
        "cinnamon" | "x-cinnamon" => Some(Compositor::Cinnamon),
        "mate" => Some(Compositor::Mate),
        "lxqt" => Some(Compositor::Lxqt),
        _ => None,
    }
}
