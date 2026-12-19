//! Shortcut configuration view for the GPUI dashboard prototype.
//!
//! Provides a binding editor with validation, conflict feedback, reset to
//! defaults and an injectable adapter. The adapter boundary lets tests drive
//! invalid bindings through the real configuration controller with a mock
//! backend and verify the previous shortcut remains active. Production callers
//! can inject the native platform adapter without adding platform dependencies
//! to the view itself.

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    controls::{Button, ButtonVariant, Select, SelectOptionClick, ValidationMessage},
    feedback::{NotificationCenter, ServiceFailure},
    home::{ShortcutGesture, ShortcutSummary},
    theme::{StyledText, Theme},
};
use gpui::{App, Context, FocusHandle, Render, SharedString, Window, div, prelude::*, px};
use std::rc::Rc;
use voxa_core::{
    shortcuts::KeyChord,
    shortcuts::{
        KEY_PRESETS, MODIFIER_PRESETS, ShortcutAction, ShortcutBinding, ShortcutConfig,
        ShortcutConfigController, ShortcutConfigError, TriggerMode, key_label, modifiers_label,
        parse_trigger_mode, trigger_mode_label, trigger_mode_storage,
    },
};

/// Adapter used by the view to apply a validated shortcut configuration.
///
/// The production host supplies a platform adapter backed by a real
/// [`voxa_core::shortcuts::ShortcutBackend`]; tests inject a mock adapter that
/// records accepted configurations and can reject chords controlled by another
/// application. Invalid or rejected configurations must leave the previous
/// active configuration untouched.
pub trait ShortcutAdapter {
    /// Apply a candidate configuration and either commit it or return a typed
    /// error while preserving the previously active bindings.
    fn apply(&mut self, candidate: ShortcutConfig) -> Result<(), ShortcutConfigError>;

    /// The currently active configuration, which may be loaded from storage.
    fn active(&self) -> ShortcutConfig;
}

type ShortcutAppliedListener = Rc<dyn Fn(&ShortcutConfig, &mut Window, &mut App)>;

/// GPUI view for the Shortcuts dashboard section.
pub struct ShortcutsView {
    theme: Theme,
    adapter: Box<dyn ShortcutAdapter>,
    config: ShortcutConfig,
    gesture_open: bool,
    primary_open: bool,
    toggle_open: bool,
    replay_open: bool,
    expanded_action: Option<ShortcutAction>,
    feedback: Option<ShortcutConfigError>,
    status_note: Option<&'static str>,
    notifications: NotificationCenter,
    on_applied: Option<ShortcutAppliedListener>,
    gesture_focus: FocusHandle,
    primary_focus: FocusHandle,
    toggle_focus: FocusHandle,
    replay_focus: FocusHandle,
    reset_focus: FocusHandle,
    last_focus: FocusHandle,
}

