//! Reusable GPUI form controls built on the shared visual tokens.
//!
//! Each component is a plain builder implementing `RenderOnce`, so views can
//! compose them without inheriting page-specific state. Controls support
//! disabled, focused, invalid and busy states, use centralized theme tokens,
//! expose unique debug selectors for visual tests and keep keyboard activation
//! deterministic (Enter/Space activates on key down, matching the prototype's
//! existing focus-safe behavior). None of these widgets touch preferences,
//! playback, files or network services.

// Reusable library surface consumed incrementally by later dashboard views.
#![allow(dead_code)]

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState, resolve_name},
    theme::{StyledText, Theme},
};
use gpui::{
    App, ClickEvent, FocusHandle, KeyDownEvent, Keystroke, MouseButton, RenderOnce, SharedString,
    Window, div, prelude::*, px,
};
use std::rc::Rc;

type ClickListener = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type TextChangeListener = Rc<dyn Fn(&TextFieldState, &mut Window, &mut App)>;
type SelectListener = Rc<dyn Fn(&SelectOptionClick, &mut Window, &mut App)>;

fn selector(id: &SharedString) -> impl FnOnce() -> String + 'static {
    let id = id.clone();
    move || id.to_string()
}

fn caret(theme: Theme) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(1.))
        .h(px(theme.typography.body.line_height))
        .bg(theme.palette.border_focus)
}

/// Visual treatment of a [`Button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    #[default]
    Primary,
    Secondary,
    Destructive,
}

/// Text editing state for a single-line [`TextField`].
///
/// `Debug` output redacts the stored value because form fields can contain
/// private text.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TextFieldState {
    value: String,
    cursor: usize,
}

impl std::fmt::Debug for TextFieldState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TextFieldState")
            .field("value", &"<redacted>")
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl TextFieldState {
    /// Create state with the cursor at the end of `value`.
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.len();
        Self { value, cursor }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    /// Cursor byte offset in the UTF-8 value, always on a character boundary.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.cursor = self.value.len();
    }

    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
    }

    fn previous_boundary(&self, index: usize) -> usize {
        self.value[..index]
            .char_indices()
            .next_back()
            .map_or(0, |(offset, _)| offset)
    }

    fn next_boundary(&self, index: usize) -> usize {
        self.value[index..]
            .char_indices()
            .nth(1)
            .map_or(self.value.len(), |(offset, _)| index + offset)
    }

    fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.value.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// Apply a single-line text editing keystroke. Returns true when the
    /// keystroke was consumed by the field.
    pub fn apply_key(&mut self, keystroke: &Keystroke) -> bool {
        let modifiers = &keystroke.modifiers;
        if modifiers.platform || modifiers.control || modifiers.function {
            return false;
        }
        match keystroke.key.as_str() {
            "backspace" => {
                if self.cursor > 0 {
                    let previous = self.previous_boundary(self.cursor);
                    self.value.drain(previous..self.cursor);
                    self.cursor = previous;
                }
                true
            }
            "delete" => {
                if self.cursor < self.value.len() {
                    let next = self.next_boundary(self.cursor);
                    self.value.drain(self.cursor..next);
                }
                true
            }
            "left" => {
                self.cursor = self.previous_boundary(self.cursor);
                true
            }
            "right" => {
                self.cursor = self.next_boundary(self.cursor);
                true
            }
            "home" => {
                self.cursor = 0;
                true
            }
            "end" => {
                self.cursor = self.value.len();
                true
            }
            "space" => {
                if let Some(character) = keystroke.key_char.as_deref() {
                    self.insert(character);
                } else {
                    self.insert(" ");
                }
                true
            }
            _ => {
                let Some(character) = keystroke.key_char.as_deref() else {
                    return false;
                };
                if character.chars().any(char::is_control) {
                    return false;
                }
                self.insert(character);
                true
            }
        }
    }
}

/// Reusable action button with primary, secondary and destructive variants.
#[derive(gpui::IntoElement)]
pub struct Button {
    theme: Theme,
    id: SharedString,
    label: SharedString,
    accessible_name: Option<SharedString>,
    accessible_description: Option<SharedString>,
    variant: ButtonVariant,
    compact: bool,
    disabled: bool,
    busy: bool,
    busy_label: Option<SharedString>,
    focus: FocusHandle,
    on_click: Option<ClickListener>,
}

