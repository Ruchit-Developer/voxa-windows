//! Home dashboard and live recording status view for the GPUI desktop surface.
//!
//! Displays the active shortcut, microphone, live recording/worker status,
//! activity totals and recent-dictation / history-disabled empty states.
//! Live updates arrive through [`AppBridge`] snapshot subscriptions and
//! reactive state setters without polling or idle repainting.
//!
//! Privacy: transcript summaries are redacted from `Debug` output and never
//! placed into accessibility metadata or status diagnostics.

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    bridge::{AppBridge, BridgeSubscription, SnapshotUpdate},
    controls::{Button, ButtonVariant},
    preferences::CapabilityAvailability,
    theme::{StyledText, Theme},
};
use gpui::{
    App, Context, FocusHandle, Render, Rgba, SharedString, Subscription, Window, div, prelude::*,
    px,
};
use std::{fmt, rc::Rc};
use voxa_core::{
    AppCommand, ModelSelection, RecordingState, WorkerReadiness, snapshot::UiSnapshot,
};

type ActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Primary shortcut activation gesture, matching `src/shortcuts.h`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShortcutGesture {
    #[default]
    Hold,
    #[cfg_attr(not(test), allow(dead_code))]
    Tap,
    #[cfg_attr(not(test), allow(dead_code))]
    DoubleTap,
}

impl ShortcutGesture {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hold => "Hold",
            Self::Tap => "Tap",
            Self::DoubleTap => "Double-tap",
        }
    }
}

/// Active shortcut summary displayed on the Home dashboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutSummary {
    pub gesture: ShortcutGesture,
    pub key: SharedString,
    pub ready: bool,
}

impl Default for ShortcutSummary {
    fn default() -> Self {
        Self {
            gesture: ShortcutGesture::Hold,
            key: SharedString::new_static("Fn"),
            ready: true,
        }
    }
}

impl ShortcutSummary {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(gesture: ShortcutGesture, key: impl Into<SharedString>, ready: bool) -> Self {
        Self {
            gesture,
            key: key.into(),
            ready,
        }
    }

    pub fn display_key(&self) -> SharedString {
        if self.key.trim().is_empty() {
            SharedString::new_static("Fn")
        } else {
            self.key.clone()
        }
    }

    pub fn display_label(&self) -> String {
        format!("{} {}", self.gesture.label(), self.display_key())
    }

    pub const fn status_label(&self) -> &'static str {
        if self.ready {
            "Ready"
        } else {
            "Shortcut conflict"
        }
    }
}

/// Availability state of the active microphone input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicrophoneStatus {
    #[default]
    Ready,
    PermissionRequired,
    Disconnected,
}

impl MicrophoneStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::PermissionRequired => "Permission needed",
            Self::Disconnected => "Disconnected",
        }
    }
}

/// Active microphone summary displayed on the Home dashboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicrophoneSummary {
    pub name: SharedString,
    pub status: MicrophoneStatus,
}

impl Default for MicrophoneSummary {
    fn default() -> Self {
        Self {
            name: SharedString::new_static("System default"),
            status: MicrophoneStatus::Ready,
        }
    }
}

impl MicrophoneSummary {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(name: impl Into<SharedString>, status: MicrophoneStatus) -> Self {
        Self {
            name: name.into(),
            status,
        }
    }

    pub fn display_name(&self) -> SharedString {
        if self.name.trim().is_empty() {
            SharedString::new_static("System default")
        } else {
            self.name.clone()
        }
    }
}

/// Cumulative local dictation activity totals, matching `src/dashboard.h`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActivityTotals {
    pub words: u64,
    pub dictations: u64,
    pub seconds: f64,
}

impl ActivityTotals {
    #[cfg_attr(not(test), allow(dead_code))]
    pub const fn new(words: u64, dictations: u64, seconds: f64) -> Self {
        Self {
            words,
            dictations,
            seconds,
        }
    }

    fn sanitized_seconds(self) -> f64 {
        if self.seconds.is_finite() && self.seconds > 0.0 {
            self.seconds
        } else {
            0.0
        }
    }

    /// Total speaking time in tenths of a minute (`round(seconds / 6.0) / 10.0`).
    pub fn minutes_tenths(self) -> f64 {
        (self.sanitized_seconds() / 6.0).round() / 10.0
    }

    /// Average speaking speed in words per minute (`round(60 * words / seconds)`).
    pub fn words_per_minute(self) -> u64 {
        let seconds = self.sanitized_seconds();
        if seconds > 0.0 {
            ((60.0 * self.words as f64) / seconds).round() as u64
        } else {
            0
        }
    }

    pub fn formatted_words(self) -> String {
        format_count(self.words)
    }

    pub fn formatted_dictations(self) -> String {
        format_count(self.dictations)
    }

    pub fn formatted_minutes(self) -> String {
        format!("{:.1}", self.minutes_tenths())
    }

    pub fn formatted_wpm(self) -> String {
        format_count(self.words_per_minute())
    }

    pub fn is_empty(self) -> bool {
        self.words == 0 && self.dictations == 0 && self.sanitized_seconds() == 0.0
    }

    pub fn record_dictation(&mut self, words: u64, duration_seconds: f64) {
        self.words = self.words.saturating_add(words);
        self.dictations = self.dictations.saturating_add(1);
        if duration_seconds.is_finite() && duration_seconds > 0.0 {
            self.seconds += duration_seconds;
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (len - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Display-only summary of a saved dictation entry for the Home feed.
///
/// `Debug` redacts `summary` so transcript text is never leaked into logs or
/// assertion failures.
#[derive(Clone, PartialEq, Eq)]
pub struct RecentDictation {
    pub id: u64,
    pub timestamp: SharedString,
    pub word_count: u64,
    pub summary: SharedString,
}

impl RecentDictation {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(
        id: u64,
        timestamp: impl Into<SharedString>,
        word_count: u64,
        summary: impl Into<SharedString>,
    ) -> Self {
        Self {
            id,
            timestamp: timestamp.into(),
            word_count,
            summary: summary.into(),
        }
    }
}

impl fmt::Debug for RecentDictation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RecentDictation")
            .field("id", &self.id)
            .field("timestamp", &self.timestamp)
            .field("word_count", &self.word_count)
            .field("summary", &"<redacted>")
            .finish()
    }
}

/// Connection state between the Home view and the core snapshot publisher.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HomeConnection {
    #[default]
    Connecting,
    Connected,
    Disconnected,
}

/// Semantic tone for the Home recording status badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Ready,
    Active,
    Warning,
    Danger,
}