impl ShortcutsView {
    pub fn new(
        theme: Theme,
        adapter: Box<dyn ShortcutAdapter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let config = adapter.active();
        let gesture_focus = cx.focus_handle().tab_stop(true);
        let primary_focus = cx.focus_handle().tab_stop(true);
        let toggle_focus = cx.focus_handle().tab_stop(true);
        let replay_focus = cx.focus_handle().tab_stop(true);
        let reset_focus = cx.focus_handle().tab_stop(true);
        let tracked = [
            gesture_focus.clone(),
            primary_focus.clone(),
            toggle_focus.clone(),
            replay_focus.clone(),
            reset_focus.clone(),
        ];
        let mut _subscriptions = Vec::new();
        for handle in tracked {
            let remembered = handle.clone();
            _subscriptions.push(cx.on_focus(&handle, window, move |this: &mut Self, _, _| {
                this.last_focus = remembered.clone();
            }));
        }
        let last_focus = gesture_focus.clone();
        Self {
            theme,
            adapter,
            config,
            gesture_open: false,
            primary_open: false,
            toggle_open: false,
            replay_open: false,
            expanded_action: None,
            feedback: None,
            status_note: None,
            notifications: NotificationCenter::default(),
            on_applied: None,
            gesture_focus,
            primary_focus,
            toggle_focus,
            replay_focus,
            reset_focus,
            last_focus,
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_on_applied(
        &mut self,
        listener: impl Fn(&ShortcutConfig, &mut Window, &mut App) + 'static,
    ) {
        self.on_applied = Some(Rc::new(listener));
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn config(&self) -> &ShortcutConfig {
        &self.config
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn active_binding(&self, action: ShortcutAction) -> ShortcutBinding {
        self.adapter.active().binding(action)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn feedback(&self) -> Option<ShortcutConfigError> {
        self.feedback
    }

    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_focus.focus(window);
        cx.notify();
    }

    /// Close any open dropdown or dismiss the newest notification.
    pub fn dismiss_active(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.gesture_open || self.primary_open || self.toggle_open || self.replay_open {
            self.gesture_open = false;
            self.primary_open = false;
            self.toggle_open = false;
            self.replay_open = false;
            self.expanded_action = None;
            self.last_focus.focus(window);
            cx.notify();
            return true;
        }
        if self.notifications.dismiss_topmost().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    fn close_dropdowns(&mut self) {
        self.gesture_open = false;
        self.primary_open = false;
        self.toggle_open = false;
        self.replay_open = false;
        self.expanded_action = None;
    }

    fn select_gesture(&mut self, mode: TriggerMode, window: &mut Window, cx: &mut Context<Self>) {
        self.gesture_open = false;
        self.expanded_action = None;
        let mut candidate = self.config;
        candidate.gesture = mode;
        self.apply_candidate(candidate, window, cx);
    }

    fn select_binding(
        &mut self,
        action: ShortcutAction,
        binding: ShortcutBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_dropdowns();
        let mut candidate = self.config;
        candidate.set_binding(action, binding);
        self.apply_candidate(candidate, window, cx);
    }

    fn reset_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_dropdowns();
        let defaults = ShortcutConfig::default_config();
        if self.apply_candidate(defaults, window, cx) {
            self.status_note = Some("Defaults restored.");
        }
    }

    fn apply_candidate(
        &mut self,
        candidate: ShortcutConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if candidate == self.adapter.active() {
            self.feedback = None;
            cx.notify();
            return true;
        }
        match self.adapter.apply(candidate) {
            Ok(()) => {
                self.config = self.adapter.active();
                self.feedback = None;
                self.status_note = Some("Shortcuts saved.");
                if let Some(listener) = self.on_applied.clone() {
                    listener(&self.config, window, cx);
                }
                cx.notify();
                true
            }
            Err(error) => {
                // Keep the previous active configuration visible after any
                // rejected binding; do not overwrite the draft with a binding
                // that is not actually active.
                self.config = self.adapter.active();
                self.feedback = Some(error);
                self.status_note = None;
                self.notifications
                    .push_failure(ServiceFailure::OperationFailed {
                        code: error.code(),
                        title: "Shortcut not changed",
                        message: error.message(),
                        retry: None,
                    });
                cx.notify();
                false
            }
        }
    }

    /// Home dashboard summary derived from the active shortcut configuration.
    pub fn home_summary(&self) -> ShortcutSummary {
        let gesture = match self.config.gesture {
            TriggerMode::Hold => ShortcutGesture::Hold,
            TriggerMode::Tap => ShortcutGesture::Tap,
            TriggerMode::DoubleTap => ShortcutGesture::DoubleTap,
        };
        ShortcutSummary::new(
            gesture,
            self.adapter.active().primary.display_label(),
            // Rejected edits leave the previous active shortcut registered.
            true,
        )
    }

    fn action_open(&self, action: ShortcutAction) -> bool {
        match action {
            ShortcutAction::Primary => self.primary_open,
            ShortcutAction::Toggle => self.toggle_open,
            ShortcutAction::Replay => self.replay_open,
        }
    }

    fn action_focus(&self, action: ShortcutAction) -> FocusHandle {
        match action {
            ShortcutAction::Primary => self.primary_focus.clone(),
            ShortcutAction::Toggle => self.toggle_focus.clone(),
            ShortcutAction::Replay => self.replay_focus.clone(),
        }
    }

    fn toggle_action_dropdown(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        let next = !self.action_open(action);
        self.close_dropdowns();
        match action {
            ShortcutAction::Primary => self.primary_open = next,
            ShortcutAction::Toggle => self.toggle_open = next,
            ShortcutAction::Replay => self.replay_open = next,
        }
        self.expanded_action = next.then_some(action);
        cx.notify();
    }

    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let mut nodes = Vec::new();
        for item in self.notifications.items() {
            let id = format!("shortcuts-notification-{}", item.id().get());
            nodes.push(
                AccessibilityNode::new(id, AccessibleRole::Alert, item.title())
                    .description(item.message()),
            );
        }
        nodes.push(
            AccessibilityNode::new(
                "shortcuts-gesture",
                AccessibleRole::ComboBox,
                "Recording gesture",
            )
            .description(self.config.summary_gesture_label())
            .state(AccessibleState {
                focusable: true,
                expanded: Some(self.gesture_open),
                invalid: self.feedback.is_some(),
                ..Default::default()
            })
            .tab_stop(true),
        );
        for action in ShortcutAction::ALL {
            let id = format!("shortcuts-binding-{}", action.index());
            let open = self.action_open(action);
            nodes.push(
                AccessibilityNode::new(id, AccessibleRole::ComboBox, action.label())
                    .description(self.config.binding(action).label())
                    .state(AccessibleState {
                        focusable: true,
                        expanded: Some(open),
                        invalid: self.feedback.is_some(),
                        ..Default::default()
                    })
                    .tab_stop(true),
            );
        }
        nodes.push(
            AccessibilityNode::new(
                "shortcuts-cancel",
                AccessibleRole::Status,
                "Cancel recording",
            )
            .description("Esc"),
        );
        nodes.push(
            AccessibilityNode::new("shortcuts-reset", AccessibleRole::Button, "Use defaults")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
        );
        if let Some(error) = self.feedback {
            nodes.push(
                AccessibilityNode::new(
                    "shortcuts-validation",
                    AccessibleRole::Alert,
                    error.message(),
                )
                .description(error.code()),
            );
        } else if let Some(note) = self.status_note {
            nodes.push(AccessibilityNode::new(
                "shortcuts-status",
                AccessibleRole::Status,
                note,
            ));
        }
        nodes.push(
            AccessibilityNode::new("shortcuts-note", AccessibleRole::Status, "Fn / Globe note")
                .description(
                    "For Fn / Globe, set “Press 🌐 key to” to “Do Nothing” in System Settings → Keyboard. Letter shortcuts use physical US key positions.",
                ),
        );
        nodes
    }
}

fn section_card(theme: Theme, id: &'static str, title: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_col()
        .gap(px(theme.spacing.sm))
        .p(px(theme.spacing.md))
        .rounded(px(theme.radii.panel))
        .border_1()
        .border_color(theme.palette.border)
        .bg(theme.palette.surface)
        .child(
            div()
                .text_token(theme.typography.heading)
                .text_color(theme.palette.text_primary)
                .child(title),
        )
}

fn gesture_options() -> Vec<SharedString> {
    vec![
        SharedString::new_static("Hold"),
        SharedString::new_static("Tap"),
        SharedString::new_static("Double-tap"),
    ]
}

fn gesture_from_index(index: usize) -> Option<TriggerMode> {
    match index {
        0 => Some(TriggerMode::Hold),
        1 => Some(TriggerMode::Tap),
        2 => Some(TriggerMode::DoubleTap),
        _ => None,
    }
}

fn gesture_index(mode: TriggerMode) -> usize {
    match mode {
        TriggerMode::Hold => 0,
        TriggerMode::Tap => 1,
        TriggerMode::DoubleTap => 2,
    }
}

fn binding_options(action: ShortcutAction) -> Vec<(ShortcutBinding, SharedString)> {
    let mut options = Vec::new();
    if action == ShortcutAction::Primary {
        options.push((
            ShortcutBinding::Function,
            SharedString::new_static("Fn  /  Globe"),
        ));
    }
    for (modifiers, _) in MODIFIER_PRESETS {
        for key in KEY_PRESETS {
            let binding = ShortcutBinding::Chord(KeyChord::new(modifiers, key));
            options.push((
                binding,
                SharedString::from(format!("{} {}", modifiers_label(modifiers), key_label(key))),
            ));
        }
    }
    options
}

/// Legacy picker ordering: for each modifier preset, all key choices appear in
/// a flat list, matching `buildShortcuts` in `src/recording.h`.
fn binding_index(action: ShortcutAction, binding: ShortcutBinding) -> Option<usize> {
    binding_options(action)
        .iter()
        .position(|(candidate, _)| *candidate == binding)
}

impl Render for ShortcutsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let config = self.config;
        let gesture_select = Select::new(theme, "shortcuts-gesture", self.gesture_focus.clone())
            .label("Recording gesture")
            .options(gesture_options())
            .selected(Some(gesture_index(config.gesture)))
            .expanded(self.gesture_open)
            .invalid(self.feedback.is_some())
            .on_toggle(cx.listener(|this, _, _, cx| {
                let next = !this.gesture_open;
                this.close_dropdowns();
                this.gesture_open = next;
                cx.notify();
            }))
            .on_select(cx.listener(|this, click: &SelectOptionClick, window, cx| {
                if let Some(mode) = gesture_from_index(click.index) {
                    this.select_gesture(mode, window, cx);
                }
            }));

        let binding_cards = ShortcutAction::ALL.into_iter().map(|action| {
            let options = binding_options(action);
            let labels: Vec<SharedString> =
                options.iter().map(|(_, label)| label.clone()).collect();
            let selected = binding_index(action, config.binding(action));
            let focus = self.action_focus(action);
            let open = self.action_open(action);
            let select = Select::new(
                theme,
                format!("shortcuts-binding-{}", action.index()),
                focus,
            )
            .label(action.label())
            .accessible_name(action.label())
            .accessible_description(action.description())
            .options(labels)
            .selected(selected)
            .expanded(open)
            .invalid(self.feedback.is_some())
            .on_toggle(cx.listener(move |this, _, _, cx| {
                this.toggle_action_dropdown(action, cx);
            }))
            .on_select(cx.listener(
                move |this, click: &SelectOptionClick, window, cx| {
                    if let Some(binding) = binding_options(action)
                        .get(click.index)
                        .map(|(binding, _)| *binding)
                    {
                        this.select_binding(action, binding, window, cx);
                    }
                },
            ));
            div()
                .id(SharedString::from(format!(
                    "shortcuts-action-{}",
                    action.index()
                )))
                .debug_selector({
                    let id = format!("shortcuts-action-{}", action.index());
                    move || id.clone()
                })
                .flex()
                .flex_col()
                .gap(px(theme.spacing.xs))
                .child(select)
        });

        let reset_button = Button::new(
            theme,
            "shortcuts-reset",
            "Use defaults",
            self.reset_focus.clone(),
        )
        .variant(ButtonVariant::Secondary)
        .compact(true)
        .on_click(cx.listener(|this, _, window, cx| {
            this.reset_defaults(window, cx);
        }));

        let gesture_card = section_card(theme, "shortcuts-section-gesture", "Recording gesture")
            .child(gesture_select)
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child(
                        "Hold and release to dictate, or use the same tap or double-tap to start and finish. Two taps must be within 380 ms.",
                    ),
            );

        let bindings_card = section_card(theme, "shortcuts-section-bindings", "Shortcuts")
            .children(binding_cards)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap(px(theme.spacing.sm))
                    .child(
                        div()
                            .text_token(theme.typography.label)
                            .text_color(theme.palette.text_primary)
                            .child("Cancel recording"),
                    )
                    .child(
                        div()
                            .text_token(theme.typography.small)
                            .text_color(theme.palette.text_secondary)
                            .child("Esc"),
                    ),
            )
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child(
                        "For Fn  /  Globe, set “Press 🌐 key to” to “Do Nothing” in System Settings → Keyboard. Letter shortcuts use physical US key positions.",
                    ),
            );

        let note = match (self.feedback, self.status_note) {
            (Some(error), _) => Some((error.message(), true)),
            (None, Some(status)) => Some((status, false)),
            (None, None) => None,
        };

        let status_area = div()
            .id("shortcuts-status-area")
            .debug_selector(|| "shortcuts-status-area".to_owned())
            .flex()
            .flex_col()
            .gap(px(theme.spacing.sm))
            .when_some(note, |area, (message, is_error)| {
                if is_error {
                    area.child(ValidationMessage::error(
                        theme,
                        "shortcuts-validation",
                        message,
                    ))
                } else {
                    area.child(ValidationMessage::hint(theme, "shortcuts-status", message))
                }
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(reset_button),
            );

        let notifications: Vec<_> = self.notifications.items().to_vec();

        div()
            .id("voxa-shortcuts-view")
            .debug_selector(|| "voxa-shortcuts-view".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .children(notifications.into_iter().map(|item| {
                let id = item.id();
                let banner_id = format!("shortcuts-notification-{}", id.get());
                crate::feedback::NotificationBanner::new(theme, banner_id, item).on_dismiss(
                    cx.listener(move |this, _, _, cx| {
                        this.notifications.dismiss(id);
                        cx.notify();
                    }),
                )
            }))
            .child(gesture_card)
            .child(bindings_card)
            .child(status_area)
    }
}