impl Button {
    pub fn new(
        theme: Theme,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        focus: FocusHandle,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            label: label.into(),
            accessible_name: None,
            accessible_description: None,
            variant: ButtonVariant::Primary,
            compact: false,
            disabled: false,
            busy: false,
            busy_label: None,
            focus,
            on_click: None,
        }
    }

    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessible_name = Some(name.into());
        self
    }

    pub fn accessible_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessible_description = Some(description.into());
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn busy_label(mut self, label: impl Into<SharedString>) -> Self {
        self.busy_label = Some(label.into());
        self
    }

    pub fn on_click(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(listener));
        self
    }

    pub fn accessibility(&self) -> AccessibilityNode {
        let inactive = self.disabled || self.busy;
        let visible_label = if self.busy {
            self.busy_label
                .clone()
                .unwrap_or_else(|| SharedString::new_static("Working…"))
        } else {
            self.label.clone()
        };
        let name = resolve_name(
            self.accessible_name.as_ref(),
            Some(&visible_label),
            &self.id,
        );
        let mut node = AccessibilityNode::new(self.id.clone(), AccessibleRole::Button, name)
            .state(AccessibleState {
                focusable: !inactive,
                disabled: self.disabled,
                busy: self.busy,
                ..Default::default()
            })
            .tab_stop(!inactive);
        if let Some(description) = &self.accessible_description {
            node = node.description(description.clone());
        }
        node
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let inactive = self.disabled || self.busy;
        let (background, foreground, border, hover) = if self.disabled {
            (
                palette.canvas,
                palette.text_secondary,
                palette.border,
                palette.canvas,
            )
        } else {
            match self.variant {
                ButtonVariant::Primary => (
                    palette.accent,
                    palette.text_on_accent,
                    palette.accent,
                    palette.accent,
                ),
                ButtonVariant::Secondary => (
                    palette.surface,
                    palette.text_primary,
                    palette.border,
                    palette.surface_hover,
                ),
                ButtonVariant::Destructive => (
                    palette.surface,
                    palette.danger,
                    palette.danger,
                    palette.surface_hover,
                ),
            }
        };
        let label = if self.busy {
            self.busy_label
                .clone()
                .unwrap_or_else(|| SharedString::new_static("Working…"))
        } else {
            self.label.clone()
        };
        let focus = self.focus.clone().tab_stop(!inactive);
        let focus_for_click = focus.clone();
        let listener = self.on_click.clone();
        let keyboard_listener = listener.clone();
        let is_primary_accent = self.variant == ButtonVariant::Primary && !self.disabled;
        let focus_border = if is_primary_accent {
            palette.text_on_accent
        } else {
            palette.border_focus
        };
        let focus_shadows = if is_primary_accent {
            theme.focus_ring_on_accent_shadows()
        } else {
            theme.focus_ring_shadows()
        };
        let track_focus = focus.clone();
        let horizontal_padding = if self.compact {
            theme.spacing.sm
        } else {
            theme.spacing.md
        };
        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .when(!inactive, move |element| element.track_focus(&track_focus))
            .tab_stop(!inactive)
            .flex()
            .items_center()
            .justify_center()
            .when(!self.compact, |element| element.min_h(px(34.)))
            .px(px(horizontal_padding))
            .py(px(theme.spacing.xs))
            .rounded(px(theme.radii.control))
            .border_1()
            .border_color(if self.busy {
                palette.border_focus
            } else {
                border
            })
            .bg(background)
            .text_token(theme.typography.label)
            .text_color(foreground)
            .whitespace_nowrap()
            .when(self.disabled, |element| element.opacity(0.6))
            .when(self.busy, |element| element.opacity(0.8))
            .when(is_primary_accent, |element| {
                element.opacity(if self.busy { 0.8 } else { 1.0 })
            })
            .when(!inactive, |element| {
                element
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .focus(move |style| {
                        style
                            .border_color(focus_border)
                            .shadow(focus_shadows.clone())
                    })
                    .on_mouse_down(MouseButton::Left, move |_, window, _| {
                        focus_for_click.focus(window);
                    })
                    .on_click(move |event, window, cx| {
                        if matches!(event, ClickEvent::Mouse(_))
                            && let Some(listener) = &listener
                        {
                            listener(event, window, cx);
                        }
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if !event.is_held
                            && !key.modifiers.modified()
                            && matches!(key.key.as_str(), "space" | "enter")
                        {
                            cx.stop_propagation();
                            if let Some(listener) = &keyboard_listener {
                                listener(&ClickEvent::default(), window, cx);
                            }
                        }
                    })
            })
            .child(label)
    }
}

