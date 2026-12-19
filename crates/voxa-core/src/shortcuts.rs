//! Portable shortcut configuration, validation, persistence helpers and
//! atomic rebinding through [`ShortcutManager`].
//!
//! The default bindings and modifier/key choices mirror the legacy macOS
//! dashboard (`src/shortcuts.h`): Fn / Globe for push-to-talk, Control+Shift
//! Return for hands-free, and Control+Shift V for replay. Invalid or conflicting
//! bindings are rejected before any native registration changes, and a failed
//! system registration leaves every previously active shortcut intact.

pub use voxa_platform::shortcuts::{
    BackendError, KeyChord, KeyCode, Modifiers, RawKeyEdge, ShortcutBackend, ShortcutError,
    ShortcutEvent, ShortcutEventKind, ShortcutId, ShortcutManager, ShortcutMode, ShortcutSpec,
};
pub use voxa_platform::{Shortcut, Unavailable};

pub use crate::trigger::TriggerMode;

/// Version of the persisted shortcut configuration document.
pub const SHORTCUT_CONFIG_SCHEMA_VERSION: u32 = 1;

/// Modifier combinations offered by the legacy shortcut editor.
pub const MODIFIER_PRESETS: [(Modifiers, &str); 4] = [
    (Modifiers::CONTROL.union(Modifiers::SHIFT), "⌃ ⇧"),
    (Modifiers::CONTROL.union(Modifiers::ALT), "⌃ ⌥"),
    (Modifiers::SHIFT.union(Modifiers::SUPER), "⇧ ⌘"),
    (Modifiers::ALT.union(Modifiers::SUPER), "⌥ ⌘"),
];

/// Key choices offered by the legacy shortcut editor (`src/shortcuts.h`).
pub const KEY_PRESETS: [KeyCode; 28] = [
    KeyCode::Enter,
    KeyCode::Space,
    KeyCode::V,
    KeyCode::D,
    KeyCode::R,
    KeyCode::S,
    KeyCode::A,
    KeyCode::B,
    KeyCode::C,
    KeyCode::E,
    KeyCode::F,
    KeyCode::G,
    KeyCode::H,
    KeyCode::I,
    KeyCode::J,
    KeyCode::K,
    KeyCode::L,
    KeyCode::M,
    KeyCode::N,
    KeyCode::O,
    KeyCode::P,
    KeyCode::Q,
    KeyCode::T,
    KeyCode::U,
    KeyCode::W,
    KeyCode::X,
    KeyCode::Y,
    KeyCode::Z,
];

/// Configurable shortcut actions. Cancel recording remains fixed to Escape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    Primary,
    Toggle,
    Replay,
}

impl ShortcutAction {
    pub const ALL: [Self; 3] = [Self::Primary, Self::Toggle, Self::Replay];

    pub const fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            Self::Toggle => 1,
            Self::Replay => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Primary => "Primary shortcut",
            Self::Toggle => "Hands-free toggle",
            Self::Replay => "Replay last dictation",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Primary => "Start and stop dictation with the primary recording shortcut.",
            Self::Toggle => "Start and stop hands-free dictation with one shortcut.",
            Self::Replay => "Replay the last dictation without recording.",
        }
    }

    pub const fn platform_action(self) -> Shortcut {
        match self {
            Self::Primary => Shortcut::HoldToTalk,
            Self::Toggle => Shortcut::ToggleRecording,
            Self::Replay => Shortcut::Replay,
        }
    }
}

/// One configured global shortcut binding.
///
/// Fn / Globe is a modifier-only trigger and is valid only for the primary
/// action, matching the legacy macOS dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutBinding {
    Function,
    Chord(KeyChord),
}

impl ShortcutBinding {
    pub const fn chord(self) -> Option<KeyChord> {
        match self {
            Self::Function => None,
            Self::Chord(chord) => Some(chord),
        }
    }

    pub const fn is_valid(self) -> bool {
        match self {
            Self::Function => true,
            Self::Chord(chord) => chord.is_valid(),
        }
    }