/// Derived recording and readiness summary displayed in the Home status header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingStatusSummary {
    pub badge: &'static str,
    pub detail: String,
    pub recording_label: String,
    pub worker_label: &'static str,
    pub model_label: &'static str,
    pub paste_label: &'static str,
    pub tone: StatusTone,
}

/// Empty-state classification for the Home recent-dictations section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryEmptyState {
    /// Local dictation history is disabled in Settings.
    Disabled { retained_entries: usize },
    /// Local dictation history is enabled, but no dictations have been saved yet.
    NoDictations,
}

/// Pure, testable state model for the Home dashboard.
#[derive(Clone, Debug, PartialEq)]
pub struct HomeState {
    pub connection: HomeConnection,
    pub snapshot: Option<UiSnapshot>,
    pub shortcut: ShortcutSummary,
    pub microphone: MicrophoneSummary,
    pub activity: ActivityTotals,
    pub history_enabled: bool,
    pub recent_dictations: Vec<RecentDictation>,
    pub automatic_paste: CapabilityAvailability,
}

impl Default for HomeState {
    fn default() -> Self {
        Self {
            connection: HomeConnection::Connecting,
            snapshot: None,
            shortcut: ShortcutSummary::default(),
            microphone: MicrophoneSummary::default(),
            activity: ActivityTotals::default(),
            history_enabled: false,
            recent_dictations: Vec::new(),
            automatic_paste: CapabilityAvailability::Unavailable {
                reason: "Automatic paste requires Accessibility permission in the desktop adapter.",
                fallback: "Copy-only fallback remains available.",
            },
        }
    }
}

impl HomeState {
    pub fn recording_status(&self) -> RecordingStatusSummary {
        let paste_label = if self.automatic_paste.is_available() {
            "Automatic paste enabled"
        } else {
            "Manual copy fallback"
        };

        let Some(snapshot) = self.snapshot else {
            let (badge, detail, tone) = match self.connection {
                HomeConnection::Connecting => (
                    "Connecting…",
                    "Connecting to local speech core…".to_owned(),
                    StatusTone::Warning,
                ),
                HomeConnection::Connected => (
                    "Ready",
                    format!(
                        "{} on {}",
                        self.shortcut.display_label(),
                        self.microphone.display_name()
                    ),
                    StatusTone::Ready,
                ),
                HomeConnection::Disconnected => (
                    "Core disconnected",
                    "Restart Voxa to reconnect local dictation.".to_owned(),
                    StatusTone::Danger,
                ),
            };
            return RecordingStatusSummary {
                badge,
                detail,
                recording_label: "Idle".to_owned(),
                worker_label: "Worker not started",
                model_label: "Parakeet English",
                paste_label,
                tone,
            };
        };

        let recording_label = recording_label(snapshot.recording);
        let worker_label = worker_label(snapshot.worker);
        let model_label = model_label(snapshot.model);

        if self.connection == HomeConnection::Disconnected {
            return RecordingStatusSummary {
                badge: "Core disconnected",
                detail: format!("Last state: {recording_label} • {worker_label}"),
                recording_label,
                worker_label,
                model_label,
                paste_label,
                tone: StatusTone::Danger,
            };
        }

        let (badge, detail, tone) = match snapshot.recording {
            RecordingState::Recording { session } => (
                "Recording",
                format!(
                    "Session #{} • Listening on {}",
                    session.get(),
                    self.microphone.display_name()
                ),
                StatusTone::Active,
            ),
            RecordingState::Finalizing { session } => (
                "Finalizing",
                format!(
                    "Session #{} • Preparing captured audio for transcription…",
                    session.get()
                ),
                StatusTone::Active,
            ),
            RecordingState::Inferring { session } => (
                "Transcribing",
                format!(
                    "Session #{} • Running local speech recognition…",
                    session.get()
                ),
                StatusTone::Active,
            ),
            RecordingState::Delivering { session } => (
                "Delivering",
                format!(
                    "Session #{} • Verifying destination before insertion…",
                    session.get()
                ),
                StatusTone::Active,
            ),
            RecordingState::Idle => {
                if !self.shortcut.ready {
                    (
                        "Shortcut conflict",
                        "Choose another shortcut in Shortcuts to re-enable dictation.".to_owned(),
                        StatusTone::Warning,
                    )
                } else if self.microphone.status == MicrophoneStatus::PermissionRequired {
                    (
                        "Set up microphone",
                        "Enable microphone access in Settings to dictate.".to_owned(),
                        StatusTone::Warning,
                    )
                } else if self.microphone.status == MicrophoneStatus::Disconnected {
                    (
                        "Microphone disconnected",
                        "Reconnect an input device or choose another microphone.".to_owned(),
                        StatusTone::Warning,
                    )
                } else if snapshot.worker == WorkerReadiness::Unavailable {
                    (
                        "Worker unavailable",
                        "Reload the speech model to resume local transcription.".to_owned(),
                        StatusTone::Danger,
                    )
                } else if snapshot.worker == WorkerReadiness::Starting {
                    (
                        "Preparing model",
                        format!("Loading {model_label} locally…"),
                        StatusTone::Warning,
                    )
                } else if !self.automatic_paste.is_available() {
                    (
                        "Manual copy",
                        format!(
                            "{} to dictate • Automatic paste unavailable",
                            self.shortcut.display_label()
                        ),
                        StatusTone::Warning,
                    )
                } else {
                    (
                        "Ready",
                        format!(
                            "{} on {}",
                            self.shortcut.display_label(),
                            self.microphone.display_name()
                        ),
                        StatusTone::Ready,
                    )
                }
            }
        };

        RecordingStatusSummary {
            badge,
            detail,
            recording_label,
            worker_label,
            model_label,
            paste_label,
            tone,
        }
    }