/// Reusable single-line text field with label, placeholder and busy state.
#[derive(gpui::IntoElement)]
pub struct TextField {
    theme: Theme,
    id: SharedString,
    label: Option<SharedString>,
    accessible_name: Option<SharedString>,
    accessible_description: Option<SharedString>,
    state: TextFieldState,
    placeholder: SharedString,
    focus: FocusHandle,
    disabled: bool,
    invalid: bool,
    busy: bool,
    busy_label: Option<SharedString>,
    on_change: Option<TextChangeListener>,
}

impl TextField {
    pub fn new(
        theme: Theme,
        id: impl Into<SharedString>,
        state: TextFieldState,
        focus: FocusHandle,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            label: None,
            accessible_name: None,
            accessible_description: None,
            state,
            placeholder: SharedString::default(),
            focus,
            disabled: false,
            invalid: false,
            busy: false,
            busy_label: None,
            on_change: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessible_name = Some(name.into());
        self
    }

    pub fn accessible_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessible_description = Some(description.into());
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn busy_label(mut self, label: impl Into<SharedString>) -> Self {
        self.busy_label = Some(label.into());
        self
    }

    pub fn on_change(
        mut self,
        listener: impl Fn(&TextFieldState, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(listener));
        self
    }

    pub fn accessibility(&self) -> AccessibilityNode {
        let inactive = self.disabled || self.busy;
        let fallback = if !self.placeholder.trim().is_empty() {
            &self.placeholder
        } else {
            &self.id
        };
        let name = resolve_name(self.accessible_name.as_ref(), self.label.as_ref(), fallback);
        let mut node = AccessibilityNode::new(self.id.clone(), AccessibleRole::TextField, name)
            .state(AccessibleState {
                focusable: !inactive,
                disabled: self.disabled,
                busy: self.busy,
                invalid: self.invalid,
                ..Default::default()
            })
            .tab_stop(!inactive);
        if let Some(description) = &self.accessible_description {
            node = node.description(description.clone());
        }
        node
    }
}

impl RenderOnce for TextField {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let inactive = self.disabled || self.busy;
        let focus = self.focus.clone().tab_stop(!inactive);
        let focused = focus.is_focused(window) && !inactive;
        let input_id = SharedString::from(format!("{}-input", self.id));
        let focus_for_click = focus.clone();
        let focus_for_track = focus.clone();
        let current_state = self.state.clone();
        let on_change = self.on_change.clone();
        let border = if self.invalid {
            palette.danger
        } else {
            palette.border
        };
        let value = self.state.value();
        let cursor = self.state.cursor().min(value.len());
        let before = value[..cursor].to_owned();
        let after = value[cursor..].to_owned();
        let label_color = if self.disabled {
            palette.text_secondary
        } else if self.invalid {
            palette.danger
        } else {
            palette.text_primary
        };
        let focus_shadows = theme.focus_ring_shadows();
        let input = div()
            .id(input_id.clone())
            .debug_selector(selector(&input_id))
            .when(!inactive, move |element| {
                element.track_focus(&focus_for_track)
            })
            .tab_stop(!inactive)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme.spacing.sm))
            .min_h(px(36.))
            .px(px(theme.spacing.sm))
            .py(px(theme.spacing.xs))
            .rounded(px(theme.radii.control))
            .border_1()
            .border_color(border)
            .bg(if self.disabled {
                palette.canvas
            } else {
                palette.surface
            })
            .when(self.invalid, |element| element.bg(palette.surface))
            .when(self.disabled, |element| element.opacity(0.65))
            .when(self.busy, |element| {
                element.border_color(palette.border_focus)
            })
            .when(!inactive, |element| {
                element
                    .cursor_text()
                    .focus(move |style| {
                        style
                            .border_color(if self.invalid {
                                palette.danger
                            } else {
                                palette.border_focus
                            })
                            .shadow(focus_shadows.clone())
                    })
                    .on_mouse_down(MouseButton::Left, move |_, window, _| {
                        focus_for_click.focus(window);
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        let mut next = current_state.clone();
                        let handled = next.apply_key(&event.keystroke);
                        if handled {
                            cx.stop_propagation();
                        }
                        if handled
                            && next != current_state
                            && let Some(listener) = &on_change
                        {
                            listener(&next, window, cx);
                        }
                    })
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .items_center()
                    .text_token(theme.typography.body)
                    .text_color(if self.disabled {
                        palette.text_secondary
                    } else {
                        palette.text_primary
                    })
                    .when(value.is_empty(), |content| {
                        content
                            .when(focused, |content| content.child(caret(theme)))
                            .when(!self.placeholder.is_empty(), |content| {
                                content.child(
                                    div()
                                        .text_color(palette.text_secondary)
                                        .child(self.placeholder.clone()),
                                )
                            })
                    })
                    .when(!value.is_empty(), |content| {
                        if focused {
                            content.child(before).child(caret(theme)).child(after)
                        } else {
                            content.child(value.to_owned())
                        }
                    }),
            )
            .when_some(self.busy_label, |element, busy_label| {
                element.child(
                    div()
                        .flex_none()
                        .text_token(theme.typography.caption)
                        .text_color(palette.text_secondary)
                        .child(busy_label),
                )
            });
        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .flex()
            .flex_col()
            .gap(px(theme.spacing.xs))
            .min_w(px(0.))
            .when_some(self.label, |field, label| {
                field.child(
                    div()
                        .text_token(theme.typography.label)
                        .text_color(label_color)
                        .child(label),
                )
            })
            .child(input)
    }
}

