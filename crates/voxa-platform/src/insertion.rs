//! Native text insertion with fail-closed destination checks and manual copy
//! fallback. The adapter owns the native gesture or injection call. This
//! module sequences permission, destination, modifier and clipboard checks so
//! an untrusted or changed destination never receives automatic text.

use crate::{
    Authorization, Capability, Fallback, Permission, Platform, Restoration, Unavailable,
    permissions::Desktop,
};

/// Native delivery facility selected for the current desktop session.
///
/// macOS posts a paste shortcut through Accessibility, Windows posts a
/// Unicode-safe paste with `SendInput`, X11 uses XTest, and Wayland requires
/// the compositor's RemoteDesktop portal. Use [`InsertionFacility::select`] to
/// map the current session. When no facility is available, callers keep the
/// transcript available for [`Blocked::fallback`] or [`copy_manually`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertionFacility {
    MacOsAccessibility,
    WindowsSendInput,
    X11XTest,
    WaylandRemoteDesktopPortal,
}

impl InsertionFacility {
    /// Wayland has no default global input injection API. A compositor that
    /// does not expose the portal returns `None` so the UI offers manual copy.
    pub fn select(desktop: Desktop, wayland_portal_available: bool) -> Option<Self> {
        match desktop {
            Desktop::MacOS => Some(Self::MacOsAccessibility),
            Desktop::Windows => Some(Self::WindowsSendInput),
            Desktop::X11 => Some(Self::X11XTest),
            Desktop::Wayland if wayland_portal_available => Some(Self::WaylandRemoteDesktopPortal),
            Desktop::Wayland => None,
        }
    }
}

/// What the adapter last observed at the captured destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationState {
    Ready,
    Changed,
    Protected,
    Unavailable,
}

impl DestinationState {
    /// Map an observed destination to the reason automatic insertion is
    /// blocked. Only [`DestinationState::Ready`] permits staging or posting;
    /// protected and unknown targets fail closed without touching the
    /// clipboard.
    pub fn ensure_ready(self) -> Result<(), Blocked> {
        match self {
            Self::Ready => Ok(()),
            Self::Changed => Err(Blocked::ChangedDestination),
            Self::Protected => Err(Blocked::ProtectedDestination),
            Self::Unavailable => Err(Blocked::Unsupported),
        }
    }
}

/// Native insertion adapter. Capture the target when recording starts.
/// [`TextInsertion::insert`] must post one native insertion or paste only and
/// must never retry internally. Report focus changes as [`DestinationState::Changed`].
pub trait TextInsertion {
    /// Opaque destination identity. Keep it free of titles, paths and text.
    type Target: Clone + PartialEq;

    /// Capture the current editable destination without prompting. Return
    /// `PermissionRequired(TextInsertion)` when access is missing.
    fn capture(&mut self) -> Result<Self::Target, Unavailable>;

    /// Recheck focus, window, field and protection immediately before delivery.
    fn check(&mut self, target: &Self::Target) -> DestinationState;

    /// True while Ctrl, Command, Shift, Alt or Fn are held and could turn the
    /// native paste into a different shortcut.
    fn modifiers_down(&mut self) -> bool;

    /// Post exactly one native insertion/paste to the checked target. The
    /// caller has already staged the payload on the clipboard. Call
    /// still_current immediately before posting and abort on error.
    fn insert(
        &mut self,
        target: &Self::Target,
        still_current: &mut dyn FnMut() -> Result<(), Blocked>,
    ) -> Result<(), Blocked>;
}

/// Native key transport. Prepare events before the final guard. Check the guard
/// immediately before posting, including after any modifier round trip.
/// Never retry a possibly delivered shortcut.
pub trait PasteGesture {
    fn facility(&self) -> InsertionFacility;
    fn post(&mut self, still_current: &mut dyn FnMut() -> bool) -> Result<(), Unavailable>;
}

/// Desktop focus service. On desktops without a trusted field identity or
/// protection signal, return Unavailable and offer explicit copy.
pub trait Destination {
    type Target: Clone + PartialEq;
    fn capture(&mut self) -> Result<Self::Target, Unavailable>;
    fn check(&mut self, target: &Self::Target) -> DestinationState;
    fn modifiers_down(&mut self) -> bool;
}

/// Pair the desktop's destination service with the matching native transport.
/// A Wayland session must never fall back to injection through XWayland.
pub struct NativeInsertion<D, G> {
    destination: D,
    gesture: G,
}

impl<D: Destination, G: PasteGesture> NativeInsertion<D, G> {
    pub fn new(
        desktop: Desktop,
        portal_available: bool,
        destination: D,
        gesture: G,
    ) -> Result<Self, Unavailable> {
        if InsertionFacility::select(desktop, portal_available) != Some(gesture.facility()) {
            return Err(Unavailable::Unsupported);
        }
        Ok(Self {
            destination,
            gesture,
        })
    }
}

impl<D: Destination, G: PasteGesture> TextInsertion for NativeInsertion<D, G> {
    type Target = D::Target;
    fn capture(&mut self) -> Result<Self::Target, Unavailable> {
        self.destination.capture()
    }
    fn check(&mut self, target: &Self::Target) -> DestinationState {
        self.destination.check(target)
    }
    fn modifiers_down(&mut self) -> bool {
        self.destination.modifiers_down()
    }
    fn insert(
        &mut self,
        target: &Self::Target,
        still_current: &mut dyn FnMut() -> Result<(), Blocked>,
    ) -> Result<(), Blocked> {
        let mut failure = None;
        let mut first = true;
        let result = self.gesture.post(&mut || {
            let ready = self
                .destination
                .check(target)
                .ensure_ready()
                .and_then(|()| {
                    // On Linux the second guard runs with our own Ctrl held.
                    if first && self.destination.modifiers_down() {
                        return Err(Blocked::ModifiersDown);
                    }
                    still_current()
                });
            first = false;
            failure = ready.err();
            ready.is_ok()
        });
        result.map_err(|error| failure.unwrap_or_else(|| error.into()))
    }
}