    /// Returns the empty-state variant to render for Recent Dictations, or
    /// `None` when history is enabled and at least one entry is present.
    pub fn history_empty_state(&self) -> Option<HistoryEmptyState> {
        if !self.history_enabled {
            Some(HistoryEmptyState::Disabled {
                retained_entries: self.recent_dictations.len(),
            })
        } else if self.recent_dictations.is_empty() {
            Some(HistoryEmptyState::NoDictations)
        } else {
            None
        }
    }

    pub fn active_session(&self) -> Option<voxa_core::SessionId> {
        self.snapshot
            .and_then(|snapshot| snapshot.recording.session())
    }
}

fn recording_label(recording: RecordingState) -> String {
    match recording {
        RecordingState::Idle => "Idle".to_owned(),
        RecordingState::Recording { session } => format!("Recording #{}", session.get()),
        RecordingState::Finalizing { session } => format!("Finalizing #{}", session.get()),
        RecordingState::Inferring { session } => format!("Inferring #{}", session.get()),
        RecordingState::Delivering { session } => format!("Delivering #{}", session.get()),
    }
}

fn worker_label(worker: WorkerReadiness) -> &'static str {
    match worker {
        WorkerReadiness::NotStarted => "Worker not started",
        WorkerReadiness::Starting => "Worker starting",
        WorkerReadiness::Ready => "Worker ready",
        WorkerReadiness::Unavailable => "Worker unavailable",
    }
}

fn model_label(model: ModelSelection) -> &'static str {
    match model {
        ModelSelection::ParakeetUnifiedEnglish => "Parakeet English",
        ModelSelection::WhisperBase => "Whisper Base",
        ModelSelection::WhisperSmall => "Whisper Small",
        ModelSelection::Custom => "Custom",
    }
}

fn tone_color(theme: Theme, tone: StatusTone) -> Rgba {
    match tone {
        StatusTone::Ready | StatusTone::Active => theme.palette.text_accent,
        StatusTone::Warning => theme.palette.warning,
        StatusTone::Danger => theme.palette.danger,
    }
}

fn home_card(theme: Theme, id: &'static str, title: &'static str) -> gpui::Stateful<gpui::Div> {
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

fn metric_tile(
    theme: Theme,
    id: &'static str,
    label: &'static str,
    value: String,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(72.))
        .gap(px(theme.spacing.xxs))
        .p(px(theme.spacing.sm))
        .rounded(px(theme.radii.control))
        .border_1()
        .border_color(theme.palette.border)
        .bg(theme.palette.canvas)
        .child(
            div()
                .text_token(theme.typography.heading)
                .text_color(theme.palette.text_primary)
                .child(value),
        )
        .child(
            div()
                .text_token(theme.typography.caption)
                .text_color(theme.palette.text_secondary)
                .child(label),
        )
}

fn info_row(
    theme: Theme,
    id: &'static str,
    label: &'static str,
    value: impl Into<SharedString>,
    meta: Option<&'static str>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .justify_between()
        .items_center()
        .gap(px(theme.spacing.sm))
        .child(
            div()
                .text_token(theme.typography.caption)
                .text_color(theme.palette.text_secondary)
                .child(label),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.spacing.xs))
                .child(
                    div()
                        .text_token(theme.typography.label)
                        .text_color(theme.palette.text_primary)
                        .child(value.into()),
                )
                .when_some(meta, |row, tag| {
                    row.child(
                        div()
                            .text_token(theme.typography.caption)
                            .text_color(theme.palette.text_secondary)
                            .child(format!("• {tag}")),
                    )
                }),
        )
}

/// GPUI view for the Home dashboard and live recording status section.
pub struct HomeView {
    theme: Theme,
    state: HomeState,
    bridge: AppBridge,
    on_enable_history: Option<ActionCallback>,
    on_open_settings: Option<ActionCallback>,
    on_open_insights: Option<ActionCallback>,
    on_open_dictionary: Option<ActionCallback>,
    start_focus: FocusHandle,
    stop_focus: FocusHandle,
    cancel_focus: FocusHandle,
    enable_history_focus: FocusHandle,
    open_settings_focus: FocusHandle,
    open_insights_focus: FocusHandle,
    open_dictionary_focus: FocusHandle,
    last_focus: FocusHandle,
    _focus_subscriptions: Vec<Subscription>,
    _snapshot_subscription: BridgeSubscription,
}

impl HomeView {
    pub fn new(
        theme: Theme,
        bridge: AppBridge,
        initial_state: HomeState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let start_focus = cx.focus_handle().tab_stop(true);
        let stop_focus = cx.focus_handle().tab_stop(false);
        let cancel_focus = cx.focus_handle().tab_stop(false);
        let enable_history_focus = cx.focus_handle().tab_stop(true);
        let open_settings_focus = cx.focus_handle().tab_stop(true);
        let open_insights_focus = cx.focus_handle().tab_stop(true);
        let open_dictionary_focus = cx.focus_handle().tab_stop(true);

        let tracked = [
            start_focus.clone(),
            stop_focus.clone(),
            cancel_focus.clone(),
            enable_history_focus.clone(),
            open_settings_focus.clone(),
            open_insights_focus.clone(),
            open_dictionary_focus.clone(),
        ];
        let mut focus_subscriptions = Vec::with_capacity(tracked.len());
        for handle in tracked {
            let remembered = handle.clone();
            focus_subscriptions.push(cx.on_focus(&handle, window, move |this: &mut Self, _, _| {
                this.last_focus = remembered.clone();
            }));
        }

        let snapshot_subscription = bridge.subscribe(cx, |this: &mut Self, update, _cx| {
            this.apply_snapshot_update(update);
        });

        let last_focus = start_focus.clone();

        Self {
            theme,
            state: initial_state,
            bridge,
            on_enable_history: None,
            on_open_settings: None,
            on_open_insights: None,
            on_open_dictionary: None,
            start_focus,
            stop_focus,
            cancel_focus,
            enable_history_focus,
            open_settings_focus,
            open_insights_focus,
            open_dictionary_focus,
            last_focus,
            _focus_subscriptions: focus_subscriptions,
            _snapshot_subscription: snapshot_subscription,
        }
    }