    /// Compact canonical storage form, for example `fn` or
    /// `control+shift+enter`.
    pub fn storage_key(self) -> String {
        match self {
            Self::Function => "fn".to_owned(),
            Self::Chord(chord) => {
                let mut parts = Vec::new();
                if chord.modifiers.contains(Modifiers::CONTROL) {
                    parts.push("control");
                }
                if chord.modifiers.contains(Modifiers::ALT) {
                    parts.push("alt");
                }
                if chord.modifiers.contains(Modifiers::SHIFT) {
                    parts.push("shift");
                }
                if chord.modifiers.contains(Modifiers::SUPER) {
                    parts.push("super");
                }
                parts.push(key_name(chord.key));
                parts.join("+")
            }
        }
    }

    pub fn parse_storage(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("fn") || value.eq_ignore_ascii_case("globe") {
            return Some(Self::Function);
        }
        let mut modifiers = Modifiers::NONE;
        let mut key = None;
        for part in value
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            if let Some(modifier) = parse_modifier(part) {
                if key.is_some() || modifiers.contains(modifier) {
                    return None;
                }
                modifiers |= modifier;
                continue;
            }
            if key.is_some() {
                return None;
            }
            key = Some(parse_key_name(part)?);
        }
        let key = key?;
        if modifiers.is_empty() {
            return None;
        }
        Some(Self::Chord(KeyChord::new(modifiers, key)))
    }

    /// Human-readable label matching the legacy shortcut picker.
    pub fn label(self) -> String {
        match self {
            Self::Function => "Fn".to_owned(),
            Self::Chord(chord) => format!(
                "{} {}",
                modifiers_label(chord.modifiers),
                key_label(chord.key)
            ),
        }
    }

    /// Storage-safe label for compact UI captions (uses "Fn" and symbolic
    /// modifier names matching the legacy dashboard).
    pub fn display_label(self) -> String {
        self.label()
    }
}

/// Persisted shortcut configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutConfig {
    pub gesture: TriggerMode,
    pub primary: ShortcutBinding,
    pub toggle: ShortcutBinding,
    pub replay: ShortcutBinding,
}

impl Default for ShortcutConfig {
    fn default() -> Self {
        Self {
            gesture: TriggerMode::Hold,
            primary: ShortcutBinding::Function,
            toggle: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL.union(Modifiers::SHIFT),
                KeyCode::Enter,
            )),
            replay: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL.union(Modifiers::SHIFT),
                KeyCode::V,
            )),
        }
    }
}

impl ShortcutConfig {
    pub const fn default_config() -> Self {
        Self {
            gesture: TriggerMode::Hold,
            primary: ShortcutBinding::Function,
            toggle: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL.union(Modifiers::SHIFT),
                KeyCode::Enter,
            )),
            replay: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL.union(Modifiers::SHIFT),
                KeyCode::V,
            )),
        }
    }

    pub fn binding(&self, action: ShortcutAction) -> ShortcutBinding {
        match action {
            ShortcutAction::Primary => self.primary,
            ShortcutAction::Toggle => self.toggle,
            ShortcutAction::Replay => self.replay,
        }
    }

    pub fn set_binding(&mut self, action: ShortcutAction, binding: ShortcutBinding) {
        match action {
            ShortcutAction::Primary => self.primary = binding,
            ShortcutAction::Toggle => self.toggle = binding,
            ShortcutAction::Replay => self.replay = binding,
        }
    }

    /// Validate all bindings (validity and uniqueness) before touching native
    /// registrations.
    pub fn validate(&self) -> Result<(), ShortcutConfigError> {
        if !self.primary.is_valid() {
            return Err(ShortcutConfigError::InvalidBinding(ShortcutAction::Primary));
        }
        for action in [ShortcutAction::Toggle, ShortcutAction::Replay] {
            let binding = self.binding(action);
            if binding == ShortcutBinding::Function || !binding.is_valid() {
                return Err(ShortcutConfigError::InvalidBinding(action));
            }
        }
        for (index, first) in ShortcutAction::ALL.iter().enumerate() {
            for second in &ShortcutAction::ALL[index + 1..] {
                if same_binding(self.binding(*first), self.binding(*second)) {
                    return Err(ShortcutConfigError::Duplicate {
                        first: *first,
                        second: *second,
                    });
                }
            }
        }
        Ok(())
    }

    pub fn spec(&self, action: ShortcutAction) -> Option<ShortcutSpec> {
        let binding = self.binding(action);
        let chord = match action {
            ShortcutAction::Primary => match binding {
                ShortcutBinding::Function => return None,
                ShortcutBinding::Chord(chord) => chord,
            },
            ShortcutAction::Toggle | ShortcutAction::Replay => binding.chord()?,
        };
        let mode = match action {
            ShortcutAction::Primary => ShortcutMode::PressAndRelease,
            ShortcutAction::Toggle => ShortcutMode::Toggle,
            ShortcutAction::Replay => ShortcutMode::Press,
        };
        Some(ShortcutSpec::new(action.platform_action(), chord, mode))
    }

    pub fn gesture_label(&self) -> &'static str {
        trigger_mode_label(self.gesture)
    }

    pub fn summary_gesture_label(&self) -> &'static str {
        match self.gesture {
            TriggerMode::Hold => "Hold",
            TriggerMode::Tap => "Tap",
            TriggerMode::DoubleTap => "Double-tap",
        }
    }
}