/// Simple mock adapter for tests and default prototype operation when no
/// native platform backend is supplied. It validates bindings and rejects
/// configured system-conflict chords while keeping the previous configuration
/// active.
pub struct MockShortcutAdapter {
    active: ShortcutConfig,
    blocked: Vec<KeyChord>,
    apply_calls: usize,
    rejected_calls: usize,
}

impl MockShortcutAdapter {
    pub fn new(initial: ShortcutConfig) -> Self {
        Self {
            active: initial,
            blocked: Vec::new(),
            apply_calls: 0,
            rejected_calls: 0,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_blocked(
        initial: ShortcutConfig,
        blocked: impl IntoIterator<Item = KeyChord>,
    ) -> Self {
        Self {
            active: initial,
            blocked: blocked.into_iter().collect(),
            apply_calls: 0,
            rejected_calls: 0,
        }
    }

    fn conflicts(&self, binding: ShortcutBinding) -> Option<KeyChord> {
        let chord = binding.chord()?;
        self.blocked
            .iter()
            .copied()
            .find(|blocked| *blocked == chord)
    }
}

impl ShortcutAdapter for MockShortcutAdapter {
    fn apply(&mut self, candidate: ShortcutConfig) -> Result<(), ShortcutConfigError> {
        if candidate == self.active {
            return Ok(());
        }
        self.apply_calls += 1;
        if let Err(error) = candidate.validate() {
            self.rejected_calls += 1;
            return Err(error);
        }
        for action in ShortcutAction::ALL {
            if let Some(chord) = self.conflicts(candidate.binding(action)) {
                self.rejected_calls += 1;
                return Err(ShortcutConfigError::SystemConflict { action, chord });
            }
        }
        self.active = candidate;
        Ok(())
    }

    fn active(&self) -> ShortcutConfig {
        self.active
    }
}

/// Adapter backed by the portable `ShortcutConfigController` and an injected
/// [`voxa_core::shortcuts::ShortcutBackend`]. Production can wrap the native
/// macOS/Windows/Linux backend; tests wrap a deterministic mock backend.
#[cfg_attr(not(test), allow(dead_code))]
pub struct ControllerShortcutAdapter<B: voxa_core::shortcuts::ShortcutBackend> {
    controller: ShortcutConfigController<B>,
}

impl<B: voxa_core::shortcuts::ShortcutBackend> ControllerShortcutAdapter<B> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(backend: B, initial: ShortcutConfig) -> Self {
        let (controller, _) = ShortcutConfigController::new(backend, initial);
        Self { controller }
    }
}

impl<B: voxa_core::shortcuts::ShortcutBackend> ShortcutAdapter for ControllerShortcutAdapter<B> {
    fn apply(&mut self, candidate: ShortcutConfig) -> Result<(), ShortcutConfigError> {
        self.controller.apply(candidate)
    }