    fn apply_snapshot_update(&mut self, update: SnapshotUpdate) {
        match update {
            SnapshotUpdate::Snapshot(snapshot) => {
                self.state.snapshot = Some(snapshot);
                self.state.connection = HomeConnection::Connected;
            }
            SnapshotUpdate::Disconnected => {
                self.state.connection = HomeConnection::Disconnected;
            }
        }
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_on_enable_history(&mut self, listener: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_enable_history = Some(Rc::new(listener));
    }

    pub fn set_on_open_settings(&mut self, listener: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_open_settings = Some(Rc::new(listener));
    }

    pub fn set_on_open_insights(&mut self, listener: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_open_insights = Some(Rc::new(listener));
    }

    pub fn set_on_open_dictionary(&mut self, listener: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_open_dictionary = Some(Rc::new(listener));
    }

    pub fn set_history_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.state.history_enabled != enabled {
            self.state.history_enabled = enabled;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_shortcut(&mut self, shortcut: ShortcutSummary, cx: &mut Context<Self>) {
        if self.state.shortcut != shortcut {
            self.state.shortcut = shortcut;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_microphone(&mut self, microphone: MicrophoneSummary, cx: &mut Context<Self>) {
        if self.state.microphone != microphone {
            self.state.microphone = microphone;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_activity_totals(&mut self, activity: ActivityTotals, cx: &mut Context<Self>) {
        if self.state.activity != activity {
            self.state.activity = activity;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn record_dictation(
        &mut self,
        words: u64,
        duration_seconds: f64,
        entry: Option<RecentDictation>,
        cx: &mut Context<Self>,
    ) {
        self.state
            .activity
            .record_dictation(words, duration_seconds);
        if self.state.history_enabled
            && let Some(item) = entry
        {
            self.state.recent_dictations.insert(0, item);
        }
        cx.notify();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_recent_dictations(&mut self, entries: Vec<RecentDictation>, cx: &mut Context<Self>) {
        if self.state.recent_dictations != entries {
            self.state.recent_dictations = entries;
            cx.notify();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn state(&self) -> &HomeState {
        &self.state
    }

    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.last_focus.focus(window);
        cx.notify();
    }

    /// Accessibility metadata for the Home dashboard landmarks, live status,
    /// activity totals, empty-state controls and quick actions.
    ///
    /// Privacy: never includes raw transcript text.
    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let status = self.state.recording_status();
        let has_session = self.state.active_session().is_some();
        let mut nodes = vec![
            AccessibilityNode::new(
                "home-status-card",
                AccessibleRole::Region,
                "Recording status",
            ),
            AccessibilityNode::new(
                "home-recording-status",
                AccessibleRole::Status,
                status.badge,
            )
            .description(format!(
                "{} • {} • {}",
                status.recording_label, status.worker_label, status.model_label
            )),
            AccessibilityNode::new("home-start-recording", AccessibleRole::Button, "Start")
                .state(AccessibleState {
                    focusable: true,
                    ..Default::default()
                })
                .tab_stop(true),
            AccessibilityNode::new("home-stop-recording", AccessibleRole::Button, "Stop")
                .state(AccessibleState {
                    focusable: has_session,
                    disabled: !has_session,
                    ..Default::default()
                })
                .tab_stop(has_session),
            AccessibilityNode::new("home-cancel-recording", AccessibleRole::Button, "Cancel")
                .state(AccessibleState {
                    focusable: has_session,
                    disabled: !has_session,
                    ..Default::default()
                })
                .tab_stop(has_session),
            AccessibilityNode::new(
                "home-setup-card",
                AccessibleRole::Region,
                "Setup and device",
            ),
            AccessibilityNode::new("home-shortcut-row", AccessibleRole::Status, "Shortcut")
                .description(format!(
                    "{} ({})",
                    self.state.shortcut.display_label(),
                    self.state.shortcut.status_label()
                )),
            AccessibilityNode::new("home-microphone-row", AccessibleRole::Status, "Microphone")
                .description(format!(
                    "{} ({})",
                    self.state.microphone.display_name(),
                    self.state.microphone.status.label()
                )),
            AccessibilityNode::new(
                "home-open-settings",
                AccessibleRole::Button,
                "Open settings",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
            AccessibilityNode::new(
                "home-activity-card",
                AccessibleRole::Region,
                "Activity totals",
            )
            .description(format!(
                "{} words, {} dictations, {} minutes, {} words per minute",
                self.state.activity.formatted_words(),
                self.state.activity.formatted_dictations(),
                self.state.activity.formatted_minutes(),
                self.state.activity.formatted_wpm()
            )),
            AccessibilityNode::new(
                "home-view-insights",
                AccessibleRole::Button,
                "View insights",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
            AccessibilityNode::new(
                "home-open-dictionary",
                AccessibleRole::Button,
                "Open dictionary",
            )
            .state(AccessibleState {
                focusable: true,
                ..Default::default()
            })
            .tab_stop(true),
            AccessibilityNode::new(
                "home-history-card",
                AccessibleRole::Region,
                "Recent dictations",
            ),
        ];

        match self.state.history_empty_state() {
            Some(HistoryEmptyState::Disabled { .. }) => {
                nodes.push(
                    AccessibilityNode::new(
                        "home-history-empty-disabled",
                        AccessibleRole::Status,
                        "Dictation history is off",
                    )
                    .description("Keep transcripts locally with limits you choose in Settings."),
                );
                nodes.push(
                    AccessibilityNode::new(
                        "home-enable-history",
                        AccessibleRole::Button,
                        "Turn on history",
                    )
                    .state(AccessibleState {
                        focusable: true,
                        ..Default::default()
                    })
                    .tab_stop(true),
                );
            }
            Some(HistoryEmptyState::NoDictations) => {
                nodes.push(
                    AccessibilityNode::new(
                        "home-history-empty-ready",
                        AccessibleRole::Status,
                        "Your first dictation starts here",
                    )
                    .description(format!(
                        "Use {} in a text field.",
                        self.state.shortcut.display_label()
                    )),
                );
            }
            None => {
                for (index, entry) in self.state.recent_dictations.iter().take(5).enumerate() {
                    nodes.push(
                        AccessibilityNode::new(
                            format!("home-recent-entry-{}", entry.id),
                            AccessibleRole::Status,
                            format!("Recent dictation {}", index + 1),
                        )
                        .description(format!("{} • {} words", entry.timestamp, entry.word_count)),
                    );
                }
            }
        }

        nodes
    }

    fn dispatch(&self, command: AppCommand) {
        let _ = self.bridge.dispatch_command(command);
    }
}

impl Render for HomeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let status = self.state.recording_status();
        let active_session = self.state.active_session();
        let badge_color = tone_color(theme, status.tone);

        let on_enable_history = self.on_enable_history.clone();
        let on_open_settings = self.on_open_settings.clone();
        let on_open_insights = self.on_open_insights.clone();
        let on_open_dictionary = self.on_open_dictionary.clone();

        let status_card = home_card(theme, "home-status-card", "Recording status")
            .child(
                div()
                    .id("home-recording-status")
                    .debug_selector(|| "home-recording-status".to_owned())
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap(px(theme.spacing.sm))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.xs))
                            .child(
                                div()
                                    .w(px(8.))
                                    .h(px(8.))
                                    .rounded(px(theme.radii.pill))
                                    .bg(badge_color),
                            )
                            .child(
                                div()
                                    .text_token(theme.typography.label)
                                    .text_color(badge_color)
                                    .child(status.badge),
                            ),
                    )
                    .child(
                        div()
                            .id("home-shortcut-pill")
                            .debug_selector(|| "home-shortcut-pill".to_owned())
                            .px(px(theme.spacing.sm))
                            .py(px(theme.spacing.xs))
                            .rounded(px(theme.radii.control))
                            .border_1()
                            .border_color(theme.palette.border)
                            .bg(theme.palette.canvas)
                            .text_token(theme.typography.caption)
                            .text_color(theme.palette.text_primary)
                            .child(self.state.shortcut.display_label()),
                    ),
            )
            .child(
                div()
                    .text_token(theme.typography.small)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child(status.detail),
            )
            .child(
                div()
                    .text_token(theme.typography.caption)
                    .text_color(theme.palette.text_secondary)
                    .whitespace_normal()
                    .child(format!(
                        "{} • {} • {}",
                        status.recording_label, status.worker_label, status.model_label
                    )),
            )
            .child(
                div()
                    .id("home-recording-actions")
                    .debug_selector(|| "home-recording-actions".to_owned())
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(
                        Button::new(
                            theme,
                            "home-start-recording",
                            "Start",
                            self.start_focus.clone(),
                        )
                        .variant(ButtonVariant::Primary)
                        .compact(true)
                        .on_click(cx.listener(|this, _, _, _| {
                            this.dispatch(AppCommand::StartRecording);
                        })),
                    )
                    .child(
                        Button::new(
                            theme,
                            "home-stop-recording",
                            "Stop",
                            self.stop_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .disabled(active_session.is_none())
                        .on_click(cx.listener(move |this, _, _, _| {
                            if let Some(session) = active_session {
                                this.dispatch(AppCommand::StopRecording(session));
                            }
                        })),
                    )
                    .child(
                        Button::new(
                            theme,
                            "home-cancel-recording",
                            "Cancel",
                            self.cancel_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .disabled(active_session.is_none())
                        .on_click(cx.listener(move |this, _, _, _| {
                            if let Some(session) = active_session {
                                this.dispatch(AppCommand::CancelRecording(session));
                            }
                        })),
                    ),
            );

        let setup_card = home_card(theme, "home-setup-card", "On this device")
            .child(info_row(
                theme,
                "home-shortcut-row",
                "Shortcut",
                self.state.shortcut.display_label(),
                Some(self.state.shortcut.status_label()),
            ))
            .child(info_row(
                theme,
                "home-microphone-row",
                "Microphone",
                self.state.microphone.display_name(),
                Some(self.state.microphone.status.label()),
            ))
            .child(info_row(
                theme,
                "home-model-row",
                "Speech model",
                status.model_label,
                Some(status.worker_label),
            ))
            .child(info_row(
                theme,
                "home-paste-row",
                "Destination",
                status.paste_label,
                None,
            ))
            .child(
                div().flex().flex_wrap().gap(px(theme.spacing.sm)).child(
                    Button::new(
                        theme,
                        "home-open-settings",
                        "Open settings",
                        self.open_settings_focus.clone(),
                    )
                    .variant(ButtonVariant::Secondary)
                    .compact(true)
                    .on_click(move |_, window, cx| {
                        if let Some(callback) = &on_open_settings {
                            callback(window, cx);
                        }
                    }),
                ),
            );

        let activity = self.state.activity;
        let activity_card = home_card(theme, "home-activity-card", "Activity")
            .child(
                div()
                    .id("home-activity-grid")
                    .debug_selector(|| "home-activity-grid".to_owned())
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(metric_tile(
                        theme,
                        "home-metric-words",
                        "Words",
                        activity.formatted_words(),
                    ))
                    .child(metric_tile(
                        theme,
                        "home-metric-dictations",
                        "Dictations",
                        activity.formatted_dictations(),
                    ))
                    .child(metric_tile(
                        theme,
                        "home-metric-minutes",
                        "Minutes",
                        activity.formatted_minutes(),
                    ))
                    .child(metric_tile(
                        theme,
                        "home-metric-wpm",
                        "Words / min",
                        activity.formatted_wpm(),
                    )),
            )
            .when(activity.is_empty(), |card| {
                card.child(
                    div()
                        .id("home-activity-empty-note")
                        .debug_selector(|| "home-activity-empty-note".to_owned())
                        .text_token(theme.typography.caption)
                        .text_color(theme.palette.text_secondary)
                        .whitespace_normal()
                        .child("Activity totals update after your first completed dictation."),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(
                        Button::new(
                            theme,
                            "home-view-insights",
                            "View insights",
                            self.open_insights_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .on_click(move |_, window, cx| {
                            if let Some(callback) = &on_open_insights {
                                callback(window, cx);
                            }
                        }),
                    )
                    .child(
                        Button::new(
                            theme,
                            "home-open-dictionary",
                            "Open dictionary",
                            self.open_dictionary_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .compact(true)
                        .on_click(move |_, window, cx| {
                            if let Some(callback) = &on_open_dictionary {
                                callback(window, cx);
                            }
                        }),
                    ),
            );

        let history_card = match self.state.history_empty_state() {
            Some(HistoryEmptyState::Disabled { retained_entries }) => {
                home_card(theme, "home-history-card", "Recent dictations").child(
                    div()
                        .id("home-history-empty-disabled")
                        .debug_selector(|| "home-history-empty-disabled".to_owned())
                        .flex()
                        .flex_col()
                        .gap(px(theme.spacing.sm))
                        .p(px(theme.spacing.md))
                        .rounded(px(theme.radii.control))
                        .bg(theme.palette.canvas)
                        .child(
                            div()
                                .text_token(theme.typography.label)
                                .text_color(theme.palette.text_primary)
                                .child("Dictation history is off"),
                        )
                        .child(
                            div()
                                .text_token(theme.typography.small)
                                .text_color(theme.palette.text_secondary)
                                .whitespace_normal()
                                .child(
                                    "Keep transcripts locally with limits you choose in Settings.",
                                ),
                        )
                        .when(retained_entries > 0, |box_el| {
                            box_el.child(
                                div()
                                    .id("home-history-retained-note")
                                    .debug_selector(|| "home-history-retained-note".to_owned())
                                    .text_token(theme.typography.caption)
                                    .text_color(theme.palette.text_secondary)
                                    .whitespace_normal()
                                    .child(
                                        "Existing entries stay private until history is turned back on or cleared in Settings.",
                                    ),
                            )
                        })
                        .child(
                            div().flex().child(
                                Button::new(
                                    theme,
                                    "home-enable-history",
                                    "Turn on history",
                                    self.enable_history_focus.clone(),
                                )
                                .variant(ButtonVariant::Primary)
                                .compact(true)
                                .on_click(move |_, window, cx| {
                                    if let Some(callback) = &on_enable_history {
                                        callback(window, cx);
                                    }
                                }),
                            ),
                        ),
                )
            }
            Some(HistoryEmptyState::NoDictations) => {
                home_card(theme, "home-history-card", "Recent dictations").child(
                    div()
                        .id("home-history-empty-ready")
                        .debug_selector(|| "home-history-empty-ready".to_owned())
                        .flex()
                        .flex_col()
                        .gap(px(theme.spacing.xs))
                        .p(px(theme.spacing.md))
                        .rounded(px(theme.radii.control))
                        .bg(theme.palette.canvas)
                        .child(
                            div()
                                .text_token(theme.typography.label)
                                .text_color(theme.palette.text_primary)
                                .child("Your first dictation starts here"),
                        )
                        .child(
                            div()
                                .text_token(theme.typography.small)
                                .text_color(theme.palette.text_secondary)
                                .whitespace_normal()
                                .child(format!(
                                    "Use {} in a text field.",
                                    self.state.shortcut.display_label()
                                )),
                        ),
                )
            }
            None => {
                let entries: Vec<_> = self.state.recent_dictations.iter().take(5).cloned().collect();
                home_card(theme, "home-history-card", "Recent dictations").children(
                    entries.into_iter().map(|entry| {
                        let row_id = format!("home-recent-entry-{}", entry.id);
                        let selector = row_id.clone();
                        div()
                            .id(SharedString::from(row_id))
                            .debug_selector(move || selector.clone())
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xxs))
                            .p(px(theme.spacing.sm))
                            .rounded(px(theme.radii.control))
                            .bg(theme.palette.canvas)
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_token(theme.typography.caption)
                                            .text_color(theme.palette.text_secondary)
                                            .child(entry.timestamp),
                                    )
                                    .child(
                                        div()
                                            .text_token(theme.typography.caption)
                                            .text_color(theme.palette.text_secondary)
                                            .child(format!("{} words", entry.word_count)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_token(theme.typography.small)
                                    .text_color(theme.palette.text_primary)
                                    .whitespace_normal()
                                    .child(entry.summary),
                            )
                    }),
                )
            }
        };

        div()
            .id("voxa-home-dashboard")
            .debug_selector(|| "voxa-home-dashboard".to_owned())
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .child(status_card)
            .child(setup_card)
            .child(activity_card)
            .child(history_card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bridge::{AppOwner, StartRecording, StopRecording},
        theme::ThemeAppearance,
    };
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };
    use std::cell::Cell;
    use voxa_core::AppEvent;

    fn open_home_view(
        cx: &mut TestAppContext,
        initial_state: HomeState,
        width: f32,
        height: f32,
    ) -> (AppOwner, gpui::Entity<HomeView>, VisualTestContext) {
        let (owner, bridge) = AppOwner::create();
        let bounds = Bounds::new(Point::default(), Size::new(px(width), px(height)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| {
                            HomeView::new(
                                Theme::for_window(window),
                                bridge,
                                initial_state,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .expect("home window opens");
        let view = handle.root(cx).expect("home root view");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.refresh().expect("initial home draw");
        (owner, view, visual)
    }

    #[test]
    fn activity_totals_format_counts_tenths_of_minute_and_wpm() {
        let mut totals = ActivityTotals::default();
        assert!(totals.is_empty());
        assert_eq!(totals.formatted_words(), "0");
        assert_eq!(totals.formatted_dictations(), "0");
        assert_eq!(totals.formatted_minutes(), "0.0");
        assert_eq!(totals.formatted_wpm(), "0");

        totals.record_dictation(1_240, 252.0);
        assert!(!totals.is_empty());
        assert_eq!(totals.formatted_words(), "1,240");
        assert_eq!(totals.formatted_dictations(), "1");
        assert_eq!(totals.formatted_minutes(), "4.2");
        assert_eq!(totals.formatted_wpm(), "295");

        totals.reset();
        assert!(totals.is_empty());
        assert_eq!(totals.formatted_words(), "0");
    }

    #[test]
    fn recent_dictation_debug_redacts_transcript_summary() {
        let secret = "confidential-quarterly-plan-991";
        let entry = RecentDictation::new(7, "10:15 AM", 4, secret);
        let debug = format!("{entry:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains(secret));
    }

    #[gpui::test]
    fn home_displays_shortcut_microphone_recording_state_and_activity_totals(
        cx: &mut TestAppContext,
    ) {
        let initial = HomeState {
            shortcut: ShortcutSummary::new(ShortcutGesture::Tap, "⌃ ⇧ Space", true),
            microphone: MicrophoneSummary::new("USB Studio Mic", MicrophoneStatus::Ready),
            activity: ActivityTotals::new(1_520, 14, 600.0),
            history_enabled: true,
            automatic_paste: CapabilityAvailability::Available,
            ..Default::default()
        };
        let (_owner, view, mut visual) = open_home_view(cx, initial, 540.0, 960.0);

        visual.update(|_, cx| {
            let home = view.read(cx);
            let status = home.state().recording_status();
            assert_eq!(status.badge, "Ready");
            assert_eq!(status.recording_label, "Idle");
            assert_eq!(status.model_label, "Parakeet English");
            assert_eq!(home.state().shortcut.display_label(), "Tap ⌃ ⇧ Space");
            assert_eq!(home.state().microphone.display_name(), "USB Studio Mic");
            assert_eq!(home.state().activity.formatted_words(), "1,520");
            assert_eq!(home.state().activity.formatted_dictations(), "14");
            assert_eq!(home.state().activity.formatted_minutes(), "10.0");
            assert_eq!(home.state().activity.formatted_wpm(), "152");
            assert_eq!(
                home.state().history_empty_state(),
                Some(HistoryEmptyState::NoDictations)
            );

            let nodes = home.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
        });

        for id in [
            "voxa-home-dashboard",
            "home-status-card",
            "home-recording-status",
            "home-shortcut-pill",
            "home-setup-card",
            "home-shortcut-row",
            "home-microphone-row",
            "home-activity-card",
            "home-metric-words",
            "home-metric-dictations",
            "home-metric-minutes",
            "home-metric-wpm",
            "home-history-card",
            "home-history-empty-ready",
        ] {
            assert!(
                visual.debug_bounds(id).is_some(),
                "expected Home element '{id}' to render"
            );
        }
        assert!(visual.debug_bounds("home-history-empty-disabled").is_none());
    }

    #[gpui::test]
    fn home_updates_live_for_recording_transitions_shortcut_microphone_and_activity(
        cx: &mut TestAppContext,
    ) {
        let initial = HomeState {
            automatic_paste: CapabilityAvailability::Available,
            history_enabled: true,
            ..Default::default()
        };
        let (mut owner, view, mut visual) = open_home_view(cx, initial, 540.0, 620.0);

        // Start recording through the Home Start button and verify live snapshot transition.
        let start = visual
            .debug_bounds("home-start-recording")
            .expect("start button")
            .center();
        visual.simulate_click(start, Default::default());
        assert_eq!(owner.dispatch_next().unwrap(), Ok(()));
        visual.run_until_parked();
        visual.update(|window, cx| {
            let home = view.read(cx);
            let status = home.state().recording_status();
            assert_eq!(status.badge, "Recording");
            assert_eq!(status.tone, StatusTone::Active);
            assert!(status.recording_label.starts_with("Recording #"));
            assert_eq!(
                crate::a11y::validate_nodes(&home.accessible_nodes()),
                Ok(())
            );
            let _ = window.draw(cx);
        });

        // Stop -> Finalizing -> Inferring -> Idle (delivered).
        let session = visual.update(|_, cx| view.read(cx).state().active_session().unwrap());
        visual.update(|_, cx| {
            let _ = view.read(cx).bridge.dispatch_action(StopRecording(session));
        });
        assert_eq!(owner.dispatch_next().unwrap(), Ok(()));
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).state().recording_status().badge, "Finalizing");
        });

        let _ = owner.accept_event(AppEvent::CaptureFinalized(session));
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                view.read(cx).state().recording_status().badge,
                "Transcribing"
            );
        });

        let _ = owner.accept_event(AppEvent::Completed {
            session,
            text: "private-completed-text-never-exposed".to_owned(),
        });
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).state().recording_status().badge, "Delivering");
        });

        assert!(owner.confirm_delivery(session));
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).state().recording_status().badge, "Ready");
        });

        // Update shortcut, microphone, and activity totals reactively.
        let secret_transcript = "private-medical-note-448";
        visual.update(|window, cx| {
            view.update(cx, |home, cx| {
                home.set_shortcut(
                    ShortcutSummary::new(ShortcutGesture::DoubleTap, "⌥ ⌘ R", false),
                    cx,
                );
                home.set_microphone(
                    MicrophoneSummary::new("Desk Condenser", MicrophoneStatus::Disconnected),
                    cx,
                );
                home.record_dictation(
                    42,
                    18.0,
                    Some(RecentDictation::new(1, "2:30 PM", 42, secret_transcript)),
                    cx,
                );
            });
            let _ = window.draw(cx);
        });

        visual.update(|_, cx| {
            let home = view.read(cx);
            let status = home.state().recording_status();
            assert_eq!(status.badge, "Shortcut conflict");
            assert_eq!(home.state().shortcut.display_label(), "Double-tap ⌥ ⌘ R");
            assert_eq!(home.state().microphone.display_name(), "Desk Condenser");
            assert_eq!(home.state().activity.formatted_words(), "42");
            assert_eq!(home.state().activity.formatted_dictations(), "1");
            assert_eq!(home.state().activity.formatted_minutes(), "0.3");
            assert_eq!(home.state().activity.formatted_wpm(), "140");
            assert_eq!(home.state().history_empty_state(), None);

            // Privacy: transcript text never appears in accessibility nodes.
            let nodes = home.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            for node in &nodes {
                assert!(!node.name.contains(secret_transcript));
                if let Some(desc) = &node.description {
                    assert!(!desc.contains(secret_transcript));
                }
            }
        });
        assert!(visual.debug_bounds("home-recent-entry-1").is_some());

        // Disconnect owner and verify live disconnected status.
        let _ = view.read_with(&visual, |home, _| {
            home.bridge.dispatch_action(StartRecording)
        });
        drop(owner);
        visual.run_until_parked();
        visual.update(|_, cx| {
            let status = view.read(cx).state().recording_status();
            assert_eq!(status.badge, "Core disconnected");
            assert_eq!(status.tone, StatusTone::Danger);
        });
    }