/// Reusable toggle row with a visible on/off state and busy/disabled support.
#[derive(gpui::IntoElement)]
pub struct Toggle {
    theme: Theme,
    id: SharedString,
    label: SharedString,
    accessible_name: Option<SharedString>,
    accessible_description: Option<SharedString>,
    checked: bool,
    focus: FocusHandle,
    disabled: bool,
    busy: bool,
    busy_label: Option<SharedString>,
    on_click: Option<ClickListener>,
}

impl Toggle {
    pub fn new(
        theme: Theme,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        checked: bool,
        focus: FocusHandle,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            label: label.into(),
            accessible_name: None,
            accessible_description: None,
            checked,
            focus,
            disabled: false,
            busy: false,
            busy_label: None,
            on_click: None,
        }
    }

    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessible_name = Some(name.into());
        self
    }

    pub fn accessible_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessible_description = Some(description.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn busy_label(mut self, label: impl Into<SharedString>) -> Self {
        self.busy_label = Some(label.into());
        self
    }

    pub fn on_click(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(listener));
        self
    }

    pub fn accessibility(&self) -> AccessibilityNode {
        let inactive = self.disabled || self.busy;
        let name = resolve_name(self.accessible_name.as_ref(), Some(&self.label), &self.id);
        let mut node = AccessibilityNode::new(self.id.clone(), AccessibleRole::Switch, name)
            .state(AccessibleState {
                focusable: !inactive,
                disabled: self.disabled,
                busy: self.busy,
                checked: Some(self.checked),
                ..Default::default()
            })
            .tab_stop(!inactive);
        if let Some(description) = &self.accessible_description {
            node = node.description(description.clone());
        }
        node
    }
}

impl RenderOnce for Toggle {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let inactive = self.disabled || self.busy;
        let focus = self.focus.clone().tab_stop(!inactive);
        let focus_for_click = focus.clone();
        let focus_for_track = focus.clone();
        let listener = self.on_click.clone();
        let keyboard_listener = listener.clone();
        let state_label = if self.busy {
            self.busy_label
                .clone()
                .unwrap_or_else(|| SharedString::new_static("Working…"))
        } else if self.checked {
            SharedString::new_static("On")
        } else {
            SharedString::new_static("Off")
        };
        let focus_shadows = theme.focus_ring_shadows();
        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .when(!inactive, move |element| {
                element.track_focus(&focus_for_track)
            })
            .tab_stop(!inactive)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme.spacing.md))
            .min_h(px(34.))
            .px(px(theme.spacing.sm))
            .py(px(theme.spacing.xs))
            .rounded(px(theme.radii.control))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .text_token(theme.typography.label)
            .text_color(if self.disabled {
                palette.text_secondary
            } else {
                palette.text_primary
            })
            .when(self.disabled, |element| element.opacity(0.6))
            .when(self.busy, |element| element.opacity(0.8))
            .when(!inactive, |element| {
                element
                    .cursor_pointer()
                    .hover(move |style| style.bg(palette.surface_hover))
                    .focus(move |style| {
                        style
                            .border_color(palette.border_focus)
                            .shadow(focus_shadows.clone())
                    })
                    .on_mouse_down(MouseButton::Left, move |_, window, _| {
                        focus_for_click.focus(window);
                    })
                    .on_click(move |event, window, cx| {
                        if matches!(event, ClickEvent::Mouse(_))
                            && let Some(listener) = &listener
                        {
                            listener(event, window, cx);
                        }
                    })
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        let key = &event.keystroke;
                        if !event.is_held
                            && !key.modifiers.modified()
                            && matches!(key.key.as_str(), "space" | "enter")
                        {
                            cx.stop_propagation();
                            if let Some(listener) = &keyboard_listener {
                                listener(&ClickEvent::default(), window, cx);
                            }
                        }
                    })
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.sm))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .w(px(30.))
                            .h(px(16.))
                            .p(px(2.))
                            .rounded(px(theme.radii.pill))
                            .bg(if self.checked && !self.disabled {
                                palette.accent
                            } else {
                                palette.border
                            })
                            .child(
                                div()
                                    .w(px(12.))
                                    .h(px(12.))
                                    .rounded(px(theme.radii.pill))
                                    .bg(if self.disabled {
                                        palette.canvas
                                    } else {
                                        palette.surface
                                    })
                                    .when(self.checked, |knob| knob.ml(px(14.))),
                            ),
                    )
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(if self.checked && !self.disabled {
                        palette.text_accent
                    } else {
                        palette.text_secondary
                    })
                    .child(state_label),
            )
    }
}