fn same_binding(first: ShortcutBinding, second: ShortcutBinding) -> bool {
    match (first, second) {
        (ShortcutBinding::Function, ShortcutBinding::Function) => true,
        (ShortcutBinding::Chord(a), ShortcutBinding::Chord(b)) => a == b,
        _ => false,
    }
}

pub const fn trigger_mode_label(mode: TriggerMode) -> &'static str {
    match mode {
        TriggerMode::Hold => "Hold",
        TriggerMode::Tap => "Tap",
        TriggerMode::DoubleTap => "Double-tap",
    }
}

pub fn parse_trigger_mode(value: &str) -> Option<TriggerMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "hold" => Some(TriggerMode::Hold),
        "tap" => Some(TriggerMode::Tap),
        "double-tap" | "double_tap" | "doubletap" => Some(TriggerMode::DoubleTap),
        _ => None,
    }
}

pub const fn trigger_mode_storage(mode: TriggerMode) -> &'static str {
    match mode {
        TriggerMode::Hold => "hold",
        TriggerMode::Tap => "tap",
        TriggerMode::DoubleTap => "double-tap",
    }
}

/// Validation and registration errors that always keep the previous active
/// configuration intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutConfigError {
    InvalidBinding(ShortcutAction),
    Duplicate {
        first: ShortcutAction,
        second: ShortcutAction,
    },
    SystemConflict {
        action: ShortcutAction,
        chord: KeyChord,
    },
    Unavailable(Unavailable),
}

impl ShortcutConfigError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidBinding(_) => {
                "Choose a modifier with the key, or use Fn / Globe for the primary shortcut."
            }
            Self::Duplicate { .. } => "Choose three different shortcuts.",
            Self::SystemConflict { .. } => "Shortcut unavailable. Choose another combination.",
            Self::Unavailable(_) => {
                "Global shortcuts are unavailable on this desktop. Use the app controls instead."
            }
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidBinding(_) => "shortcut_invalid_binding",
            Self::Duplicate { .. } => "shortcut_conflict",
            Self::SystemConflict { .. } => "shortcut_system_conflict",
            Self::Unavailable(_) => "shortcuts_unavailable",
        }
    }
}

impl std::fmt::Display for ShortcutConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ShortcutConfigError {}

/// Owns a [`ShortcutManager`] plus the active configuration and applies
/// changes atomically across all three configurable actions.
pub struct ShortcutConfigController<B: ShortcutBackend> {
    manager: ShortcutManager<B>,
    config: ShortcutConfig,
    ids: [Option<ShortcutId>; 3],
}

impl<B: ShortcutBackend> ShortcutConfigController<B> {
    /// Create a controller and attempt to register `config`.
    ///
    /// If any native registration fails, all registrations attempted here are
    /// rolled back so no partial configuration becomes active. The config is
    /// retained so the user can correct it and try again.
    pub fn new(backend: B, config: ShortcutConfig) -> (Self, Result<(), ShortcutConfigError>) {
        let mut controller = Self {
            manager: ShortcutManager::new(backend),
            config,
            ids: [None; 3],
        };
        let result = controller.install_initial();
        if result.is_err() {
            controller.clear_registrations();
        }
        (controller, result)
    }