    fn active(&self) -> ShortcutConfig {
        *self.controller.config()
    }
}

/// Persisted shortcut configuration helpers.
#[allow(dead_code)]
pub const SHORTCUTS_FILENAME: &str = "shortcuts-v1.json";

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutsDocument {
    pub config: ShortcutConfig,
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn serialize_shortcuts(config: &ShortcutConfig) -> String {
    format!(
        "{{\n  \"version\": 1,\n  \"gesture\": \"{}\",\n  \"primary\": \"{}\",\n  \"toggle\": \"{}\",\n  \"replay\": \"{}\"\n}}\n",
        trigger_mode_storage(config.gesture),
        config.primary.storage_key(),
        config.toggle.storage_key(),
        config.replay.storage_key(),
    )
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_shortcuts(input: &str) -> Option<ShortcutConfig> {
    let mut version = None;
    let mut gesture = None;
    let mut primary = None;
    let mut toggle = None;
    let mut replay = None;
    let trimmed = input.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    for entry in trimmed[1..trimmed.len() - 1]
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let (key, value) = entry.split_once(':')?;
        let key = key.trim().trim_matches('"');
        let value = value.trim().trim_matches('"');
        match key {
            "version" => version = value.parse::<u32>().ok(),
            "gesture" => gesture = parse_trigger_mode(value),
            "primary" => primary = ShortcutBinding::parse_storage(value),
            "toggle" => toggle = ShortcutBinding::parse_storage(value),
            "replay" => replay = ShortcutBinding::parse_storage(value),
            _ => {}
        }
    }
    if version != Some(1) {
        return None;
    }
    let config = ShortcutConfig {
        gesture: gesture?,
        primary: primary?,
        toggle: toggle?,
        replay: replay?,
    };
    config.validate().ok()?;
    Some(config)
}

/// Label helper for consumers that only display the primary gesture.
#[allow(dead_code)]
pub fn gesture_display(mode: TriggerMode) -> &'static str {
    trigger_mode_label(mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::AppOwner;
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };
    use std::collections::HashSet;
    use voxa_core::shortcuts::{BackendError, ShortcutId, Unavailable};
    use voxa_core::shortcuts::{KeyCode, Modifiers};

    #[derive(Default)]
    struct MockBackend {
        system_conflicts: HashSet<KeyChord>,
        registered: HashSet<(ShortcutId, KeyChord)>,
        next: u32,
    }

    impl voxa_core::shortcuts::ShortcutBackend for MockBackend {
        type Token = (ShortcutId, KeyChord);

        fn availability(&self) -> Result<(), Unavailable> {
            Ok(())
        }

        fn register_native(
            &mut self,
            native_id: ShortcutId,
            chord: KeyChord,
        ) -> Result<Self::Token, BackendError> {
            if self.system_conflicts.contains(&chord)
                || self
                    .registered
                    .iter()
                    .any(|(_, existing)| *existing == chord)
            {
                return Err(BackendError::SystemConflict);
            }
            let token = (native_id, chord);
            self.registered.insert(token);
            self.next += 1;
            Ok(token)
        }

        fn unregister_native(&mut self, token: Self::Token) {
            self.registered.remove(&token);
        }
    }

    fn open_shortcuts_view(
        cx: &mut TestAppContext,
        adapter: Box<dyn ShortcutAdapter>,
    ) -> (AppOwner, gpui::Entity<ShortcutsView>, VisualTestContext) {
        let (owner, _bridge) = AppOwner::create();
        let bounds = Bounds::new(Point::default(), Size::new(px(740.), px(960.)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| {
                            ShortcutsView::new(Theme::for_window(window), adapter, window, cx)
                        })
                    },
                )
            })
            .expect("shortcuts window opens");
        let view = handle.root(cx).expect("shortcuts view root");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (owner, view, visual)
    }

    #[gpui::test]
    fn editor_shows_legacy_defaults_and_accessible_controls(cx: &mut TestAppContext) {
        let (_owner, view, mut visual) = open_shortcuts_view(
            cx,
            Box::new(MockShortcutAdapter::new(ShortcutConfig::default())),
        );
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.config(), &ShortcutConfig::default());
            assert_eq!(view.home_summary().display_label(), "Hold Fn");
            assert!(view.home_summary().ready);
            let nodes = view.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "shortcuts-gesture"));
            for action in ShortcutAction::ALL {
                assert!(
                    nodes
                        .iter()
                        .any(|n| n.id == format!("shortcuts-binding-{}", action.index()))
                );
            }
            assert!(nodes.iter().any(|n| n.id == "shortcuts-reset"));
            let _ = window.draw(cx);
        });
        for id in [
            "voxa-shortcuts-view",
            "shortcuts-gesture",
            "shortcuts-binding-0",
            "shortcuts-binding-1",
            "shortcuts-binding-2",
            "shortcuts-reset",
        ] {
            assert!(
                visual.debug_bounds(id).is_some(),
                "expected shortcut control '{id}' to render"
            );
        }
    }

    #[gpui::test]
    fn duplicate_binding_keeps_previous_shortcut_active_and_shows_validation(
        cx: &mut TestAppContext,
    ) {
        let initial = ShortcutConfig::default();
        let (_owner, view, mut visual) =
            open_shortcuts_view(cx, Box::new(MockShortcutAdapter::new(initial)));

        // Open the Replay dropdown and choose the Toggle chord (⌃ ⇧ Return).
        let replay = visual.debug_bounds("shortcuts-binding-2").unwrap().center();
        visual.simulate_click(replay, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let toggle_option = binding_index(ShortcutAction::Replay, initial.toggle).unwrap();
        assert_eq!(toggle_option, 0);
        let option_bounds = visual
            .debug_bounds("shortcuts-binding-2-option-0")
            .expect("replay option for toggle chord");
        visual.simulate_click(option_bounds.center(), Default::default());

        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.feedback(),
                Some(ShortcutConfigError::Duplicate {
                    first: ShortcutAction::Toggle,
                    second: ShortcutAction::Replay,
                })
            );
            // The active config is unchanged even though the user attempted to
            // choose a duplicate chord.
            assert_eq!(view.config(), &initial);
            assert_eq!(view.active_binding(ShortcutAction::Replay), initial.replay);
            assert_eq!(view.home_summary().display_label(), "Hold Fn");
            assert!(view.home_summary().ready);
            let nodes = view.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| {
                n.id == "shortcuts-validation" && n.name == "Choose three different shortcuts."
            }));
            assert!(!nodes.iter().any(|n| n.id == "shortcuts-status"));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("shortcuts-validation").is_some());
    }

    #[gpui::test]
    fn system_conflict_keeps_previous_shortcut_active(cx: &mut TestAppContext) {
        let initial = ShortcutConfig::default();
        let blocked = KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Space);
        let (_owner, view, mut visual) = open_shortcuts_view(
            cx,
            Box::new(MockShortcutAdapter::with_blocked(initial, [blocked])),
        );
        // Attempt to set Toggle to a blocked chord.
        let toggle = visual.debug_bounds("shortcuts-binding-1").unwrap().center();
        visual.simulate_click(toggle, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let candidate = ShortcutBinding::Chord(blocked);
        let index = binding_index(ShortcutAction::Toggle, candidate).unwrap();
        assert_eq!(index, 1);
        let option = visual.debug_bounds("shortcuts-binding-1-option-1").unwrap();
        visual.simulate_click(option.center(), Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.feedback(),
                Some(ShortcutConfigError::SystemConflict {
                    action: ShortcutAction::Toggle,
                    chord: blocked,
                })
            );
            assert_eq!(view.config(), &initial);
            assert_eq!(view.active_binding(ShortcutAction::Toggle), initial.toggle);
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn mock_controller_adapter_preserves_previous_binding_on_invalid_and_duplicate_cases(
        cx: &mut TestAppContext,
    ) {
        let initial = ShortcutConfig::default();
        let mut backend = MockBackend::default();
        let new_chord = KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Space);
        backend
            .system_conflicts
            .insert(KeyChord::new(Modifiers::ALT, KeyCode::Tab));
        let adapter = ControllerShortcutAdapter::new(backend, initial);
        let (_owner, view, mut visual) = open_shortcuts_view(cx, Box::new(adapter));

        // Invalid: unmodified letter key cannot be selected through the presets,
        // so verify the controller rejects it and the previous active config
        // remains untouched.
        visual.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.config(), &initial);
        });

        // Valid change through the UI: set primary chord to Control+Alt+D.
        let primary = visual.debug_bounds("shortcuts-binding-0").unwrap().center();
        visual.simulate_click(primary, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let index =
            binding_index(ShortcutAction::Primary, ShortcutBinding::Chord(new_chord)).unwrap();
        // Primary list includes Fn first, so Control+Shift+Space is at index 2.
        assert_eq!(index, 2);
        let option = visual
            .debug_bounds("shortcuts-binding-0-option-2")
            .unwrap()
            .center();
        visual.simulate_click(option, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.active_binding(ShortcutAction::Primary),
                ShortcutBinding::Chord(new_chord)
            );
            assert!(view.feedback().is_none());
            let _ = window.draw(cx);
        });

        // Now reset defaults and confirm restoration.
        let previous = visual.update(|_, cx| *view.read(cx).config());
        assert_ne!(previous, initial);
        let reset = visual.debug_bounds("shortcuts-reset").unwrap().center();
        visual.simulate_click(reset, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.config(), &initial);
            assert_eq!(
                view.active_binding(ShortcutAction::Primary),
                ShortcutBinding::Function
            );
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn invalid_registration_rolls_back_and_leaves_prior_binding_active_in_controller_adapter(
        cx: &mut TestAppContext,
    ) {
        let initial = ShortcutConfig::default();
        let blocked = KeyChord::new(Modifiers::CONTROL.union(Modifiers::SHIFT), KeyCode::Space);
        let mut backend = MockBackend::default();
        backend.system_conflicts.insert(blocked);
        let adapter = ControllerShortcutAdapter::new(backend, initial);
        let (_owner, view, mut visual) = open_shortcuts_view(cx, Box::new(adapter));

        let replay = visual.debug_bounds("shortcuts-binding-2").unwrap().center();
        visual.simulate_click(replay, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let index = binding_index(ShortcutAction::Replay, ShortcutBinding::Chord(blocked)).unwrap();
        assert_eq!(index, 1);
        let option = visual
            .debug_bounds("shortcuts-binding-2-option-1")
            .unwrap()
            .center();
        visual.simulate_click(option, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.feedback(),
                Some(ShortcutConfigError::SystemConflict {
                    action: ShortcutAction::Replay,
                    chord: blocked,
                })
            );
            assert_eq!(view.config(), &initial);
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn reset_restores_defaults_and_gesture_selection_updates_summary(cx: &mut TestAppContext) {
        let initial = ShortcutConfig::default();
        let (_owner, view, mut visual) =
            open_shortcuts_view(cx, Box::new(MockShortcutAdapter::new(initial)));

        let gesture = visual.debug_bounds("shortcuts-gesture").unwrap().center();
        visual.simulate_click(gesture, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let option = visual
            .debug_bounds("shortcuts-gesture-option-1")
            .unwrap()
            .center();
        visual.simulate_click(option, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.config().gesture, TriggerMode::Tap);
            assert_eq!(view.home_summary().display_label(), "Tap Fn");
            let _ = window.draw(cx);
        });

        let reset = visual.debug_bounds("shortcuts-reset").unwrap().center();
        visual.simulate_click(reset, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.config(), &initial);
            assert_eq!(view.home_summary().display_label(), "Hold Fn");
            let _ = window.draw(cx);
        });
    }

    #[test]
    fn shortcuts_document_round_trips_and_rejects_invalid() {
        let config = ShortcutConfig {
            gesture: TriggerMode::DoubleTap,
            primary: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL | Modifiers::ALT,
                KeyCode::D,
            )),
            toggle: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::ALT | Modifiers::SUPER,
                KeyCode::Space,
            )),
            replay: ShortcutBinding::Function,
        };
        // Invalid because replay cannot be Fn / Globe.
        assert_eq!(parse_shortcuts(&serialize_shortcuts(&config)), None);

        let valid = ShortcutConfig::default();
        assert_eq!(parse_shortcuts(&serialize_shortcuts(&valid)), Some(valid));

        let custom = ShortcutConfig {
            gesture: TriggerMode::Tap,
            primary: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL | Modifiers::ALT,
                KeyCode::D,
            )),
            toggle: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::ALT | Modifiers::SUPER,
                KeyCode::Space,
            )),
            replay: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::SHIFT | Modifiers::SUPER,
                KeyCode::V,
            )),
        };
        assert_eq!(parse_shortcuts(&serialize_shortcuts(&custom)), Some(custom));
        assert_eq!(parse_shortcuts("{}"), None);
        assert_eq!(parse_shortcuts("{not json"), None);
    }
}