/// Emitted when an option row in a [`Select`] is activated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectOptionClick {
    pub index: usize,
}

/// Reusable dropdown selector. The parent owns the selected index and open
/// state; the component renders the trigger, options and keyboard behavior.
#[derive(gpui::IntoElement)]
pub struct Select {
    theme: Theme,
    id: SharedString,
    label: Option<SharedString>,
    accessible_name: Option<SharedString>,
    accessible_description: Option<SharedString>,
    placeholder: SharedString,
    options: Vec<SharedString>,
    selected: Option<usize>,
    expanded: bool,
    focus: FocusHandle,
    disabled: bool,
    invalid: bool,
    busy: bool,
    busy_label: Option<SharedString>,
    on_toggle: Option<ClickListener>,
    on_select: Option<SelectListener>,
}

impl Select {
    pub fn new(theme: Theme, id: impl Into<SharedString>, focus: FocusHandle) -> Self {
        Self {
            theme,
            id: id.into(),
            label: None,
            accessible_name: None,
            accessible_description: None,
            placeholder: SharedString::new_static("Select…"),
            options: Vec::new(),
            selected: None,
            expanded: false,
            focus,
            disabled: false,
            invalid: false,
            busy: false,
            busy_label: None,
            on_toggle: None,
            on_select: None,
        }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn accessible_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessible_name = Some(name.into());
        self
    }

    pub fn accessible_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessible_description = Some(description.into());
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn options(mut self, options: impl IntoIterator<Item = impl Into<SharedString>>) -> Self {
        self.options = options.into_iter().map(Into::into).collect();
        self
    }

    pub fn selected(mut self, selected: Option<usize>) -> Self {
        self.selected = selected;
        self
    }

    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = expanded;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    pub fn busy_label(mut self, label: impl Into<SharedString>) -> Self {
        self.busy_label = Some(label.into());
        self
    }

    pub fn on_toggle(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle = Some(Rc::new(listener));
        self
    }

    pub fn on_select(
        mut self,
        listener: impl Fn(&SelectOptionClick, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(listener));
        self
    }

    pub fn accessibility(&self) -> AccessibilityNode {
        let inactive = self.disabled || self.busy;
        let fallback = if !self.placeholder.trim().is_empty() {
            &self.placeholder
        } else {
            &self.id
        };
        let name = resolve_name(self.accessible_name.as_ref(), self.label.as_ref(), fallback);
        let mut node = AccessibilityNode::new(self.id.clone(), AccessibleRole::ComboBox, name)
            .state(AccessibleState {
                focusable: !inactive,
                disabled: self.disabled,
                busy: self.busy,
                invalid: self.invalid,
                expanded: Some(self.expanded && !inactive),
                ..Default::default()
            })
            .tab_stop(!inactive);
        if let Some(description) = &self.accessible_description {
            node = node.description(description.clone());
        }
        node
    }

    pub fn option_accessibility(&self) -> Vec<AccessibilityNode> {
        if !self.expanded || self.disabled || self.busy {
            return Vec::new();
        }
        self.options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                AccessibilityNode::new(
                    format!("{}-option-{index}", self.id),
                    AccessibleRole::Option,
                    option.clone(),
                )
                .state(AccessibleState {
                    selected: Some(self.selected == Some(index)),
                    ..Default::default()
                })
            })
            .collect()
    }
}

