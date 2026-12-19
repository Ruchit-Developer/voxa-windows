//! Portable global keyboard shortcut specification, conflict reporting,
//! safe rebinding, and lost-focus release synthesis.
//!
//! Platform crates implement [`ShortcutBackend`] to bridge OS-native
//! registration (Carbon `RegisterEventHotKey`, Win32 `RegisterHotKey`,
//! X11 `XGrabKey`, or Wayland `org.freedesktop.portal.GlobalShortcuts`) into
//! [`ShortcutManager`].

use std::collections::BTreeMap;
use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};

use crate::{Capability, Fallback, Shortcut, Unavailable};

/// Portable modifier key bitmask for global keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const CONTROL: Self = Self(1 << 0);
    pub const ALT: Self = Self(1 << 1);
    pub const SHIFT: Self = Self(1 << 2);
    pub const SUPER: Self = Self(1 << 3);

    const ALL_BITS: u8 = Self::CONTROL.0 | Self::ALT.0 | Self::SHIFT.0 | Self::SUPER.0;

    /// Returns the raw modifier bitmask.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Constructs a [`Modifiers`] mask, discarding unknown bits.
    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::ALL_BITS)
    }

    /// True when no modifier keys are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// True when all modifier bits in `other` are present in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// True when any modifier bit in `other` is present in `self`.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Combines two modifier masks.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Modifiers {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

/// Portable key code for global keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    Space,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
    Grave,
}

impl KeyCode {
    /// True when this key is safe to bind globally without modifiers (function
    /// keys and `Escape`). Printable and navigation keys require at least one
    /// modifier so normal typing is never hijacked.
    pub const fn allows_unmodified(self) -> bool {
        matches!(
            self,
            Self::F1
                | Self::F2
                | Self::F3
                | Self::F4
                | Self::F5
                | Self::F6
                | Self::F7
                | Self::F8
                | Self::F9
                | Self::F10
                | Self::F11
                | Self::F12
                | Self::F13
                | Self::F14
                | Self::F15
                | Self::F16
                | Self::F17
                | Self::F18
                | Self::F19
                | Self::F20
                | Self::Escape
        )
    }
}

/// Modifier mask plus primary key forming a global shortcut binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub modifiers: Modifiers,
    pub key: KeyCode,
}

impl KeyChord {
    pub const fn new(modifiers: Modifiers, key: KeyCode) -> Self {
        Self { modifiers, key }
    }

    /// True when this chord is valid for global registration.
    pub const fn is_valid(self) -> bool {
        !self.modifiers.is_empty() || self.key.allows_unmodified()
    }
}

/// Trigger mode controlling which [`ShortcutEventKind`] edges are emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutMode {
    /// Emit [`ShortcutEventKind::Pressed`] once on key-down (suppresses repeats).
    Press,
    /// Emit [`ShortcutEventKind::Released`] on key-up after a press.
    Release,
    /// Emit [`ShortcutEventKind::Pressed`] on key-down and
    /// [`ShortcutEventKind::Released`] on key-up (push-to-talk).
    PressAndRelease,
    /// Flip active state on each non-repeating key-down and emit
    /// [`ShortcutEventKind::Toggled`].
    Toggle,
}

/// Stable handle identifying a registered shortcut in a [`ShortcutManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShortcutId(u32);

impl ShortcutId {
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Complete configuration for one global shortcut registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShortcutSpec {
    pub action: Shortcut,
    pub chord: KeyChord,
    pub mode: ShortcutMode,
}

impl ShortcutSpec {
    pub const fn new(action: Shortcut, chord: KeyChord, mode: ShortcutMode) -> Self {
        Self {
            action,
            chord,
            mode,
        }
    }
}

/// Semantic shortcut transition delivered to the application core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutEventKind {
    Pressed,
    Released,
    Toggled { active: bool },
}

