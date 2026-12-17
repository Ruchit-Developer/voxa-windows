//! Keep one manager per desktop session. Refresh after returning from OS
//! settings and before each use. A grant never validates a paste destination.

use crate::{Authorization, Permission, Permissions, Unavailable};

/// The adapter supplies the active desktop, including the Linux session type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desktop {
    MacOS,
    Windows,
    X11,
    Wayland,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    NotDetermined,
    Requested,
    Granted,
    Denied,
    Revoked,
    Restricted,
    Unsupported,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionReport {
    pub permission: Permission,
    pub access: Access,
    pub remediation: Option<&'static str>,
}

#[derive(Default)]
struct History {
    previously_granted: bool,
    requested: bool,
}

pub struct PermissionManager {
    desktop: Desktop,
    microphone: History,
    insertion: History,
}

impl PermissionManager {
    pub fn new(desktop: Desktop) -> Self {
        Self {
            desktop,
            microphone: History::default(),
            insertion: History::default(),
        }
    }

    /// Always read current authorization. Only the history of prompts and
    /// past grants is retained, never a cached authorization decision.
    pub fn check(
        &mut self,
        adapter: &impl Permissions,
        permission: Permission,
    ) -> PermissionReport {
        let history = self.history(permission);
        let access = match adapter.authorization(permission) {
            Ok(Authorization::Granted) => {
                history.previously_granted = true;
                Access::Granted
            }
            Ok(Authorization::Restricted) => Access::Restricted,
            Ok(Authorization::NotDetermined) if history.previously_granted => Access::Revoked,
            Ok(Authorization::NotDetermined) if history.requested => Access::Requested,
            Ok(Authorization::NotDetermined) => Access::NotDetermined,
            Ok(Authorization::Denied) | Err(Unavailable::PermissionRequired(_)) => {
                if history.previously_granted {
                    Access::Revoked
                } else {
                    Access::Denied
                }
            }
            Err(Unavailable::Unsupported) => Access::Unsupported,
            Err(_) => Access::Unavailable,
        };
        self.report(permission, access)
    }

    /// Only call from a user action. Suppress duplicate requests while the OS
    /// is still undecided. A rejected dispatch did not open a prompt and can
    /// be retried explicitly. Success still requires a fresh authorization read.
    pub fn request(
        &mut self,
        adapter: &mut impl Permissions,
        permission: Permission,
    ) -> PermissionReport {
        let current = self.check(adapter, permission);
        if current.access != Access::NotDetermined {
            return current;
        }
        match adapter.request_permission(permission) {
            Ok(()) => {
                self.history(permission).requested = true;
                self.check(adapter, permission)
            }
            Err(Unavailable::Unsupported) => self.report(permission, Access::Unsupported),
            Err(Unavailable::PermissionRequired(_)) => self.report(permission, Access::Denied),
            Err(_) => self.report(permission, Access::Unavailable),
        }
    }

    fn history(&mut self, permission: Permission) -> &mut History {
        match permission {
            Permission::Microphone => &mut self.microphone,
            Permission::TextInsertion => &mut self.insertion,
        }
    }

    fn report(&self, permission: Permission, access: Access) -> PermissionReport {
        let remediation = match access {
            Access::Granted => None,
            Access::Restricted => Some("Ask your administrator to review this permission."),
            Access::Unavailable => Some("Check the device and desktop session, then try again."),
            Access::Unsupported => Some(match permission {
                Permission::Microphone => {
                    "Recording is unavailable. Import a local audio file instead."
                }
                Permission::TextInsertion => {
                    "Automatic insertion is unavailable. Select the text and paste it manually."
                }
            }),
            _ => Some(self.desktop.guidance(permission)),
        };
        PermissionReport {
            permission,
            access,
            remediation,
        }
    }
}

impl Desktop {
    fn guidance(self, permission: Permission) -> &'static str {
        use Permission::*;
        match (self, permission) {
            (Self::MacOS, Microphone) => {
                "Allow Voxa under System Settings → Privacy & Security → Microphone."
            }
            (Self::MacOS, TextInsertion) => {
                "Enable this copy of Voxa under System Settings → Privacy & Security → Accessibility."
            }
            (Self::Windows, Microphone) => {
                "In Windows microphone privacy settings, allow microphone access for desktop apps."
            }
            (Self::Windows, TextInsertion) => {
                "Use a non-elevated destination in the same Windows session or paste manually."
            }
            (Self::X11 | Self::Wayland, Microphone) => {
                "Check your Linux sound input and microphone access in desktop or sandbox settings."
            }
            (Self::X11, TextInsertion) => {
                "Check access to the active X11 display or paste manually."
            }
            (Self::Wayland, TextInsertion) => {
                "Review input access in your Wayland desktop's portal prompt or paste manually."
            }
        }
    }
}