/// A blocked automatic delivery. Every variant maps to a user action; none
/// performs a copy or paste on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    Permission(Permission),
    Unsupported,
    ChangedDestination,
    ProtectedDestination,
    ModifiersDown,
    ClipboardBusy,
    ClipboardUnavailable,
    PlatformUnavailable,
}

impl Blocked {
    pub fn fallback(self) -> Fallback {
        match self {
            Self::Permission(permission) => Fallback::ReviewPermission(permission),
            Self::Unsupported => Fallback::SelectTextManually,
            Self::ChangedDestination => Fallback::SelectTextManually,
            Self::ProtectedDestination => Fallback::SelectTextManually,
            Self::ModifiersDown | Self::PlatformUnavailable => Fallback::Retry,
            Self::ClipboardBusy | Self::ClipboardUnavailable => Fallback::SelectTextManually,
        }
    }
}

impl From<Unavailable> for Blocked {
    fn from(error: Unavailable) -> Self {
        match error {
            Unavailable::PermissionRequired(permission) => Self::Permission(permission),
            Unavailable::Unsupported => Self::Unsupported,
            _ => Self::PlatformUnavailable,
        }
    }
}

/// The clipboard lease stays armed after insertion so the adapter can restore
/// it after the destination reads the paste. Drop/teardown must restore it too.
pub enum InsertionOutcome<L> {
    Inserted(L),
    Blocked(Blocked),
}

/// Insert `text` exactly once after checking permissions and the destination.
/// A failed or changed destination leaves the clipboard unchanged. The caller
/// owns the returned lease and calls [`Platform`] after the
/// expected read grace period; on every blocked path this function already
/// restored the snapshot conditionally.
pub fn insert_text<P, T>(
    platform: &mut P,
    insertion: &mut T,
    target: &T::Target,
    text: &str,
) -> InsertionOutcome<P::Lease>
where
    P: Platform,
    T: TextInsertion,
{
    if let Err(reason) = capability(platform) {
        return InsertionOutcome::Blocked(reason);
    }
    if let Err(reason) = permission(platform) {
        return InsertionOutcome::Blocked(reason);
    }
    if let Err(reason) = insertion.check(target).ensure_ready() {
        return InsertionOutcome::Blocked(reason);
    }
    if insertion.modifiers_down() {
        return InsertionOutcome::Blocked(Blocked::ModifiersDown);
    }
    // A prior successful probe never substitutes for a fresh check when
    // staging the temporary clipboard payload.
    if let Err(reason) = capability(platform) {
        return InsertionOutcome::Blocked(reason);
    }
    if let Err(reason) = permission(platform) {
        return InsertionOutcome::Blocked(reason);
    }
    let lease = match platform.stage_local(text) {
        Ok(lease) => lease,
        Err(Unavailable::TemporarilyUnavailable) => {
            return InsertionOutcome::Blocked(Blocked::ClipboardBusy);
        }
        Err(_) => return InsertionOutcome::Blocked(Blocked::ClipboardUnavailable),
    };
    // Pasteboard access can block. Recheck everything before posting once.
    let mut current = || {
        capability(platform)?;
        permission(platform)?;
        match platform.is_current(&lease) {
            Ok(true) => Ok(()),
            _ => Err(Blocked::ClipboardUnavailable),
        }
    };
    let result = if insertion.modifiers_down() {
        Err(Blocked::ModifiersDown)
    } else {
        insertion
            .check(target)
            .ensure_ready()
            .and_then(|()| current())
            .and_then(|()| insertion.insert(target, &mut current))
    };
    match result {
        Ok(()) => InsertionOutcome::Inserted(lease),
        Err(reason) => {
            let _ = platform.restore_if_current(lease);
            InsertionOutcome::Blocked(reason)
        }
    }
}

/// Explicit manual fallback. The user must invoke this action; it never runs
/// automatically after a blocked paste.
pub fn copy_manually<P: Platform>(platform: &mut P, text: &str) -> Result<(), Unavailable> {
    platform.copy(text)
}

/// Restore a staged lease after the destination's read grace period.
pub fn finish_insertion<P: Platform>(
    platform: &mut P,
    lease: P::Lease,
) -> Result<Restoration, Unavailable> {
    platform.restore_if_current(lease)
}

fn capability(platform: &impl Platform) -> Result<(), Blocked> {
    match platform.probe(Capability::TextInsertion) {
        Ok(()) => Ok(()),
        Err(Unavailable::PermissionRequired(permission)) => Err(Blocked::Permission(permission)),
        Err(Unavailable::TemporarilyUnavailable | Unavailable::ShortcutInUse) => {
            Err(Blocked::PlatformUnavailable)
        }
        Err(Unavailable::Unsupported) => Err(Blocked::Unsupported),
    }
}

fn permission(platform: &impl Platform) -> Result<(), Blocked> {
    match platform.authorization(Permission::TextInsertion) {
        Ok(Authorization::Granted) => Ok(()),
        Ok(_) | Err(Unavailable::PermissionRequired(_)) => {
            Err(Blocked::Permission(Permission::TextInsertion))
        }
        Err(Unavailable::Unsupported) => Err(Blocked::Unsupported),
        Err(Unavailable::TemporarilyUnavailable | Unavailable::ShortcutInUse) => {
            Err(Blocked::PlatformUnavailable)
        }
    }
}