/// Normalized global shortcut event emitted by [`ShortcutManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutEvent {
    pub id: ShortcutId,
    pub action: Shortcut,
    pub chord: KeyChord,
    pub kind: ShortcutEventKind,
    /// True when synthesized due to focus loss, session lock, rebinding, or
    /// unregistration while held rather than a physical key-up event.
    pub synthetic: bool,
}

/// Raw physical key transition reported by an OS shortcut backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawKeyEdge {
    Pressed,
    Released,
}

/// Errors returned by an OS [`ShortcutBackend`] during native registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendError {
    /// The OS rejected the chord because another application or system
    /// shortcut already owns it.
    SystemConflict,
    /// Global shortcuts are unavailable on the current session or desktop.
    Unavailable(Unavailable),
}

/// Errors returned by [`ShortcutManager`] operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutError {
    /// Chord is not valid for global registration (e.g. unmodified letter key).
    InvalidSpec,
    /// No active registration matches the given [`ShortcutId`].
    NotFound(ShortcutId),
    /// Another active binding in this manager already uses the same [`KeyChord`].
    Conflict {
        existing_id: ShortcutId,
        existing_action: Shortcut,
        chord: KeyChord,
    },
    /// The OS reported that another application or system shortcut owns `chord`.
    SystemConflict { chord: KeyChord },
    /// Global shortcuts are unavailable on the current desktop or session.
    Unavailable(Unavailable),
}

impl ShortcutError {
    /// Recommended UI [`Fallback`] action for this shortcut error.
    pub fn fallback(self) -> Fallback {
        match self {
            Self::InvalidSpec | Self::Conflict { .. } | Self::SystemConflict { .. } => {
                Fallback::SelectAnotherShortcut
            }
            Self::Unavailable(reason) => Capability::GlobalShortcuts.fallback(reason),
            Self::NotFound(_) => Fallback::UseAppControls,
        }
    }
}

impl fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec => write!(f, "invalid global shortcut specification"),
            Self::NotFound(id) => write!(f, "shortcut registration {} not found", id.raw()),
            Self::Conflict { existing_id, .. } => {
                write!(
                    f,
                    "shortcut chord conflicts with existing registration {}",
                    existing_id.raw()
                )
            }
            Self::SystemConflict { .. } => {
                write!(f, "shortcut chord is already registered by the system")
            }
            Self::Unavailable(reason) => write!(f, "global shortcuts unavailable: {reason:?}"),
        }
    }
}

impl std::error::Error for ShortcutError {}

/// OS-specific registration adapter plugged into [`ShortcutManager`].
pub trait ShortcutBackend {
    /// Owned native handle released via [`Self::unregister_native`].
    type Token;

    /// Passive check whether global shortcuts are currently available.
    fn availability(&self) -> Result<(), Unavailable>;

    /// Register `chord` with the OS under `native_id`.
    fn register_native(
        &mut self,
        native_id: ShortcutId,
        chord: KeyChord,
    ) -> Result<Self::Token, BackendError>;

    /// Unregister a previously registered native handle.
    fn unregister_native(&mut self, token: Self::Token);
}

struct RegisteredEntry<T> {
    spec: ShortcutSpec,
    native_id: ShortcutId,
    token: T,
    is_pressed: bool,
    toggle_active: bool,
}

/// Cross-platform global shortcut registry and state machine.
///
/// Enforces local and OS conflict detection, atomic register-before-unregister
/// rebinding (so failed rebinds never leave the user without their previous
/// shortcut), repeat suppression, and stuck-key release synthesis on focus loss.
pub struct ShortcutManager<B: ShortcutBackend> {
    backend: B,
    next_id: u32,
    next_native_id: u32,
    entries: BTreeMap<ShortcutId, RegisteredEntry<B::Token>>,
    native_to_logical: BTreeMap<ShortcutId, ShortcutId>,
    pending_tokens: BTreeMap<ShortcutId, B::Token>,
}