    #[gpui::test]
    fn disabling_history_switches_home_to_history_disabled_empty_state_and_hides_entries(
        cx: &mut TestAppContext,
    ) {
        let secret = "private-history-line-77";
        let initial = HomeState {
            history_enabled: true,
            recent_dictations: vec![RecentDictation::new(10, "9:00 AM", 5, secret)],
            ..Default::default()
        };
        let (_owner, view, mut visual) = open_home_view(cx, initial, 540.0, 960.0);
        assert!(visual.debug_bounds("home-recent-entry-10").is_some());
        assert!(visual.debug_bounds("home-history-empty-disabled").is_none());

        let enable_clicks = Rc::new(Cell::new(0usize));
        let clicks_ref = enable_clicks.clone();
        visual.update(|_, cx| {
            view.update(cx, |home, _| {
                home.set_on_enable_history(move |_, _| {
                    clicks_ref.set(clicks_ref.get() + 1);
                });
            });
        });

        // Disable history and verify empty state + retained note + hidden entry.
        visual.update(|_, cx| {
            view.update(cx, |home, cx| home.set_history_enabled(false, cx));
        });
        visual.refresh().expect("refresh home window");
        visual.run_until_parked();
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("home-history-empty-disabled").is_some());
        assert!(visual.debug_bounds("home-history-retained-note").is_some());
        assert!(visual.debug_bounds("home-enable-history").is_some());