    pub fn config(&self) -> &ShortcutConfig {
        &self.config
    }

    pub fn is_ready(&self) -> bool {
        ShortcutAction::ALL
            .iter()
            .all(|action| self.config.spec(*action).is_none() || self.ids[action.index()].is_some())
    }

    pub fn manager(&self) -> &ShortcutManager<B> {
        &self.manager
    }

    /// Active native specification for `action`, or `None` for Fn / Globe and
    /// when registration is unavailable.
    pub fn active_spec(&self, action: ShortcutAction) -> Option<ShortcutSpec> {
        let id = self.ids[action.index()]?;
        self.manager.get(id).copied()
    }

    /// Replace the active configuration atomically.
    ///
    /// All bindings are validated before any native registration changes. New
    /// registrations are attempted first, then existing bindings are rebound as
    /// one batch, and only after every step succeeds are obsolete bindings
    /// removed. Any failure restores the previous active configuration.
    pub fn apply(&mut self, candidate: ShortcutConfig) -> Result<(), ShortcutConfigError> {
        candidate.validate()?;

        let desired: [Option<ShortcutSpec>; 3] =
            std::array::from_fn(|index| candidate.spec(ShortcutAction::ALL[index]));

        let mut new_ids: Vec<(usize, ShortcutId)> = Vec::new();
        for (index, action) in ShortcutAction::ALL.iter().copied().enumerate() {
            if self.ids[index].is_none()
                && let Some(spec) = desired[index]
            {
                match self.manager.register(spec) {
                    Ok(id) => new_ids.push((index, id)),
                    Err(error) => {
                        for (_, id) in new_ids.iter().rev().copied() {
                            let _ = self.manager.unregister(id);
                        }
                        return Err(map_shortcut_error(error, action, Some(spec.chord)));
                    }
                }
            }
        }

        let mut updates: Vec<(ShortcutId, ShortcutSpec)> = Vec::new();
        for (index, action) in ShortcutAction::ALL.iter().copied().enumerate() {
            let (Some(id), Some(spec)) = (self.ids[index], desired[index]) else {
                continue;
            };
            if self.manager.get(id) != Some(&spec) {
                let _ = action;
                updates.push((id, spec));
            }
        }

        if !updates.is_empty()
            && let Err(error) = self.manager.rebind_batch(&updates)
        {
            for (_, id) in new_ids.iter().rev().copied() {
                let _ = self.manager.unregister(id);
            }
            return Err(map_batch_error(error, &updates));
        }

        // No step can fail after this point for the newly registered ids.
        for (index, id) in new_ids {
            self.ids[index] = Some(id);
        }

        // Remove registrations that are no longer needed (for example when the
        // primary action switches back to Fn / Globe).
        for (index, action) in ShortcutAction::ALL.iter().copied().enumerate() {
            if desired[index].is_none()
                && let Some(id) = self.ids[index].take()
            {
                let _ = self.manager.unregister(id);
                let _ = action;
            }
        }

        self.config = candidate;
        Ok(())
    }

    fn install_initial(&mut self) -> Result<(), ShortcutConfigError> {
        self.config.validate()?;
        for action in ShortcutAction::ALL {
            let Some(spec) = self.config.spec(action) else {
                continue;
            };
            match self.manager.register(spec) {
                Ok(id) => self.ids[action.index()] = Some(id),
                Err(error) => {
                    return Err(map_shortcut_error(error, action, Some(spec.chord)));
                }
            }
        }
        Ok(())
    }

    fn clear_registrations(&mut self) {
        for id in self.ids.iter_mut() {
            if let Some(id) = id.take() {
                let _ = self.manager.unregister(id);
            }
        }
    }
}