impl RenderOnce for Select {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let inactive = self.disabled || self.busy;
        let focus = self.focus.clone().tab_stop(!inactive);
        let focus_for_click = focus.clone();
        let focus_for_track = focus.clone();
        let on_toggle = self.on_toggle.clone();
        let keyboard_toggle = on_toggle.clone();
        let on_select = self.on_select.clone();
        let keyboard_select = on_select.clone();
        let selected_index = self.selected.filter(|index| *index < self.options.len());
        let selected_label = selected_index
            .map(|index| self.options[index].clone())
            .unwrap_or_else(|| self.placeholder.clone());
        let has_selection = selected_index.is_some();
        let label_color = if self.disabled {
            palette.text_secondary
        } else if self.invalid {
            palette.danger
        } else {
            palette.text_primary
        };
        let display_label = if self.busy {
            self.busy_label
                .clone()
                .unwrap_or_else(|| SharedString::new_static("Loading…"))
        } else {
            selected_label
        };
        let trigger_id = SharedString::from(format!("{}-trigger", self.id));
        let options = self.options.clone();
        let option_rows = if self.expanded && !inactive {
            options
                .into_iter()
                .enumerate()
                .map(|(index, option)| {
                    let option_id = SharedString::from(format!("{}-option-{index}", self.id));
                    let option_debug = option_id.clone();
                    let on_select = on_select.clone();
                    let is_selected = selected_index == Some(index);
                    div()
                        .id(option_id)
                        .debug_selector(selector(&option_debug))
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(theme.spacing.sm))
                        .py(px(theme.spacing.xs))
                        .rounded(px(theme.radii.control))
                        .text_token(theme.typography.small)
                        .text_color(if is_selected {
                            palette.text_accent
                        } else {
                            palette.text_primary
                        })
                        .bg(if is_selected {
                            palette.sidebar_selected
                        } else {
                            palette.surface
                        })
                        .cursor_pointer()
                        .hover(move |style| style.bg(palette.surface_hover))
                        .on_click(move |event, window, cx| {
                            if matches!(event, ClickEvent::Mouse(_))
                                && let Some(listener) = &on_select
                            {
                                listener(&SelectOptionClick { index }, window, cx);
                            }
                        })
                        .child(option)
                        .when(is_selected, |row| {
                            row.child(
                                div()
                                    .text_token(theme.typography.caption)
                                    .text_color(palette.text_accent)
                                    .child("✓"),
                            )
                        })
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let option_count = self.options.len();
        let next_index = match selected_index {
            Some(index) => (index + 1) % option_count.max(1),
            None => 0,
        };
        let previous_index = match selected_index {
            Some(0) | None => option_count.saturating_sub(1),
            Some(index) => index - 1,
        };
        let focus_shadows = theme.focus_ring_shadows();
        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .flex()
            .flex_col()
            .gap(px(theme.spacing.xs))
            .min_w(px(0.))
            .when_some(self.label, |select, label| {
                select.child(
                    div()
                        .text_token(theme.typography.label)
                        .text_color(label_color)
                        .child(label),
                )
            })
            .child(
                div()
                    .id(trigger_id.clone())
                    .debug_selector(selector(&trigger_id))
                    .when(!inactive, move |element| {
                        element.track_focus(&focus_for_track)
                    })
                    .tab_stop(!inactive)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme.spacing.sm))
                    .min_h(px(36.))
                    .px(px(theme.spacing.sm))
                    .py(px(theme.spacing.xs))
                    .rounded(px(theme.radii.control))
                    .border_1()
                    .border_color(if self.invalid {
                        palette.danger
                    } else if self.busy {
                        palette.border_focus
                    } else {
                        palette.border
                    })
                    .bg(if self.disabled {
                        palette.canvas
                    } else {
                        palette.surface
                    })
                    .text_token(theme.typography.body)
                    .text_color(if self.disabled || !has_selection {
                        palette.text_secondary
                    } else {
                        palette.text_primary
                    })
                    .when(self.disabled, |element| element.opacity(0.65))
                    .when(self.busy, |element| element.opacity(0.8))
                    .when(!inactive, |element| {
                        element
                            .cursor_pointer()
                            .hover(move |style| style.bg(palette.surface_hover))
                            .focus(move |style| {
                                style
                                    .border_color(if self.invalid {
                                        palette.danger
                                    } else {
                                        palette.border_focus
                                    })
                                    .shadow(focus_shadows.clone())
                            })
                            .on_mouse_down(MouseButton::Left, move |_, window, _| {
                                focus_for_click.focus(window);
                            })
                            .on_click(move |event, window, cx| {
                                if matches!(event, ClickEvent::Mouse(_))
                                    && let Some(listener) = &on_toggle
                                {
                                    listener(event, window, cx);
                                }
                            })
                            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                let key = &event.keystroke;
                                if event.is_held || key.modifiers.modified() {
                                    return;
                                }
                                match key.key.as_str() {
                                    "space" | "enter" => {
                                        cx.stop_propagation();
                                        if let Some(listener) = &keyboard_toggle {
                                            listener(&ClickEvent::default(), window, cx);
                                        }
                                    }
                                    "escape" if self.expanded => {
                                        cx.stop_propagation();
                                        if let Some(listener) = &keyboard_toggle {
                                            listener(&ClickEvent::default(), window, cx);
                                        }
                                    }
                                    "down" if self.expanded && option_count > 0 => {
                                        cx.stop_propagation();
                                        if let Some(listener) = &keyboard_select {
                                            listener(
                                                &SelectOptionClick { index: next_index },
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                    "up" if self.expanded && option_count > 0 => {
                                        cx.stop_propagation();
                                        if let Some(listener) = &keyboard_select {
                                            listener(
                                                &SelectOptionClick {
                                                    index: previous_index,
                                                },
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                    "home" if self.expanded && option_count > 0 => {
                                        cx.stop_propagation();
                                        if let Some(listener) = &keyboard_select {
                                            listener(&SelectOptionClick { index: 0 }, window, cx);
                                        }
                                    }
                                    "end" if self.expanded && option_count > 0 => {
                                        cx.stop_propagation();
                                        if let Some(listener) = &keyboard_select {
                                            listener(
                                                &SelectOptionClick {
                                                    index: option_count - 1,
                                                },
                                                window,
                                                cx,
                                            );
                                        }
                                    }
                                    _ => {}
                                }
                            })
                    })
                    .child(div().min_w(px(0.)).truncate().child(display_label))
                    .child(
                        div()
                            .flex_none()
                            .text_token(theme.typography.caption)
                            .text_color(palette.text_secondary)
                            .child(if self.expanded { "▴" } else { "▾" }),
                    ),
            )
            .when(!option_rows.is_empty(), |select| {
                select.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(theme.spacing.xxs))
                        .p(px(theme.spacing.xs))
                        .rounded(px(theme.radii.panel))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.surface)
                        .children(option_rows),
                )
            })
    }
}

