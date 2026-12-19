//! Recording preferences, microphone selection, permission status and a
//! level-only microphone test for the GPUI dashboard prototype.
//!
//! The input test never records to history, never produces a transcript and
//! makes no recognition or delivery call. It stops on navigation, Escape or
//! explicit stop, and resets its meter immediately.

#![allow(dead_code)]

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    controls::{Button, ButtonVariant, Select, SelectOptionClick, Toggle, ValidationMessage},
    feedback::{NotificationCenter, NotificationSeverity, ServiceFailure},
    theme::{StyledText, Theme},
};
use gpui::{App, Context, FocusHandle, Render, SharedString, Window, div, prelude::*, px};
use std::rc::Rc;

/// Microphone authorization shown in the Recording view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicrophonePermission {
    Granted,
    NotDetermined,
    Denied,
    Restricted,
    Unsupported,
}

impl MicrophonePermission {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Granted => "Allowed",
            Self::NotDetermined => "Not requested",
            Self::Denied => "Denied",
            Self::Restricted => "Restricted",
            Self::Unsupported => "Unavailable",
        }
    }

    pub const fn guidance(self) -> &'static str {
        match self {
            Self::Granted => {
                "Microphone access is granted. Input testing and dictation are available."
            }
            Self::NotDetermined => "Allow microphone access when you are ready to test or dictate.",
            Self::Denied => {
                "Allow Voxa under System Settings → Privacy & Security → Microphone, then test again."
            }
            Self::Restricted => "Microphone access is restricted by system policy.",
            Self::Unsupported => {
                "Recording is unavailable on this desktop. Import a local audio file instead."
            }
        }
    }

    pub const fn is_granted(self) -> bool {
        matches!(self, Self::Granted)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingDevice {
    pub id: String,
    pub name: String,
}

impl RecordingDevice {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingSelection {
    SystemDefault,
    Device(String),
}

impl RecordingSelection {
    pub fn is_system_default(&self) -> bool {
        matches!(self, Self::SystemDefault)
    }
    pub fn device_id(&self) -> Option<&str> {
        match self {
            Self::SystemDefault => None,
            Self::Device(id) => Some(id),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecordingPreferences {
    pub sounds: bool,
    pub live_transcription: bool,
}

/// Adapter boundary for passive enumeration, explicit selection, permission
/// status and level-only metering. Implementations must not append test input
/// to history or create transcripts.
pub trait RecordingAdapter {
    fn devices(&mut self) -> Result<Vec<RecordingDevice>, ServiceFailure>;
    fn selection(&self) -> RecordingSelection;
    fn select(&mut self, selection: RecordingSelection) -> Result<(), ServiceFailure>;
    fn permission(&self) -> MicrophonePermission;
    fn request_permission(&mut self) -> MicrophonePermission;
    fn start_test(&mut self) -> Result<(), ServiceFailure>;
    fn stop_test(&mut self);
    fn is_testing(&self) -> bool;
    fn level(&self) -> f32;
    fn history_entries(&self) -> usize;
    fn preferences(&self) -> RecordingPreferences;
    fn set_preferences(&mut self, preferences: RecordingPreferences);
}

#[derive(Clone, Debug, PartialEq)]
pub struct MockRecordingAdapter {
    devices: Vec<RecordingDevice>,
    selection: RecordingSelection,
    permission: MicrophonePermission,
    testing: bool,
    level: f32,
    history_entries: usize,
    preferences: RecordingPreferences,
    start_calls: usize,
    stop_calls: usize,
    permission_requests: usize,
    fail_enumeration: bool,
}

impl Default for MockRecordingAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl MockRecordingAdapter {
    pub fn new() -> Self {
        Self {
            devices: vec![
                RecordingDevice::new("builtin", "Built-in Microphone"),
                RecordingDevice::new("usb-mic", "Studio USB"),
            ],
            selection: RecordingSelection::SystemDefault,
            permission: MicrophonePermission::Granted,
            testing: false,
            level: 0.0,
            history_entries: 0,
            preferences: RecordingPreferences::default(),
            start_calls: 0,
            stop_calls: 0,
            permission_requests: 0,
            fail_enumeration: false,
        }
    }

    pub fn with_permission(mut self, permission: MicrophonePermission) -> Self {
        self.permission = permission;
        self
    }

    pub fn with_devices(mut self, devices: impl IntoIterator<Item = RecordingDevice>) -> Self {
        self.devices = devices.into_iter().collect();
        self
    }

    pub fn with_selection(mut self, selection: RecordingSelection) -> Self {
        self.selection = selection;
        self
    }

    pub fn with_level(mut self, level: f32) -> Self {
        self.level = level.clamp(0.0, 1.0);
        self
    }

    pub fn with_enumeration_failure(mut self, fail: bool) -> Self {
        self.fail_enumeration = fail;
        self
    }

    pub fn start_calls(&self) -> usize {
        self.start_calls
    }
    pub fn stop_calls(&self) -> usize {
        self.stop_calls
    }
    pub fn permission_requests(&self) -> usize {
        self.permission_requests
    }

    pub fn set_level(&mut self, level: f32) -> bool {
        if !self.testing {
            return false;
        }
        self.level = level.clamp(0.0, 1.0);
        true
    }

    fn selected_available(&self) -> bool {
        match &self.selection {
            RecordingSelection::SystemDefault => true,
            RecordingSelection::Device(id) => self.devices.iter().any(|d| d.id == *id),
        }
    }
}

impl RecordingAdapter for MockRecordingAdapter {
    fn devices(&mut self) -> Result<Vec<RecordingDevice>, ServiceFailure> {
        if self.fail_enumeration {
            return Err(ServiceFailure::OperationFailed {
                code: "microphone_enumeration_failed",
                title: "Microphones unavailable",
                message: "Voxa could not list input devices. Check the connection and try again.",
                retry: None,
            });
        }
        Ok(self.devices.clone())
    }

    fn selection(&self) -> RecordingSelection {
        self.selection.clone()
    }

    fn select(&mut self, selection: RecordingSelection) -> Result<(), ServiceFailure> {
        if self.testing {
            return Err(ServiceFailure::OperationFailed {
                code: "microphone_test_active",
                title: "Input test running",
                message: "Stop the input test before changing microphones.",
                retry: None,
            });
        }
        if let RecordingSelection::Device(id) = &selection
            && !self.devices.iter().any(|d| d.id == *id)
        {
            return Err(ServiceFailure::OperationFailed {
                code: "microphone_unavailable",
                title: "Selected microphone disconnected",
                message: "Reconnect the microphone or choose another input.",
                retry: None,
            });
        }
        self.selection = selection;
        Ok(())
    }

    fn permission(&self) -> MicrophonePermission {
        self.permission
    }

    fn request_permission(&mut self) -> MicrophonePermission {
        self.permission_requests += 1;
        if self.permission == MicrophonePermission::NotDetermined {
            self.permission = MicrophonePermission::Granted;
        }
        self.permission
    }

    fn start_test(&mut self) -> Result<(), ServiceFailure> {
        self.start_calls += 1;
        if !self.permission.is_granted() {
            return Err(ServiceFailure::OperationFailed {
                code: "microphone_permission_required",
                title: "Microphone access needed",
                message: self.permission.guidance(),
                retry: None,
            });
        }
        if !self.selected_available() {
            return Err(ServiceFailure::OperationFailed {
                code: "microphone_unavailable",
                title: "Selected microphone disconnected",
                message: "Reconnect the microphone or choose another input.",
                retry: None,
            });
        }
        self.testing = true;
        self.level = 0.0;
        Ok(())
    }

    fn stop_test(&mut self) {
        if self.testing {
            self.stop_calls += 1;
        }
        self.testing = false;
        self.level = 0.0;
    }

    fn is_testing(&self) -> bool {
        self.testing
    }
    fn level(&self) -> f32 {
        if self.testing { self.level } else { 0.0 }
    }
    fn history_entries(&self) -> usize {
        self.history_entries
    }
    fn preferences(&self) -> RecordingPreferences {
        self.preferences
    }
    fn set_preferences(&mut self, preferences: RecordingPreferences) {
        self.preferences = preferences;
    }
}

type RecordingPreferencesListener = Rc<dyn Fn(RecordingPreferences, &mut Window, &mut App)>;

pub struct RecordingView {
    theme: Theme,
    adapter: Box<dyn RecordingAdapter>,
    devices: Vec<RecordingDevice>,
    selection: RecordingSelection,
    permission: MicrophonePermission,
    preferences: RecordingPreferences,
    testing: bool,
    level: f32,
    device_open: bool,
    status_note: Option<&'static str>,
    notifications: NotificationCenter,
    on_preferences_change: Option<RecordingPreferencesListener>,
    device_focus: FocusHandle,
    refresh_focus: FocusHandle,
    permission_focus: FocusHandle,
    test_focus: FocusHandle,
    sounds_focus: FocusHandle,
    live_focus: FocusHandle,
    last_focus: FocusHandle,
}

impl RecordingView {
    pub fn new(
        theme: Theme,
        mut adapter: Box<dyn RecordingAdapter>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut notifications = NotificationCenter::default();
        let devices = match adapter.devices() {
            Ok(devices) => devices,
            Err(failure) => {
                notifications.push_failure(failure);
                Vec::new()
            }
        };
        let selection = adapter.selection();
        let permission = adapter.permission();
        let preferences = adapter.preferences();
        let device_focus = cx.focus_handle().tab_stop(true);
        let refresh_focus = cx.focus_handle().tab_stop(true);
        let permission_focus = cx.focus_handle().tab_stop(true);
        let test_focus = cx.focus_handle().tab_stop(true);
        let sounds_focus = cx.focus_handle().tab_stop(true);
        let live_focus = cx.focus_handle().tab_stop(true);
        let last_focus = device_focus.clone();
        let testing = adapter.is_testing();
        let level = adapter.level();
        Self {
            theme,
            adapter,
            devices,
            selection,
            permission,
            preferences,
            testing,
            level,
            device_open: false,
            status_note: None,
            notifications,
            on_preferences_change: None,
            device_focus,
            refresh_focus,
            permission_focus,
            test_focus,
            sounds_focus,
            live_focus,
            last_focus,
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_on_preferences_change(
        &mut self,
        listener: impl Fn(RecordingPreferences, &mut Window, &mut App) + 'static,
    ) {
        self.on_preferences_change = Some(Rc::new(listener));
    }

    pub fn selection(&self) -> &RecordingSelection {
        &self.selection
    }
    pub fn permission(&self) -> MicrophonePermission {
        self.permission
    }
    pub fn is_testing(&self) -> bool {
        self.testing
    }
    pub fn level(&self) -> f32 {
        self.level
    }
    pub fn history_entries(&self) -> usize {
        self.adapter.history_entries()
    }
    pub fn preferences(&self) -> RecordingPreferences {
        self.preferences
    }

    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_focus.focus(window);
        cx.notify();
    }

    /// Stop an active level test. Called whenever the page loses focus due to
    /// navigation, Escape or closing the window.
    pub fn stop_test(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.testing {
            return false;
        }
        self.stop_test_inner(cx);
        true
    }

    fn stop_test_inner(&mut self, cx: &mut Context<Self>) {
        self.adapter.stop_test();
        self.testing = false;
        self.level = 0.0;
        self.status_note = Some("Test stopped. No audio was saved.");
        cx.notify();
    }

    pub fn dismiss_active(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.testing {
            self.stop_test_inner(cx);
            return true;
        }
        if self.device_open {
            self.device_open = false;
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

    pub fn update_level(&mut self, level: f32, cx: &mut Context<Self>) {
        if !self.testing || !level.is_finite() {
            return;
        }
        let next = level.clamp(0.0, 1.0);
        if (next - self.level).abs() > f32::EPSILON {
            self.level = next;
            cx.notify();
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.adapter.devices() {
            Ok(devices) => {
                self.devices = devices;
                self.status_note = Some("Microphones refreshed.");
            }
            Err(failure) => {
                self.devices.clear();
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn select_device(
        &mut self,
        selection: RecordingSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.device_open = false;
        match self.adapter.select(selection.clone()) {
            Ok(()) => {
                self.selection = selection;
                self.status_note = Some("Microphone saved.");
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        self.last_focus.focus(window);
        cx.notify();
    }

    fn request_permission(&mut self, cx: &mut Context<Self>) {
        self.permission = self.adapter.request_permission();
        self.status_note = Some(self.permission.guidance());
        cx.notify();
    }

    fn toggle_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.testing {
            self.stop_test_inner(cx);
            self.last_focus.focus(window);
            return;
        }
        match self.adapter.start_test() {
            Ok(()) => {
                self.testing = true;
                self.level = self.adapter.level();
                self.status_note = Some(
                    "Say “The quick brown fox jumps over the lazy dog.” This checks levels only and never saves audio.",
                );
                self.notifications.push_notice(
                    NotificationSeverity::Info,
                    "microphone_test_started",
                    "Input test running",
                    "Levels only • No audio is saved to history.",
                );
            }
            Err(failure) => {
                self.notifications.push_failure(failure);
            }
        }
        cx.notify();
    }

    fn set_preferences(
        &mut self,
        preferences: RecordingPreferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preferences == preferences {
            return;
        }
        self.preferences = preferences;
        self.adapter.set_preferences(preferences);
        self.status_note = Some("Recording preferences saved.");
        if let Some(listener) = self.on_preferences_change.clone() {
            listener(preferences, window, cx);
        }
        cx.notify();
    }

    fn device_options(&self) -> Vec<SharedString> {
        let mut options = vec![SharedString::new_static("System default")];
        for device in &self.devices {
            options.push(SharedString::from(device.name.clone()));
        }
        if let RecordingSelection::Device(id) = &self.selection
            && !self.devices.iter().any(|d| d.id == *id)
        {
            options.push(SharedString::new_static("Selected device disconnected"));
        }
        options
    }

    fn device_index(&self) -> usize {
        match &self.selection {
            RecordingSelection::SystemDefault => 0,
            RecordingSelection::Device(id) => self
                .devices
                .iter()
                .position(|d| d.id == *id)
                .map(|i| i + 1)
                .unwrap_or(self.devices.len() + 1),
        }
    }

    fn selection_for_index(&self, index: usize) -> Option<RecordingSelection> {
        match index {
            0 => Some(RecordingSelection::SystemDefault),
            _ => self
                .devices
                .get(index - 1)
                .map(|d| RecordingSelection::Device(d.id.clone())),
        }
    }

    fn selection_label(&self) -> String {
        match &self.selection {
            RecordingSelection::SystemDefault => "System default".to_owned(),
            RecordingSelection::Device(id) => self
                .devices
                .iter()
                .find(|d| d.id == *id)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "Selected device disconnected".to_owned()),
        }
    }

    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let mut nodes = Vec::new();
        for item in self.notifications.items() {
            let id = format!("recording-notification-{}", item.id().get());
            nodes.push(
                AccessibilityNode::new(id, AccessibleRole::Alert, item.title())
                    .description(item.message()),
            );
        }
        nodes.push(
            AccessibilityNode::new("recording-device", AccessibleRole::ComboBox, "Microphone")
                .description(self.selection_label())
                .state(AccessibleState {
                    focusable: true,
                    expanded: Some(self.device_open),
                    ..Default::default()
                })
                .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new("recording-refresh", AccessibleRole::Button, "Refresh")
                .state(AccessibleState {
                    focusable: !self.testing,
                    disabled: self.testing,
                    ..Default::default()
                })
                .tab_stop(!self.testing),
        );
        nodes.push(
            AccessibilityNode::new(
                "recording-permission-status",
                AccessibleRole::Status,
                "Microphone access",
            )
            .description(self.permission.label())
            .description(self.permission.guidance()),
        );
        let can_request = self.permission == MicrophonePermission::NotDetermined;
        nodes.push(
            AccessibilityNode::new(
                "recording-permission-request",
                AccessibleRole::Button,
                "Enable microphone",
            )
            .state(AccessibleState {
                focusable: can_request,
                disabled: !can_request,
                ..Default::default()
            })
            .tab_stop(can_request),
        );
        nodes.push(
            AccessibilityNode::new(
                "recording-test-toggle",
                AccessibleRole::Button,
                if self.testing {
                    "Stop test"
                } else {
                    "Test input"
                },
            )
            .description("Levels only. No audio is saved to history.")
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "recording-level-meter",
                AccessibleRole::Status,
                "Input level",
            )
            .description(format!(
                "{} • {}%",
                if self.testing { "Testing" } else { "Idle" },
                (self.level * 100.0).round() as u32
            )),
        );
        if self.testing {
            nodes.push(AccessibilityNode::new(
                "recording-test-running",
                AccessibleRole::Status,
                "Input test running",
            ));
        }
        nodes.push(
            AccessibilityNode::new(
                "recording-sounds",
                AccessibleRole::Switch,
                "Play sounds when recording starts and stops",
            )
            .state(AccessibleState {
                focusable: true,
                checked: Some(self.preferences.sounds),
                ..Default::default()
            })
            .tab_stop(true),
        );
        nodes.push(
            AccessibilityNode::new(
                "recording-live-transcription",
                AccessibleRole::Switch,
                "Show live provisional transcript",
            )
            .state(AccessibleState {
                focusable: true,
                checked: Some(self.preferences.live_transcription),
                ..Default::default()
            })
            .tab_stop(true),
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

impl Render for RecordingView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let testing = self.testing;
        let level = self.level;
        let permission = self.permission;
        let preferences = self.preferences;
        let notifications: Vec<_> = self.notifications.items().to_vec();

        let device_select = Select::new(theme, "recording-device", self.device_focus.clone())
            .label("Microphone")
            .options(self.device_options())
            .selected(Some(self.device_index()))
            .expanded(self.device_open)
            .disabled(testing)
            .on_toggle(cx.listener(|this, _, _, cx| {
                this.device_open = !this.device_open;
                cx.notify();
            }))
            .on_select(cx.listener(|this, click: &SelectOptionClick, window, cx| {
                if let Some(selection) = this.selection_for_index(click.index) {
                    this.select_device(selection, window, cx);
                }
            }));

        let refresh_button = Button::new(
            theme,
            "recording-refresh",
            "Refresh",
            self.refresh_focus.clone(),
        )
        .variant(ButtonVariant::Secondary)
        .compact(true)
        .disabled(testing)
        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));

        let permission_button = Button::new(
            theme,
            "recording-permission-request",
            "Enable microphone",
            self.permission_focus.clone(),
        )
        .variant(ButtonVariant::Secondary)
        .compact(true)
        .disabled(permission != MicrophonePermission::NotDetermined)
        .on_click(cx.listener(|this, _, _, cx| this.request_permission(cx)));

        let test_button = Button::new(
            theme,
            "recording-test-toggle",
            if testing { "Stop test" } else { "Test input" },
            self.test_focus.clone(),
        )
        .variant(if testing {
            ButtonVariant::Destructive
        } else {
            ButtonVariant::Primary
        })
        .compact(true)
        .on_click(cx.listener(|this, _, window, cx| this.toggle_test(window, cx)));

        let sounds = preferences.sounds;
        let live = preferences.live_transcription;

        let meter = div()
            .id("recording-level-meter")
            .debug_selector(|| "recording-level-meter".to_owned())
            .flex()
            .flex_col()
            .gap(px(theme.spacing.xs))
            .child(
                div()
                    .id("recording-level-track")
                    .debug_selector(|| "recording-level-track".to_owned())
                    .w_full()
                    .h(px(14.))
                    .rounded(px(theme.radii.pill))
                    .bg(theme.palette.canvas)
                    .border_1()
                    .border_color(theme.palette.border)
                    .overflow_hidden()
                    .child(
                        div()
                            .id("recording-level-fill")
                            .debug_selector(|| "recording-level-fill".to_owned())
                            .h_full()
                            .w(px(240. * level.clamp(0.0, 1.0)))
                            .bg(theme.palette.accent),
                    ),
            )
            .child(
                div()
                    .text_token(theme.typography.caption)
                    .text_color(theme.palette.text_secondary)
                    .child(format!(
                        "{} • {}%",
                        if testing { "Testing" } else { "Idle" },
                        (level * 100.0).round() as u32
                    )),
            );

        let device_card = section_card(theme, "recording-device-card", "Microphone")
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(theme.spacing.sm))
                    .child(div().flex_1().child(device_select))
                    .child(refresh_button),
            )
            .child(ValidationMessage::hint(
                theme,
                "recording-device-note",
                if testing {
                    "Stop the input test before changing microphones."
                } else {
                    "The selected device is never silently replaced if it disconnects."
                },
            ));

        let permission_card = section_card(theme, "recording-permission-card", "Permission check")
            .child(
                div()
                    .id("recording-permission-status")
                    .debug_selector(|| "recording-permission-status".to_owned())
                    .text_token(theme.typography.label)
                    .text_color(if permission.is_granted() {
                        theme.palette.text_accent
                    } else {
                        theme.palette.warning
                    })
                    .child(permission.label()),
            )
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child(permission.guidance()),
            )
            .child(permission_button);

        let test_card = section_card(theme, "recording-test-card", "Microphone check")
            .child(div()
                .text_token(theme.typography.small)
                .text_color(theme.palette.text_secondary)
                .whitespace_normal()
                .child("Speak for five seconds. This checks levels without saving audio. The test stops when you navigate away."))
            .child(div().flex().items_center().gap(px(theme.spacing.sm)).child(test_button))
            .child(meter)
            .when_some(self.status_note, |card, note| {
                card.child(ValidationMessage::hint(theme, "recording-status-note", note))
            });

        let preference_card = section_card(theme, "recording-preferences-card", "Recording")
            .child(
                Toggle::new(
                    theme,
                    "recording-sounds",
                    "Play sounds when recording starts and stops",
                    preferences.sounds,
                    self.sounds_focus.clone(),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_preferences(
                        RecordingPreferences {
                            sounds: !sounds,
                            ..this.preferences
                        },
                        window,
                        cx,
                    );
                })),
            )
            .child(
                Toggle::new(
                    theme,
                    "recording-live-transcription",
                    "Show live provisional transcript",
                    preferences.live_transcription,
                    self.live_focus.clone(),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_preferences(
                        RecordingPreferences {
                            live_transcription: !live,
                            ..this.preferences
                        },
                        window,
                        cx,
                    );
                })),
            );

        div()
            .id("voxa-recording-view")
            .debug_selector(|| "voxa-recording-view".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .children(notifications.into_iter().map(|item| {
                let id = item.id();
                let banner_id = format!("recording-notification-{}", id.get());
                crate::feedback::NotificationBanner::new(theme, banner_id, item).on_dismiss(
                    cx.listener(move |this, _, _, cx| {
                        this.notifications.dismiss(id);
                        cx.notify();
                    }),
                )
            }))
            .child(device_card)
            .child(permission_card)
            .child(test_card)
            .child(preference_card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::AppOwner;
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };

    fn open_recording_view(
        cx: &mut TestAppContext,
        adapter: Box<dyn RecordingAdapter>,
    ) -> (AppOwner, gpui::Entity<RecordingView>, VisualTestContext) {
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
                        cx.new(|cx| RecordingView::new(Theme::for_window(window), adapter, cx))
                    },
                )
            })
            .expect("recording window opens");
        let view = handle.root(cx).expect("recording view root");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        (owner, view, visual)
    }

    #[gpui::test]
    fn device_selection_permission_and_layout_render(cx: &mut TestAppContext) {
        let adapter = MockRecordingAdapter::new()
            .with_selection(RecordingSelection::Device("usb-mic".to_owned()));
        let (_owner, view, mut visual) = open_recording_view(cx, Box::new(adapter));
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.selection(),
                &RecordingSelection::Device("usb-mic".to_owned())
            );
            assert_eq!(view.permission(), MicrophonePermission::Granted);
            let nodes = view.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "recording-device"));
            assert!(nodes.iter().any(|n| n.id == "recording-permission-status"));
            assert!(nodes.iter().any(|n| n.id == "recording-test-toggle"));
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("voxa-recording-view").is_some());
        assert!(visual.debug_bounds("recording-level-meter").is_some());

        let device = visual.debug_bounds("recording-device").unwrap().center();
        visual.simulate_click(device, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let option = visual
            .debug_bounds("recording-device-option-0")
            .unwrap()
            .center();
        visual.simulate_click(option, Default::default());
        visual.update(|window, cx| {
            assert_eq!(
                view.read(cx).selection(),
                &RecordingSelection::SystemDefault
            );
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn permission_denied_blocks_test_and_explains_remediation(cx: &mut TestAppContext) {
        let adapter = MockRecordingAdapter::new().with_permission(MicrophonePermission::Denied);
        let (_owner, view, mut visual) = open_recording_view(cx, Box::new(adapter));
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.permission(), MicrophonePermission::Denied);
            assert!(view.permission().guidance().contains("System Settings"));
            let nodes = view.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            let _ = window.draw(cx);
        });
        let test = visual
            .debug_bounds("recording-test-toggle")
            .unwrap()
            .center();
        visual.simulate_click(test, Default::default());
        visual.update(|window, cx| {
            assert!(!view.read(cx).is_testing());
            assert_eq!(
                view.read(cx)
                    .notifications
                    .topmost()
                    .map(|item| item.title()),
                Some("Microphone access needed")
            );
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn level_only_test_updates_meter_and_never_saves_history(cx: &mut TestAppContext) {
        let adapter = MockRecordingAdapter::new().with_level(0.75);
        let (_owner, view, mut visual) = open_recording_view(cx, Box::new(adapter));
        let test = visual
            .debug_bounds("recording-test-toggle")
            .unwrap()
            .center();
        visual.simulate_click(test, Default::default());
        visual.update(|window, cx| {
            assert!(view.read(cx).is_testing());
            let _ = window.draw(cx);
        });
        visual.update(|_, cx| {
            view.update(cx, |view, cx| view.update_level(0.625, cx));
        });
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert!((view.level() - 0.625).abs() < f32::EPSILON);
            assert_eq!(view.history_entries(), 0);
            let nodes = view.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "recording-test-running"));
            let _ = window.draw(cx);
        });
        let stop = visual
            .debug_bounds("recording-test-toggle")
            .unwrap()
            .center();
        visual.simulate_click(stop, Default::default());
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert!(!view.is_testing());
            assert_eq!(view.level(), 0.0);
            assert_eq!(view.history_entries(), 0);
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn test_stops_on_navigation_and_never_writes_history(cx: &mut TestAppContext) {
        let adapter = MockRecordingAdapter::new().with_level(0.5);
        let (_owner, view, mut visual) = open_recording_view(cx, Box::new(adapter));
        let test = visual
            .debug_bounds("recording-test-toggle")
            .unwrap()
            .center();
        visual.simulate_click(test, Default::default());
        visual.update(|_, cx| {
            assert!(view.read(cx).is_testing());
        });
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert!(view.stop_test(cx));
                assert!(!view.is_testing());
                assert_eq!(view.history_entries(), 0);
            });
        });
        visual.update(|window, cx| {
            let view = view.read(cx);
            assert_eq!(view.history_entries(), 0);
            assert_eq!(view.level(), 0.0);
            assert_eq!(view.status_note, Some("Test stopped. No audio was saved."));
            let _ = window.draw(cx);
        });
    }

    #[gpui::test]
    fn preferences_persist_callback_and_refresh_enumerates_devices(cx: &mut TestAppContext) {
        let adapter = MockRecordingAdapter::new();
        let (_owner, view, mut visual) = open_recording_view(cx, Box::new(adapter));
        let sounds = visual.debug_bounds("recording-sounds").unwrap().center();
        visual.simulate_click(sounds, Default::default());
        visual.update(|window, cx| {
            assert!(view.read(cx).preferences().sounds);
            let _ = window.draw(cx);
        });
        let refresh = visual.debug_bounds("recording-refresh").unwrap().center();
        visual.simulate_click(refresh, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).status_note, Some("Microphones refreshed."));
            let _ = window.draw(cx);
        });
    }
}