fn map_shortcut_error(
    error: ShortcutError,
    action: ShortcutAction,
    chord: Option<KeyChord>,
) -> ShortcutConfigError {
    match error {
        ShortcutError::InvalidSpec => ShortcutConfigError::InvalidBinding(action),
        ShortcutError::Conflict {
            existing_action, ..
        } => {
            let other = action_from_platform(existing_action).unwrap_or(ShortcutAction::Primary);
            let first = if other == action {
                ShortcutAction::Toggle
            } else {
                other
            };
            ShortcutConfigError::Duplicate {
                first,
                second: action,
            }
        }
        ShortcutError::SystemConflict { chord } => {
            ShortcutConfigError::SystemConflict { action, chord }
        }
        ShortcutError::Unavailable(reason) => ShortcutConfigError::Unavailable(reason),
        ShortcutError::NotFound(_) => ShortcutConfigError::SystemConflict {
            action,
            chord: chord.unwrap_or(KeyChord::new(Modifiers::NONE, KeyCode::Escape)),
        },
    }
}

fn map_batch_error(
    error: ShortcutError,
    updates: &[(ShortcutId, ShortcutSpec)],
) -> ShortcutConfigError {
    match error {
        ShortcutError::SystemConflict { chord } => {
            let action = updates
                .iter()
                .find(|(_, spec)| spec.chord == chord)
                .and_then(|(_, spec)| action_from_platform(spec.action))
                .unwrap_or(ShortcutAction::Primary);
            ShortcutConfigError::SystemConflict { action, chord }
        }
        ShortcutError::Unavailable(reason) => ShortcutConfigError::Unavailable(reason),
        other => {
            let action = updates
                .first()
                .and_then(|(_, spec)| action_from_platform(spec.action))
                .unwrap_or(ShortcutAction::Primary);
            let chord = updates.first().map(|(_, spec)| spec.chord);
            map_shortcut_error(other, action, chord)
        }
    }
}

fn action_from_platform(action: Shortcut) -> Option<ShortcutAction> {
    match action {
        Shortcut::HoldToTalk => Some(ShortcutAction::Primary),
        Shortcut::ToggleRecording => Some(ShortcutAction::Toggle),
        Shortcut::Replay => Some(ShortcutAction::Replay),
        Shortcut::Cancel => None,
    }
}

pub const fn key_name(key: KeyCode) -> &'static str {
    match key {
        KeyCode::A => "a",
        KeyCode::B => "b",
        KeyCode::C => "c",
        KeyCode::D => "d",
        KeyCode::E => "e",
        KeyCode::F => "f",
        KeyCode::G => "g",
        KeyCode::H => "h",
        KeyCode::I => "i",
        KeyCode::J => "j",
        KeyCode::K => "k",
        KeyCode::L => "l",
        KeyCode::M => "m",
        KeyCode::N => "n",
        KeyCode::O => "o",
        KeyCode::P => "p",
        KeyCode::Q => "q",
        KeyCode::R => "r",
        KeyCode::S => "s",
        KeyCode::T => "t",
        KeyCode::U => "u",
        KeyCode::V => "v",
        KeyCode::W => "w",
        KeyCode::X => "x",
        KeyCode::Y => "y",
        KeyCode::Z => "z",
        KeyCode::Digit0 => "0",
        KeyCode::Digit1 => "1",
        KeyCode::Digit2 => "2",
        KeyCode::Digit3 => "3",
        KeyCode::Digit4 => "4",
        KeyCode::Digit5 => "5",
        KeyCode::Digit6 => "6",
        KeyCode::Digit7 => "7",
        KeyCode::Digit8 => "8",
        KeyCode::Digit9 => "9",
        KeyCode::F1 => "f1",
        KeyCode::F2 => "f2",
        KeyCode::F3 => "f3",
        KeyCode::F4 => "f4",
        KeyCode::F5 => "f5",
        KeyCode::F6 => "f6",
        KeyCode::F7 => "f7",
        KeyCode::F8 => "f8",
        KeyCode::F9 => "f9",
        KeyCode::F10 => "f10",
        KeyCode::F11 => "f11",
        KeyCode::F12 => "f12",
        KeyCode::F13 => "f13",
        KeyCode::F14 => "f14",
        KeyCode::F15 => "f15",
        KeyCode::F16 => "f16",
        KeyCode::F17 => "f17",
        KeyCode::F18 => "f18",
        KeyCode::F19 => "f19",
        KeyCode::F20 => "f20",
        KeyCode::Space => "space",
        KeyCode::Enter => "enter",
        KeyCode::Escape => "escape",
        KeyCode::Tab => "tab",
        KeyCode::Backspace => "backspace",
        KeyCode::Delete => "delete",
        KeyCode::Insert => "insert",
        KeyCode::Home => "home",
        KeyCode::End => "end",
        KeyCode::PageUp => "page_up",
        KeyCode::PageDown => "page_down",
        KeyCode::ArrowUp => "arrow_up",
        KeyCode::ArrowDown => "arrow_down",
        KeyCode::ArrowLeft => "arrow_left",
        KeyCode::ArrowRight => "arrow_right",
        KeyCode::Minus => "minus",
        KeyCode::Equal => "equal",
        KeyCode::BracketLeft => "bracket_left",
        KeyCode::BracketRight => "bracket_right",
        KeyCode::Backslash => "backslash",
        KeyCode::Semicolon => "semicolon",
        KeyCode::Quote => "quote",
        KeyCode::Comma => "comma",
        KeyCode::Period => "period",
        KeyCode::Slash => "slash",
        KeyCode::Grave => "grave",
    }
}