/// Kind of inline validation feedback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationKind {
    Error,
    Warning,
    Hint,
}

/// Reusable validation message shown below or beside a form control.
#[derive(gpui::IntoElement)]
pub struct ValidationMessage {
    theme: Theme,
    id: SharedString,
    message: SharedString,
    kind: ValidationKind,
}

impl ValidationMessage {
    pub fn new(
        theme: Theme,
        id: impl Into<SharedString>,
        message: impl Into<SharedString>,
        kind: ValidationKind,
    ) -> Self {
        Self {
            theme,
            id: id.into(),
            message: message.into(),
            kind,
        }
    }

    pub fn error(
        theme: Theme,
        id: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self::new(theme, id, message, ValidationKind::Error)
    }

    pub fn warning(
        theme: Theme,
        id: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self::new(theme, id, message, ValidationKind::Warning)
    }

    pub fn hint(
        theme: Theme,
        id: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) -> Self {
        Self::new(theme, id, message, ValidationKind::Hint)
    }

    pub fn accessibility(&self) -> AccessibilityNode {
        let role = match self.kind {
            ValidationKind::Error | ValidationKind::Warning => AccessibleRole::Alert,
            ValidationKind::Hint => AccessibleRole::Status,
        };
        AccessibilityNode::new(self.id.clone(), role, self.message.clone())
    }
}

