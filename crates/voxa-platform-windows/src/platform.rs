//! Windows implementation of [`voxa_platform::Platform`].
//!
//! Uses a passive session probe so every [`Platform::probe`] and
//! [`Permissions::authorization`] call reflects live desktop state without
//! prompting or caching authorization decisions.

use crate::capabilities::{
    CapabilityStatus, SessionSnapshot, capability_report, desktop, evaluate_authorization,
    evaluate_capability, insertion_facility,
};
use voxa_platform::{
    Authorization, Capability, Clipboard, Permission, Permissions, Platform, Restoration, Shortcut,
    Shortcuts, SystemIntegration, Unavailable, insertion::InsertionFacility, permissions::Desktop,
};

/// Passive source of current Windows session state.
pub trait SessionProbe {
    fn snapshot(&self) -> SessionSnapshot;
}

impl<F> SessionProbe for F
where
    F: Fn() -> SessionSnapshot,
{
    fn snapshot(&self) -> SessionSnapshot {
        self()
    }
}

/// Default Windows session probe.
///
/// On Windows, queries the live process window station and desktop session
/// passively via Win32 APIs. On non-Windows hosts (e.g. cross-platform tests),
/// reports a non-interactive session by default; tests inject a custom probe
/// via [`WindowsPlatform::with_probe`].
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveWindowsProbe;

impl SessionProbe for LiveWindowsProbe {
    fn snapshot(&self) -> SessionSnapshot {
        #[cfg(target_os = "windows")]
        {
            crate::native::probe_live_session()
        }
        #[cfg(not(target_os = "windows"))]
        {
            SessionSnapshot::non_interactive()
        }
    }
}

/// Opaque shortcut registration handle for Windows global shortcuts.
#[derive(Debug)]
pub struct WindowsShortcutRegistration {
    _private: (),
}

/// Opaque clipboard lease handle for Windows local clipboard staging.
#[derive(Debug)]
pub struct WindowsClipboardLease {
    _private: (),
}

/// Windows platform adapter implementing [`voxa_platform::Platform`].
pub struct WindowsPlatform<P = LiveWindowsProbe> {
    probe: P,
}

impl WindowsPlatform<LiveWindowsProbe> {
    /// Construct a Windows platform adapter backed by the live OS probe.
    pub const fn new() -> Self {
        Self {
            probe: LiveWindowsProbe,
        }
    }
}

impl Default for WindowsPlatform<LiveWindowsProbe> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: SessionProbe> WindowsPlatform<P> {
    /// Construct a Windows platform adapter with an injected passive probe.
    pub const fn with_probe(probe: P) -> Self {
        Self { probe }
    }

    /// Active desktop environment (`Desktop::Windows`).
    pub const fn desktop(&self) -> Desktop {
        desktop()
    }

    /// Native insertion facility (`InsertionFacility::WindowsSendInput`).
    pub fn insertion_facility(&self) -> Option<InsertionFacility> {
        insertion_facility()
    }

    /// Capture a fresh passive snapshot of the current Windows session.
    pub fn session_snapshot(&self) -> SessionSnapshot {
        self.probe.snapshot()
    }

    /// Report availability and fallback actions for every platform capability.
    pub fn capability_report(&self) -> Vec<CapabilityStatus> {
        capability_report(&self.probe.snapshot())
    }
}

impl<P: SessionProbe> Platform for WindowsPlatform<P> {
    fn probe(&self, capability: Capability) -> Result<(), Unavailable> {
        evaluate_capability(&self.probe.snapshot(), capability)
    }
}

impl<P: SessionProbe> Permissions for WindowsPlatform<P> {
    fn authorization(&self, permission: Permission) -> Result<Authorization, Unavailable> {
        evaluate_authorization(&self.probe.snapshot(), permission)
    }

    fn request_permission(&mut self, permission: Permission) -> Result<(), Unavailable> {
        // Win32 desktop apps do not have an in-process OS permission prompt
        // dialog for microphone or UIPI text insertion; users manage access
        // through Windows Settings or destination elevation.
        let _ = self.authorization(permission)?;
        Err(Unavailable::Unsupported)
    }
}

impl<P: SessionProbe> Shortcuts for WindowsPlatform<P> {
    type Registration = WindowsShortcutRegistration;

    fn register(&mut self, _action: Shortcut) -> Result<Self::Registration, Unavailable> {
        Err(Unavailable::Unsupported)
    }
}

impl<P: SessionProbe> Clipboard for WindowsPlatform<P> {
    type Lease = WindowsClipboardLease;

    fn copy(&mut self, _text: &str) -> Result<(), Unavailable> {
        Err(Unavailable::Unsupported)
    }

    fn stage_local(&mut self, _text: &str) -> Result<Self::Lease, Unavailable> {
        Err(Unavailable::Unsupported)
    }

    fn is_current(&mut self, _lease: &Self::Lease) -> Result<bool, Unavailable> {
        Err(Unavailable::Unsupported)
    }

    fn restore_if_current(&mut self, _lease: Self::Lease) -> Result<Restoration, Unavailable> {
        Err(Unavailable::Unsupported)
    }
}

impl<P: SessionProbe> SystemIntegration for WindowsPlatform<P> {
    fn open_permission_settings(&mut self, _permission: Permission) -> Result<(), Unavailable> {
        Err(Unavailable::Unsupported)
    }

    fn set_launch_at_login(&mut self, _enabled: bool) -> Result<(), Unavailable> {
        Err(Unavailable::Unsupported)
    }
}