pub fn parse_key_name(name: &str) -> Option<KeyCode> {
    let normalized = name.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "a" => Some(KeyCode::A),
        "b" => Some(KeyCode::B),
        "c" => Some(KeyCode::C),
        "d" => Some(KeyCode::D),
        "e" => Some(KeyCode::E),
        "f" => Some(KeyCode::F),
        "g" => Some(KeyCode::G),
        "h" => Some(KeyCode::H),
        "i" => Some(KeyCode::I),
        "j" => Some(KeyCode::J),
        "k" => Some(KeyCode::K),
        "l" => Some(KeyCode::L),
        "m" => Some(KeyCode::M),
        "n" => Some(KeyCode::N),
        "o" => Some(KeyCode::O),
        "p" => Some(KeyCode::P),
        "q" => Some(KeyCode::Q),
        "r" => Some(KeyCode::R),
        "s" => Some(KeyCode::S),
        "t" => Some(KeyCode::T),
        "u" => Some(KeyCode::U),
        "v" => Some(KeyCode::V),
        "w" => Some(KeyCode::W),
        "x" => Some(KeyCode::X),
        "y" => Some(KeyCode::Y),
        "z" => Some(KeyCode::Z),
        "0" => Some(KeyCode::Digit0),
        "1" => Some(KeyCode::Digit1),
        "2" => Some(KeyCode::Digit2),
        "3" => Some(KeyCode::Digit3),
        "4" => Some(KeyCode::Digit4),
        "5" => Some(KeyCode::Digit5),
        "6" => Some(KeyCode::Digit6),
        "7" => Some(KeyCode::Digit7),
        "8" => Some(KeyCode::Digit8),
        "9" => Some(KeyCode::Digit9),
        "f1" => Some(KeyCode::F1),
        "f2" => Some(KeyCode::F2),
        "f3" => Some(KeyCode::F3),
        "f4" => Some(KeyCode::F4),
        "f5" => Some(KeyCode::F5),
        "f6" => Some(KeyCode::F6),
        "f7" => Some(KeyCode::F7),
        "f8" => Some(KeyCode::F8),
        "f9" => Some(KeyCode::F9),
        "f10" => Some(KeyCode::F10),
        "f11" => Some(KeyCode::F11),
        "f12" => Some(KeyCode::F12),
        "f13" => Some(KeyCode::F13),
        "f14" => Some(KeyCode::F14),
        "f15" => Some(KeyCode::F15),
        "f16" => Some(KeyCode::F16),
        "f17" => Some(KeyCode::F17),
        "f18" => Some(KeyCode::F18),
        "f19" => Some(KeyCode::F19),
        "f20" => Some(KeyCode::F20),
        "space" | " " => Some(KeyCode::Space),
        "enter" | "return" => Some(KeyCode::Enter),
        "escape" | "esc" => Some(KeyCode::Escape),
        "tab" => Some(KeyCode::Tab),
        "backspace" => Some(KeyCode::Backspace),
        "delete" | "forward_delete" => Some(KeyCode::Delete),
        "insert" | "help" => Some(KeyCode::Insert),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "page_up" | "pageup" => Some(KeyCode::PageUp),
        "page_down" | "pagedown" => Some(KeyCode::PageDown),
        "arrow_up" | "up" => Some(KeyCode::ArrowUp),
        "arrow_down" | "down" => Some(KeyCode::ArrowDown),
        "arrow_left" | "left" => Some(KeyCode::ArrowLeft),
        "arrow_right" | "right" => Some(KeyCode::ArrowRight),
        "minus" => Some(KeyCode::Minus),
        "equal" => Some(KeyCode::Equal),
        "bracket_left" | "left_bracket" => Some(KeyCode::BracketLeft),
        "bracket_right" | "right_bracket" => Some(KeyCode::BracketRight),
        "backslash" => Some(KeyCode::Backslash),
        "semicolon" => Some(KeyCode::Semicolon),
        "quote" => Some(KeyCode::Quote),
        "comma" => Some(KeyCode::Comma),
        "period" => Some(KeyCode::Period),
        "slash" => Some(KeyCode::Slash),
        "grave" => Some(KeyCode::Grave),
        _ => None,
    }
}