        visual.update(|_, cx| {
            let home = view.read(cx);
            assert_eq!(
                home.state().history_empty_state(),
                Some(HistoryEmptyState::Disabled {
                    retained_entries: 1
                })
            );
            let nodes = home.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            assert!(nodes.iter().any(|n| n.id == "home-history-empty-disabled"));
            assert!(nodes.iter().any(|n| n.id == "home-enable-history"));
            assert!(!nodes.iter().any(|n| n.id == "home-recent-entry-10"));
        });

        // Clicking "Turn on history" invokes the enable-history callback.
        let turn_on = visual
            .debug_bounds("home-enable-history")
            .expect("turn on history button")
            .center();
        visual.simulate_click(turn_on, Default::default());
        assert_eq!(enable_clicks.get(), 1);

        // Clearing retained entries and resetting activity totals while disabled keeps
        // the history-disabled empty state without retained entries.
        visual.update(|_, cx| {
            view.update(cx, |home, cx| {
                home.set_recent_dictations(Vec::new(), cx);
                home.set_activity_totals(ActivityTotals::default(), cx);
            });
        });
        visual.refresh().expect("refresh home window");
        visual.run_until_parked();
        visual.update(|window, cx| {
            let home = view.read(cx);
            assert_eq!(
                home.state().history_empty_state(),
                Some(HistoryEmptyState::Disabled {
                    retained_entries: 0
                })
            );
            assert!(home.state().activity.is_empty());
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("home-history-empty-disabled").is_some());
    }

    #[gpui::test]
    fn home_renders_in_light_and_dark_appearances(cx: &mut TestAppContext) {
        let (_owner, view, mut visual) = open_home_view(cx, HomeState::default(), 500.0, 580.0);
        for appearance in [ThemeAppearance::Light, ThemeAppearance::Dark] {
            visual.update(|window, cx| {
                view.update(cx, |home, cx| {
                    home.set_theme(Theme::from_appearance(appearance), cx);
                });
                let _ = window.draw(cx);
            });
            assert!(visual.debug_bounds("home-status-card").is_some());
            assert!(visual.debug_bounds("home-setup-card").is_some());
            assert!(visual.debug_bounds("home-activity-card").is_some());
            assert!(visual.debug_bounds("home-history-card").is_some());
        }
    }
}