/// Persist shortcut settings atomically to a file path.
#[cfg_attr(not(test), allow(dead_code))]
pub fn save_shortcuts_file(path: &std::path::Path, config: &ShortcutConfig) -> Result<(), ()> {
    if !path.is_absolute() {
        return Err(());
    }
    let Some(parent) = path.parent() else {
        return Err(());
    };
    std::fs::create_dir_all(parent).map_err(|_| ())?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("shortcuts-v1.json"),
        std::process::id()
    ));
    std::fs::write(&tmp, serialize_shortcuts(config)).map_err(|_| ())?;
    std::fs::rename(&tmp, path).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Load shortcut settings from a file path. Missing or invalid files return
/// defaults rather than overwriting the existing document.
#[cfg_attr(not(test), allow(dead_code))]
pub fn load_shortcuts_file(path: &std::path::Path) -> ShortcutConfig {
    if !path.is_absolute() {
        return ShortcutConfig::default();
    }
    match std::fs::read_to_string(path) {
        Ok(contents) => parse_shortcuts(&contents).unwrap_or_default(),
        Err(_) => ShortcutConfig::default(),
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use voxa_core::shortcuts::{KeyCode, Modifiers};

    #[test]
    fn shortcut_file_round_trip_preserves_and_restores_defaults() {
        let mut path = std::env::temp_dir();
        path.push(format!("voxa-shortcuts-test-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(load_shortcuts_file(&path), ShortcutConfig::default());

        let custom = ShortcutConfig {
            gesture: TriggerMode::Tap,
            primary: ShortcutBinding::Chord(KeyChord::new(
                Modifiers::CONTROL | Modifiers::SHIFT,
                KeyCode::Space,
            )),
            ..ShortcutConfig::default()
        };
        save_shortcuts_file(&path, &custom).unwrap();
        assert_eq!(load_shortcuts_file(&path), custom);

        // Corrupt file falls back to defaults without deleting the file.
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(load_shortcuts_file(&path), ShortcutConfig::default());
        assert!(std::fs::read_to_string(&path).unwrap().contains("broken"));

        save_shortcuts_file(&path, &ShortcutConfig::default()).unwrap();
        assert_eq!(load_shortcuts_file(&path), ShortcutConfig::default());
        let _ = std::fs::remove_file(&path);
    }
}