fn parse_modifier(token: &str) -> Option<Modifiers> {
    match token.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" => Some(Modifiers::CONTROL),
        "alt" | "option" | "opt" => Some(Modifiers::ALT),
        "shift" => Some(Modifiers::SHIFT),
        "super" | "cmd" | "command" | "meta" => Some(Modifiers::SUPER),
        _ => None,
    }
}

/// Symbolic modifier label, for example `⌃ ⇧`.
pub fn modifiers_label(modifiers: Modifiers) -> String {
    let mut parts = Vec::new();
    if modifiers.contains(Modifiers::CONTROL) {
        parts.push("⌃");
    }
    if modifiers.contains(Modifiers::ALT) {
        parts.push("⌥");
    }
    if modifiers.contains(Modifiers::SHIFT) {
        parts.push("⇧");
    }
    if modifiers.contains(Modifiers::SUPER) {
        parts.push("⌘");
    }
    parts.join(" ")
}

/// Human-readable key label matching the legacy shortcut picker.
pub fn key_label(key: KeyCode) -> String {
    match key {
        KeyCode::Enter => "Return".to_owned(),
        KeyCode::Escape => "Esc".to_owned(),
        KeyCode::Space => "Space".to_owned(),
        KeyCode::PageUp => "Page Up".to_owned(),
        KeyCode::PageDown => "Page Down".to_owned(),
        KeyCode::ArrowUp => "Up".to_owned(),
        KeyCode::ArrowDown => "Down".to_owned(),
        KeyCode::ArrowLeft => "Left".to_owned(),
        KeyCode::ArrowRight => "Right".to_owned(),
        KeyCode::Minus => "-".to_owned(),
        KeyCode::Equal => "=".to_owned(),
        KeyCode::BracketLeft => "[".to_owned(),
        KeyCode::BracketRight => "]".to_owned(),
        KeyCode::Backslash => "\\".to_owned(),
        KeyCode::Semicolon => ";".to_owned(),
        KeyCode::Quote => "'".to_owned(),
        KeyCode::Comma => ",".to_owned(),
        KeyCode::Period => ".".to_owned(),
        KeyCode::Slash => "/".to_owned(),
        KeyCode::Grave => "`".to_owned(),
        other => {
            let raw = key_name(other);
            if let Some(digit) = raw.strip_prefix('f')
                && digit.chars().all(|ch| ch.is_ascii_digit())
                && !digit.is_empty()
            {
                format!("F{digit}")
            } else if raw.len() == 1 {
                raw.to_ascii_uppercase()
            } else {
                let mut chars = raw.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            }
        }
    }
}

/// Re-export for callers that need to inspect platform shortcut errors.
pub fn shortcut_error_fallback(error: ShortcutError) -> voxa_platform::Fallback {
    error.fallback()
}