impl RenderOnce for ValidationMessage {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let color = match self.kind {
            ValidationKind::Error => theme.palette.danger,
            ValidationKind::Warning => theme.palette.warning,
            ValidationKind::Hint => theme.palette.text_secondary,
        };
        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .flex()
            .items_start()
            .gap(px(theme.spacing.xs))
            .text_token(theme.typography.small)
            .text_color(color)
            .whitespace_normal()
            .child(match self.kind {
                ValidationKind::Error => "✕",
                ValidationKind::Warning => "!",
                ValidationKind::Hint => "i",
            })
            .child(self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Keystroke;

    fn key(source: &str) -> Keystroke {
        Keystroke::parse(source).unwrap().with_simulated_ime()
    }

    #[test]
    fn text_field_state_edits_unicode_and_navigation_keys() {
        let mut state = TextFieldState::new("héllo");
        assert_eq!(state.cursor(), "héllo".len());
        assert!(state.apply_key(&key("backspace")));
        assert_eq!(state.value(), "héll");
        assert!(state.apply_key(&key("home")));
        assert_eq!(state.cursor(), 0);
        assert!(state.apply_key(&key("right")));
        assert_eq!(state.cursor(), 1);
        assert!(state.apply_key(&key("delete")));
        assert_eq!(state.value(), "hll");
        assert!(state.apply_key(&key("a")));
        assert_eq!(state.value(), "hall");
        assert!(state.apply_key(&key("space")));
        assert_eq!(state.value(), "ha ll");
        assert!(state.apply_key(&key("end")));
        assert!(state.apply_key(&key("é")));
        assert_eq!(state.value(), "ha llé");
        assert!(!state.apply_key(&Keystroke::parse("cmd-a").unwrap()));
        assert!(!state.apply_key(&key("escape")));
        let debug = format!("{state:?}");
        assert!(!debug.contains("ha llé"));
        assert!(debug.contains("redacted"));
        state.set_value("reset");
        assert_eq!(state.value(), "reset");
        assert_eq!(state.cursor(), 5);
        state.clear();
        assert!(state.value().is_empty());
        assert_eq!(state.cursor(), 0);
    }

    #[test]
    fn text_field_rejects_control_characters_and_handles_empty_backspace() {
        let mut state = TextFieldState::default();
        assert!(state.apply_key(&key("backspace")));
        assert!(state.apply_key(&key("delete")));
        assert!(state.apply_key(&key("left")));
        assert!(state.apply_key(&key("right")));
        assert!(state.apply_key(&key("home")));
        assert!(state.apply_key(&key("end")));
        assert_eq!(state.value(), "");
        let newline = Keystroke {
            key: "enter".into(),
            key_char: Some("\n".into()),
            ..Keystroke::default()
        };
        assert!(!state.apply_key(&newline));
        assert!(!state.apply_key(&Keystroke::parse("tab").unwrap()));
        assert!(!state.apply_key(&Keystroke::parse("shift-tab").unwrap()));
        assert_eq!(state.value(), "");
    }

    #[gpui::test]
    fn controls_expose_accessible_names_roles_and_states(cx: &mut gpui::TestAppContext) {
        let theme = Theme::light();
        let (btn_node, busy_btn_node, field_node, toggle_node, select_node, msg_node) =
            cx.update(|cx| {
                let button = Button::new(theme, "save-btn", "Save", cx.focus_handle())
                    .accessible_description("Saves the current draft");
                let busy_button = Button::new(theme, "sync-btn", "Sync", cx.focus_handle())
                    .busy(true)
                    .busy_label("Syncing…");
                let field = TextField::new(
                    theme,
                    "secret-field",
                    TextFieldState::new("private user draft"),
                    cx.focus_handle(),
                )
                .label("Display name")
                .invalid(true);
                let toggle = Toggle::new(
                    theme,
                    "live-toggle",
                    "Live transcription",
                    true,
                    cx.focus_handle(),
                );
                let select = Select::new(theme, "model-select", cx.focus_handle())
                    .label("Speech model")
                    .options(["Parakeet English", "Whisper Base"])
                    .selected(Some(0))
                    .expanded(true);
                let select_options = select.option_accessibility();
                let msg = ValidationMessage::error(theme, "err-msg", "Enter a valid address.");
                (
                    button.accessibility(),
                    busy_button.accessibility(),
                    field.accessibility(),
                    toggle.accessibility(),
                    (select.accessibility(), select_options),
                    msg.accessibility(),
                )
            });

        let (select_node, select_options) = select_node;

        assert_eq!(btn_node.role, AccessibleRole::Button);
        assert_eq!(btn_node.name, "Save");
        assert_eq!(
            btn_node.description.as_ref().map(SharedString::as_ref),
            Some("Saves the current draft")
        );
        assert!(btn_node.tab_stop && btn_node.state.focusable);

        assert_eq!(busy_btn_node.name, "Syncing…");
        assert!(busy_btn_node.state.busy);
        assert!(!busy_btn_node.tab_stop && !busy_btn_node.state.focusable);

        assert_eq!(field_node.role, AccessibleRole::TextField);
        assert_eq!(field_node.name, "Display name");
        assert!(!field_node.name.contains("private user draft"));
        assert!(field_node.state.invalid && field_node.tab_stop);

        assert_eq!(toggle_node.role, AccessibleRole::Switch);
        assert_eq!(toggle_node.state.checked, Some(true));

        assert_eq!(select_node.role, AccessibleRole::ComboBox);
        assert_eq!(select_node.state.expanded, Some(true));
        assert_eq!(select_options.len(), 2);
        assert_eq!(select_options[0].role, AccessibleRole::Option);
        assert_eq!(select_options[0].state.selected, Some(true));
        assert_eq!(select_options[1].state.selected, Some(false));

        assert_eq!(msg_node.role, AccessibleRole::Alert);
        assert_eq!(msg_node.name, "Enter a valid address.");
        assert!(!msg_node.tab_stop);
    }
}