impl<B: ShortcutBackend> ShortcutManager<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            next_id: 1,
            next_native_id: 1,
            entries: BTreeMap::new(),
            native_to_logical: BTreeMap::new(),
            pending_tokens: BTreeMap::new(),
        }
    }

    /// Borrow the underlying backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Mutably borrow the underlying backend.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Passive availability check delegated to the OS backend.
    pub fn availability(&self) -> Result<(), Unavailable> {
        self.backend.availability()
    }

    /// UI [`Fallback`] when global shortcuts are unavailable, or `None` when ready.
    pub fn fallback(&self) -> Option<Fallback> {
        self.backend
            .availability()
            .err()
            .map(|reason| Capability::GlobalShortcuts.fallback(reason))
    }

    /// Number of currently active shortcut registrations.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no shortcuts are registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the active [`ShortcutSpec`] for `id`, if registered.
    pub fn get(&self, id: ShortcutId) -> Option<&ShortcutSpec> {
        self.entries.get(&id).map(|entry| &entry.spec)
    }

    /// Returns the current OS-facing native registration ID for `id`, if registered.
    pub fn native_id(&self, id: ShortcutId) -> Option<ShortcutId> {
        self.entries.get(&id).map(|entry| entry.native_id)
    }

    /// True while the shortcut `id` is currently held down.
    pub fn is_pressed(&self, id: ShortcutId) -> bool {
        self.entries.get(&id).is_some_and(|entry| entry.is_pressed)
    }

    /// Current toggle latch state for `id`.
    pub fn is_toggle_active(&self, id: ShortcutId) -> bool {
        self.entries
            .get(&id)
            .is_some_and(|entry| entry.toggle_active)
    }

    fn alloc_logical_id(&mut self) -> ShortcutId {
        let mut candidate = self.next_id;
        while candidate == 0 || self.entries.contains_key(&ShortcutId(candidate)) {
            candidate = candidate.wrapping_add(1);
        }
        self.next_id = candidate.wrapping_add(1);
        ShortcutId(candidate)
    }

    fn alloc_native_id(&mut self) -> ShortcutId {
        let mut candidate = self.next_native_id;
        while candidate == 0 || self.native_to_logical.contains_key(&ShortcutId(candidate)) {
            candidate = candidate.wrapping_add(1);
        }
        self.next_native_id = candidate.wrapping_add(1);
        ShortcutId(candidate)
    }

    fn find_chord_conflict(
        &self,
        chord: KeyChord,
        exclude: Option<ShortcutId>,
    ) -> Option<ShortcutError> {
        self.entries.iter().find_map(|(&existing_id, entry)| {
            if Some(existing_id) != exclude && entry.spec.chord == chord {
                Some(ShortcutError::Conflict {
                    existing_id,
                    existing_action: entry.spec.action,
                    chord,
                })
            } else {
                None
            }
        })
    }

    /// Register a new global shortcut.
    pub fn register(&mut self, spec: ShortcutSpec) -> Result<ShortcutId, ShortcutError> {
        if !spec.chord.is_valid() {
            return Err(ShortcutError::InvalidSpec);
        }
        if let Some(conflict) = self.find_chord_conflict(spec.chord, None) {
            return Err(conflict);
        }
        self.backend
            .availability()
            .map_err(ShortcutError::Unavailable)?;

        let id = self.alloc_logical_id();
        let native_id = self.alloc_native_id();
        let token = self
            .backend
            .register_native(native_id, spec.chord)
            .map_err(|err| map_backend_error(err, spec.chord))?;

        self.entries.insert(
            id,
            RegisteredEntry {
                spec,
                native_id,
                token,
                is_pressed: false,
                toggle_active: false,
            },
        );
        self.native_to_logical.insert(native_id, id);
        Ok(id)
    }

    /// Unregister an existing shortcut.
    ///
    /// If the shortcut was held in a release-emitting mode, returns a synthetic
    /// [`ShortcutEventKind::Released`] event so callers never stay stuck.
    pub fn unregister(&mut self, id: ShortcutId) -> Result<Option<ShortcutEvent>, ShortcutError> {
        let entry = self
            .entries
            .remove(&id)
            .ok_or(ShortcutError::NotFound(id))?;
        let release = synthetic_release_if_held(id, &entry);
        self.native_to_logical.remove(&entry.native_id);
        self.backend.unregister_native(entry.token);

        Ok(release)
    }

    /// Safely rebind `id` to `new_spec`.
    ///
    /// Validates the new spec, checks local conflicts, and registers the new
    /// native chord *before* unregistering the previous chord. If any step
    /// fails, the existing binding remains active and undisturbed.
    pub fn rebind(
        &mut self,
        id: ShortcutId,
        new_spec: ShortcutSpec,
    ) -> Result<Option<ShortcutEvent>, ShortcutError> {
        if !new_spec.chord.is_valid() {
            return Err(ShortcutError::InvalidSpec);
        }
        let old_chord = self
            .entries
            .get(&id)
            .ok_or(ShortcutError::NotFound(id))?
            .spec
            .chord;

        if let Some(conflict) = self.find_chord_conflict(new_spec.chord, Some(id)) {
            return Err(conflict);
        }

        if new_spec.chord == old_chord {
            let entry = self
                .entries
                .get_mut(&id)
                .expect("checked entry existence above");
            let release = if entry.is_pressed && entry.spec.mode != new_spec.mode {
                let event = synthetic_release_if_held(id, entry);
                entry.is_pressed = false;
                event
            } else {
                None
            };
            if entry.spec.mode != new_spec.mode {
                entry.toggle_active = false;
            }
            entry.spec = new_spec;
            return Ok(release);
        }

        self.backend
            .availability()
            .map_err(ShortcutError::Unavailable)?;

        // Register the new native binding first so a system conflict or
        // temporary OS failure leaves the old shortcut completely intact.
        let new_native_id = self.alloc_native_id();
        let new_token = self
            .backend
            .register_native(new_native_id, new_spec.chord)
            .map_err(|err| map_backend_error(err, new_spec.chord))?;

        let entry = self
            .entries
            .get_mut(&id)
            .expect("checked entry existence above");
        let release = synthetic_release_if_held(id, entry);
        let old_native_id = entry.native_id;
        let old_token = std::mem::replace(&mut entry.token, new_token);
        entry.native_id = new_native_id;
        entry.spec = new_spec;
        entry.is_pressed = false;
        entry.toggle_active = false;

        self.native_to_logical.remove(&old_native_id);
        self.native_to_logical.insert(new_native_id, id);
        self.backend.unregister_native(old_token);

        Ok(release)
    }

    /// Atomically rebind several active shortcuts in one operation.
    ///
    /// Every candidate specification is validated and checked for conflicts
    /// against unchanged registrations before any native call. New OS chords
    /// are registered first; if one fails, every newly registered native chord
    /// is unregistered and no active binding is modified. Only after all new
    /// registrations succeed are existing entries updated and obsolete native
    /// tokens released. Synthetic release events are returned for held
    /// shortcuts whose chord or mode changed.
    pub fn rebind_batch(
        &mut self,
        updates: &[(ShortcutId, ShortcutSpec)],
    ) -> Result<Vec<ShortcutEvent>, ShortcutError> {
        if updates.is_empty() {
            return Ok(Vec::new());
        }
        let mut seen: Vec<ShortcutId> = Vec::with_capacity(updates.len());
        for (id, spec) in updates {
            if seen.contains(id) {
                return Err(ShortcutError::InvalidSpec);
            }
            seen.push(*id);
            if !spec.chord.is_valid() {
                return Err(ShortcutError::InvalidSpec);
            }
            if !self.entries.contains_key(id) {
                return Err(ShortcutError::NotFound(*id));
            }
        }
        // Local conflicts against registrations that are not being changed.
        for (id, spec) in updates {
            let known_id = *id;
            if let Some(conflict) = self.find_chord_conflict(spec.chord, Some(known_id)) {
                if let ShortcutError::Conflict { existing_id, .. } = conflict
                    && updates.iter().any(|(other_id, _)| *other_id == existing_id)
                {
                    // Both registrations are being updated in this batch; the
                    // duplicate-chord check below covers the resulting state.
                } else {
                    return Err(conflict);
                }
            }
        }
        // Also reject two updated entries selecting the same chord.
        for (index, (_, first)) in updates.iter().enumerate() {
            for (_, second) in &updates[index + 1..] {
                if first.chord == second.chord {
                    let first_id = updates[index].0;
                    let spec = *first;
                    return Err(ShortcutError::Conflict {
                        existing_id: first_id,
                        existing_action: spec.action,
                        chord: spec.chord,
                    });
                }
            }
        }

        self.backend
            .availability()
            .map_err(ShortcutError::Unavailable)?;

        // Stage new native registrations. None of these mutate active entries.
        let mut staged: Vec<(ShortcutId, ShortcutId, KeyChord, Option<ShortcutSpec>)> =
            Vec::with_capacity(updates.len());
        for (id, spec) in updates {
            let old_chord = self
                .entries
                .get(id)
                .map(|entry| entry.spec.chord)
                .ok_or(ShortcutError::NotFound(*id))?;
            if old_chord == spec.chord {
                // Same chord: no native registration change required.
                continue;
            }
            let native_id = self.alloc_native_id();
            match self.backend.register_native(native_id, spec.chord) {
                Ok(token) => {
                    staged.push((*id, native_id, spec.chord, Some(*spec)));
                    // Temporarily remember the new token so a later failure can
                    // unregister it through the same backend API.
                    self.pending_tokens.insert(native_id, token);
                }
                Err(error) => {
                    for (native_id, _, _, _) in staged.iter().rev() {
                        if let Some(token) = self.pending_tokens.remove(native_id) {
                            self.backend.unregister_native(token);
                        }
                    }
                    return Err(map_backend_error(error, spec.chord));
                }
            }
        }

        let mut releases = Vec::new();
        for (id, spec) in updates {
            let Some(entry) = self.entries.get_mut(id) else {
                continue;
            };
            let changed_chord = entry.spec.chord != spec.chord;
            let changed_mode = entry.spec.mode != spec.mode;
            if !changed_chord && !changed_mode {
                continue;
            }
            if let Some(event) = synthetic_release_if_held(*id, entry) {
                releases.push(event);
            }
            if changed_chord {
                let Some((_, native_id, _, _)) =
                    staged.iter().find(|(logical, _, _, _)| logical == id)
                else {
                    continue;
                };
                let new_native_id = *native_id;
                let Some(new_token) = self.pending_tokens.remove(&new_native_id) else {
                    continue;
                };
                let old_native_id = entry.native_id;
                let old_token = std::mem::replace(&mut entry.token, new_token);
                entry.native_id = new_native_id;
                self.native_to_logical.remove(&old_native_id);
                self.native_to_logical.insert(new_native_id, *id);
                self.backend.unregister_native(old_token);
            }
            entry.spec = *spec;
            entry.is_pressed = false;
            entry.toggle_active = false;
        }
        Ok(releases)
    }

    /// Process a physical key edge delivered by the OS backend for `native_id`.
    ///
    /// Late events for unregistered or superseded native IDs are ignored.
    pub fn handle_edge(
        &mut self,
        native_id: ShortcutId,
        edge: RawKeyEdge,
    ) -> Option<ShortcutEvent> {
        let id = *self.native_to_logical.get(&native_id)?;
        let entry = self.entries.get_mut(&id)?;
        let spec = entry.spec;

        match (spec.mode, edge) {
            (ShortcutMode::Press, RawKeyEdge::Pressed) => {
                if entry.is_pressed {
                    return None;
                }
                entry.is_pressed = true;
                Some(ShortcutEvent {
                    id,
                    action: spec.action,
                    chord: spec.chord,
                    kind: ShortcutEventKind::Pressed,
                    synthetic: false,
                })
            }
            (ShortcutMode::Press, RawKeyEdge::Released) => {
                entry.is_pressed = false;
                None
            }
            (ShortcutMode::Release, RawKeyEdge::Pressed) => {
                entry.is_pressed = true;
                None
            }
            (ShortcutMode::Release, RawKeyEdge::Released) => {
                if !entry.is_pressed {
                    return None;
                }
                entry.is_pressed = false;
                Some(ShortcutEvent {
                    id,
                    action: spec.action,
                    chord: spec.chord,
                    kind: ShortcutEventKind::Released,
                    synthetic: false,
                })
            }
            (ShortcutMode::PressAndRelease, RawKeyEdge::Pressed) => {
                if entry.is_pressed {
                    return None;
                }
                entry.is_pressed = true;
                Some(ShortcutEvent {
                    id,
                    action: spec.action,
                    chord: spec.chord,
                    kind: ShortcutEventKind::Pressed,
                    synthetic: false,
                })
            }
            (ShortcutMode::PressAndRelease, RawKeyEdge::Released) => {
                if !entry.is_pressed {
                    return None;
                }
                entry.is_pressed = false;
                Some(ShortcutEvent {
                    id,
                    action: spec.action,
                    chord: spec.chord,
                    kind: ShortcutEventKind::Released,
                    synthetic: false,
                })
            }
            (ShortcutMode::Toggle, RawKeyEdge::Pressed) => {
                if entry.is_pressed {
                    return None;
                }
                entry.is_pressed = true;
                entry.toggle_active = !entry.toggle_active;
                Some(ShortcutEvent {
                    id,
                    action: spec.action,
                    chord: spec.chord,
                    kind: ShortcutEventKind::Toggled {
                        active: entry.toggle_active,
                    },
                    synthetic: false,
                })
            }
            (ShortcutMode::Toggle, RawKeyEdge::Released) => {
                entry.is_pressed = false;
                None
            }
        }
    }

    /// Synthesize releases and clear held state for all pressed shortcuts when
    /// window focus, session lock, or compositor state is interrupted.
    ///
    /// Prevents held push-to-talk keys from getting stuck when the OS swallows
    /// the physical key-up event across a focus or session boundary.
    pub fn on_focus_lost(&mut self) -> Vec<ShortcutEvent> {
        let mut events = Vec::new();
        for (&id, entry) in &mut self.entries {
            if entry.is_pressed {
                if let Some(event) = synthetic_release_if_held(id, entry) {
                    events.push(event);
                }
                entry.is_pressed = false;
            }
        }
        events
    }

    /// Unregister all active shortcuts and return any synthetic releases for
    /// held shortcuts.
    pub fn unregister_all(&mut self) -> Vec<ShortcutEvent> {
        let mut events = Vec::new();
        self.native_to_logical.clear();
        let entries = std::mem::take(&mut self.entries);
        for (id, entry) in entries {
            if let Some(event) = synthetic_release_if_held(id, &entry) {
                events.push(event);
            }
            self.backend.unregister_native(entry.token);
        }
        events
    }
}

impl<B: ShortcutBackend> Drop for ShortcutManager<B> {
    fn drop(&mut self) {
        let _ = self.unregister_all();
        let pending = std::mem::take(&mut self.pending_tokens);
        for (_, token) in pending {
            self.backend.unregister_native(token);
        }
    }
}

fn synthetic_release_if_held<T>(
    id: ShortcutId,
    entry: &RegisteredEntry<T>,
) -> Option<ShortcutEvent> {
    if !entry.is_pressed {
        return None;
    }
    match entry.spec.mode {
        ShortcutMode::Release | ShortcutMode::PressAndRelease => Some(ShortcutEvent {
            id,
            action: entry.spec.action,
            chord: entry.spec.chord,
            kind: ShortcutEventKind::Released,
            synthetic: true,
        }),
        ShortcutMode::Press | ShortcutMode::Toggle => None,
    }
}

fn map_backend_error(err: BackendError, chord: KeyChord) -> ShortcutError {
    match err {
        BackendError::SystemConflict => ShortcutError::SystemConflict { chord },
        BackendError::Unavailable(reason) => ShortcutError::Unavailable(reason),
    }
}
