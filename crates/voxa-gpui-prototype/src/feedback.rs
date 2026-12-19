//! Reusable GPUI notifications, confirmation dialogs, nonblocking progress
//! indicators and actionable error states.
//!
//! Privacy is enforced by construction: every user-facing error, notification,
//! dialog and diagnostic summary is projected from allowlisted static copy and
//! [`voxa_core::Diagnostic`] codes. No transcript, audio, clipboard content,
//! surrounding text or free-form exception string can enter these views or
//! their `Debug` / diagnostic output.

// Reusable library surface consumed incrementally by later dashboard views.
#![allow(dead_code)]

use crate::{
    bridge::DispatchError,
    controls::{Button, ButtonVariant},
    theme::{StyledText, Theme},
};
use gpui::{
    App, ClickEvent, FocusHandle, KeyDownEvent, MouseButton, RenderOnce, SharedString, Window, div,
    prelude::*, px, relative,
};
use std::{collections::HashSet, fmt, rc::Rc};
use voxa_core::{AppError, AppEvent, CommandError, Diagnostic, SessionId, StateError};

type ClickListener = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Maximum number of active notifications retained in [`NotificationCenter`]
/// before older items are evicted to prevent UI flooding.
pub const MAX_NOTIFICATIONS: usize = 4;

fn selector(id: &SharedString) -> impl FnOnce() -> String + 'static {
    let id = id.clone();
    move || id.to_string()
}

/// Safe retry intent associated with an actionable service failure.
///
/// Failures that require user verification before delivery (such as
/// [`AppError::DeliveryBlocked`]) intentionally have no automatic retry action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryAction {
    ReloadModel,
    RetryRecording,
    RetryDownload,
    RetryCommand,
}

impl RetryAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ReloadModel => "Reload model",
            Self::RetryRecording => "Retry",
            Self::RetryDownload => "Retry download",
            Self::RetryCommand => "Retry",
        }
    }
}

/// Allowlisted projection of a service failure for UI and diagnostics.
///
/// All variants carry only typed core diagnostics or static copy, so private
/// text (transcripts, clipboard contents, surrounding text or file paths) can
/// never be attached or rendered.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ServiceFailure {
    Diagnostic(Diagnostic),
    ModelDownloadFailed,
    DispatchQueueFull,
    CoreDisconnected,
    OperationFailed {
        code: &'static str,
        title: &'static str,
        message: &'static str,
        retry: Option<RetryAction>,
    },
}

impl ServiceFailure {
    pub fn from_app_error(error: AppError, session: Option<SessionId>) -> Self {
        Self::Diagnostic(Diagnostic::failure(error, session))
    }

    /// Project a core [`AppEvent`] into a failure when it represents a failure.
    /// Events carrying transcript text (`Partial`, `Completed`) are ignored and
    /// never read.
    pub fn from_app_event(event: &AppEvent) -> Option<Self> {
        event.diagnostic().map(Self::Diagnostic)
    }

    pub fn from_command_error(error: CommandError) -> Self {
        Self::Diagnostic(error.into())
    }

    pub fn from_state_error(error: StateError) -> Self {
        Self::Diagnostic(error.into())
    }

    pub const fn from_dispatch_error(error: DispatchError) -> Self {
        match error {
            DispatchError::Full => Self::DispatchQueueFull,
            DispatchError::Disconnected => Self::CoreDisconnected,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Diagnostic(diagnostic) => diagnostic.code(),
            Self::ModelDownloadFailed => "model_download_failed",
            Self::DispatchQueueFull => "dispatch_queue_full",
            Self::CoreDisconnected => "core_disconnected",
            Self::OperationFailed { code, .. } => code,
        }
    }

    pub fn session(self) -> Option<SessionId> {
        match self {
            Self::Diagnostic(diagnostic) => diagnostic.session(),
            Self::ModelDownloadFailed
            | Self::DispatchQueueFull
            | Self::CoreDisconnected
            | Self::OperationFailed { .. } => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Diagnostic(diagnostic) => match diagnostic.code() {
                "worker_unavailable" => "Speech worker stopped",
                "model_unavailable" => "Speech model unavailable",
                "capture_failed" => "Microphone capture failed",
                "transcription_failed" => "Transcription failed",
                "delivery_blocked" => "Text insertion blocked",
                "stale_session" => "Recording already ended",
                "invalid_transition" => "Action unavailable",
                "session_active" => "Recording in progress",
                "invalid_worker_transition" => "Worker state changed",
                "session_ids_exhausted" => "Restart required",
                "invalid_idle_timeout" => "Invalid idle timeout",
                _ => "Service error",
            },
            Self::ModelDownloadFailed => "Model download failed",
            Self::DispatchQueueFull => "Action queue full",
            Self::CoreDisconnected => "Application core disconnected",
            Self::OperationFailed { title, .. } => title,
        }
    }

    pub fn user_message(self) -> &'static str {
        match self {
            Self::Diagnostic(diagnostic) => diagnostic.user_message(),
            Self::ModelDownloadFailed => {
                "The model download did not finish. Check your connection and try again."
            }
            Self::DispatchQueueFull => "Too many actions are pending. Wait a moment and retry.",
            Self::CoreDisconnected => {
                "The application core stopped responding. Restart Voxa to continue."
            }
            Self::OperationFailed { message, .. } => message,
        }
    }

    pub fn retry_action(self) -> Option<RetryAction> {
        match self {
            Self::Diagnostic(diagnostic) => match diagnostic.code() {
                "worker_unavailable" | "model_unavailable" | "invalid_worker_transition" => {
                    Some(RetryAction::ReloadModel)
                }
                "capture_failed" | "transcription_failed" => Some(RetryAction::RetryRecording),
                // Protected or changed destinations must never be auto-retried.
                "delivery_blocked" => None,
                _ => None,
            },
            Self::ModelDownloadFailed => Some(RetryAction::RetryDownload),
            Self::DispatchQueueFull => Some(RetryAction::RetryCommand),
            Self::CoreDisconnected => None,
            Self::OperationFailed { retry, .. } => retry,
        }
    }

    /// Redacted single-line diagnostic reference safe for UI captions and logs.
    pub fn diagnostic_line(self) -> String {
        match self {
            Self::Diagnostic(diagnostic) => diagnostic.to_string(),
            _ => format!("failure code={}", self.code()),
        }
    }
}

impl fmt::Display for ServiceFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.diagnostic_line())
    }
}

impl fmt::Debug for ServiceFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

/// Visual severity for a notification banner or toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationSeverity {
    Info,
    Success,
    Warning,
    Error,
}

impl NotificationSeverity {
    const fn badge(self) -> &'static str {
        match self {
            Self::Info => "i",
            Self::Success => "✓",
            Self::Warning => "!",
            Self::Error => "✕",
        }
    }
}

/// Monotonic identifier for one active notification in [`NotificationCenter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NotificationId(u64);

impl NotificationId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// One deduplicated, allowlisted notification entry.
#[derive(Clone, PartialEq, Eq)]
pub struct NotificationItem {
    id: NotificationId,
    dedup_key: &'static str,
    severity: NotificationSeverity,
    title: &'static str,
    message: &'static str,
    diagnostic_code: Option<&'static str>,
    session: Option<SessionId>,
    retry_action: Option<RetryAction>,
    occurrences: usize,
    dismissible: bool,
}

impl NotificationItem {
    pub const fn id(&self) -> NotificationId {
        self.id
    }

    pub const fn dedup_key(&self) -> &'static str {
        self.dedup_key
    }

    pub const fn severity(&self) -> NotificationSeverity {
        self.severity
    }

    pub const fn title(&self) -> &'static str {
        self.title
    }

    pub const fn message(&self) -> &'static str {
        self.message
    }

    pub const fn diagnostic_code(&self) -> Option<&'static str> {
        self.diagnostic_code
    }

    pub const fn session(&self) -> Option<SessionId> {
        self.session
    }

    pub const fn retry_action(&self) -> Option<RetryAction> {
        self.retry_action
    }

    pub const fn occurrences(&self) -> usize {
        self.occurrences
    }

    pub const fn dismissible(&self) -> bool {
        self.dismissible
    }

    pub fn diagnostic_line(&self) -> Option<String> {
        let code = self.diagnostic_code?;
        match self.session {
            Some(session) => Some(format!("failure code={code} session={}", session.get())),
            None => Some(format!("failure code={code}")),
        }
    }
}

impl fmt::Debug for NotificationItem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NotificationItem")
            .field("id", &self.id.0)
            .field("dedup_key", &self.dedup_key)
            .field("severity", &self.severity)
            .field("diagnostic_code", &self.diagnostic_code)
            .field("session", &self.session.map(SessionId::get))
            .field("occurrences", &self.occurrences)
            .finish()
    }
}

/// Bounded, deduplicating notification queue for UI banners and toasts.
#[derive(Clone, Debug)]
pub struct NotificationCenter {
    items: Vec<NotificationItem>,
    next_id: u64,
    max_visible: usize,
    evicted_count: usize,
}

impl Default for NotificationCenter {
    fn default() -> Self {
        Self::new(MAX_NOTIFICATIONS)
    }
}

impl NotificationCenter {
    pub fn new(max_visible: usize) -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
            max_visible: max_visible.max(1),
            evicted_count: 0,
        }
    }

    pub fn items(&self) -> &[NotificationItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub const fn evicted_count(&self) -> usize {
        self.evicted_count
    }

    /// Most recent active notification (dismissed first by keyboard Escape).
    pub fn topmost(&self) -> Option<&NotificationItem> {
        self.items.last()
    }

    /// Record an actionable service failure. Repeated failures with the same
    /// diagnostic code increment the existing item's occurrence counter instead
    /// of stacking duplicates.
    pub fn push_failure(&mut self, failure: ServiceFailure) -> NotificationId {
        let severity = match failure.code() {
            "delivery_blocked" | "dispatch_queue_full" => NotificationSeverity::Warning,
            _ => NotificationSeverity::Error,
        };
        self.push_internal(
            failure.code(),
            severity,
            failure.title(),
            failure.user_message(),
            Some(failure.code()),
            failure.session(),
            failure.retry_action(),
            true,
        )
    }

    /// Record an allowlisted static notice (info, success or warning).
    pub fn push_notice(
        &mut self,
        severity: NotificationSeverity,
        dedup_key: &'static str,
        title: &'static str,
        message: &'static str,
    ) -> NotificationId {
        self.push_internal(dedup_key, severity, title, message, None, None, None, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn push_internal(
        &mut self,
        dedup_key: &'static str,
        severity: NotificationSeverity,
        title: &'static str,
        message: &'static str,
        diagnostic_code: Option<&'static str>,
        session: Option<SessionId>,
        retry_action: Option<RetryAction>,
        dismissible: bool,
    ) -> NotificationId {
        if let Some(position) = self
            .items
            .iter()
            .position(|item| item.dedup_key == dedup_key)
        {
            let mut existing = self.items.remove(position);
            existing.occurrences = existing.occurrences.saturating_add(1);
            existing.severity = severity;
            existing.title = title;
            existing.message = message;
            existing.diagnostic_code = diagnostic_code;
            existing.session = session;
            existing.retry_action = retry_action;
            existing.dismissible = dismissible;
            let id = existing.id;
            self.items.push(existing);
            return id;
        }

        let id = NotificationId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.items.push(NotificationItem {
            id,
            dedup_key,
            severity,
            title,
            message,
            diagnostic_code,
            session,
            retry_action,
            occurrences: 1,
            dismissible,
        });

        while self.items.len() > self.max_visible {
            // Never evict the newly pushed item at the back; among older items,
            // prefer evicting the oldest non-error notice before dropping errors.
            let older_len = self.items.len().saturating_sub(1);
            let evict_index = self.items[..older_len]
                .iter()
                .position(|item| item.severity != NotificationSeverity::Error)
                .unwrap_or(0);
            self.items.remove(evict_index);
            self.evicted_count = self.evicted_count.saturating_add(1);
        }

        id
    }

    pub fn dismiss(&mut self, id: NotificationId) -> bool {
        if let Some(position) = self
            .items
            .iter()
            .position(|item| item.id == id && item.dismissible)
        {
            self.items.remove(position);
            true
        } else {
            false
        }
    }

    /// Dismiss the topmost dismissible notification (used for Escape handling).
    pub fn dismiss_topmost(&mut self) -> Option<NotificationId> {
        let position = self.items.iter().rposition(|item| item.dismissible)?;
        Some(self.items.remove(position).id)
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Redacted diagnostic summary suitable for logs or bug reports. Contains
    /// only allowlisted codes, session IDs, repeat counts and eviction count.
    pub fn diagnostic_summary(&self) -> String {
        if self.items.is_empty() && self.evicted_count == 0 {
            return "notifications=0".to_owned();
        }
        let entries: Vec<String> = self
            .items
            .iter()
            .map(|item| {
                let code = item.diagnostic_code.unwrap_or(item.dedup_key);
                match item.session {
                    Some(session) => format!(
                        "{code}(session={},count={})",
                        session.get(),
                        item.occurrences
                    ),
                    None => format!("{code}(count={})", item.occurrences),
                }
            })
            .collect();
        format!(
            "notifications={} evicted={} [{}]",
            self.items.len(),
            self.evicted_count,
            entries.join(", ")
        )
    }
}

/// Monotonic identifier for a nonblocking background progress operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OperationId(u64);

impl OperationId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Determinate or indeterminate progress mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressMode {
    Indeterminate,
    Determinate { completed: u64, total: u64 },
}

impl ProgressMode {
    /// Returns a clamped 0..=100 percentage for determinate progress, or `None`
    /// for indeterminate progress.
    pub const fn percent(self) -> Option<u8> {
        match self {
            Self::Indeterminate => None,
            Self::Determinate { completed, total } => {
                if total == 0 {
                    Some(0)
                } else if completed >= total {
                    Some(100)
                } else {
                    // Use u128 to avoid overflow on large byte counts.
                    let pct = ((completed as u128) * 100) / (total as u128);
                    Some(pct as u8)
                }
            }
        }
    }
}

/// Outcome of applying an asynchronous update to [`ProgressTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressUpdateOutcome {
    Updated,
    Completed,
    Failed,
    /// The operation was already cancelled, completed or unknown; the late
    /// update was discarded without reviving progress or surfacing errors.
    IgnoredStale,
}

/// One active nonblocking progress indicator entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgressOperation {
    id: OperationId,
    label: &'static str,
    detail: Option<&'static str>,
    mode: ProgressMode,
    cancellable: bool,
}

impl ProgressOperation {
    pub const fn id(&self) -> OperationId {
        self.id
    }

    pub const fn label(&self) -> &'static str {
        self.label
    }

    pub const fn detail(&self) -> Option<&'static str> {
        self.detail
    }

    pub const fn mode(&self) -> ProgressMode {
        self.mode
    }

    pub const fn cancellable(&self) -> bool {
        self.cancellable
    }
}

/// Tracks active nonblocking operations and guards against stale updates after
/// cancellation or completion.
#[derive(Clone, Debug, Default)]
pub struct ProgressTracker {
    active: Vec<ProgressOperation>,
    cancelled: HashSet<OperationId>,
    next_id: u64,
}

impl ProgressTracker {
    pub fn new() -> Self {
        Self {
            active: Vec::new(),
            cancelled: HashSet::new(),
            next_id: 1,
        }
    }

    pub fn active(&self) -> &[ProgressOperation] {
        &self.active
    }

    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    pub fn get(&self, id: OperationId) -> Option<&ProgressOperation> {
        self.active.iter().find(|op| op.id == id)
    }

    pub fn is_cancelled(&self, id: OperationId) -> bool {
        self.cancelled.contains(&id)
    }

    pub fn start(
        &mut self,
        label: &'static str,
        detail: Option<&'static str>,
        mode: ProgressMode,
        cancellable: bool,
    ) -> OperationId {
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = OperationId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.active.push(ProgressOperation {
            id,
            label,
            detail,
            mode,
            cancellable,
        });
        id
    }

    pub fn update(
        &mut self,
        id: OperationId,
        mode: ProgressMode,
        detail: Option<&'static str>,
    ) -> ProgressUpdateOutcome {
        if self.cancelled.contains(&id) {
            return ProgressUpdateOutcome::IgnoredStale;
        }
        let Some(operation) = self.active.iter_mut().find(|op| op.id == id) else {
            return ProgressUpdateOutcome::IgnoredStale;
        };
        operation.mode = mode;
        operation.detail = detail;
        ProgressUpdateOutcome::Updated
    }

    pub fn complete(&mut self, id: OperationId) -> ProgressUpdateOutcome {
        if self.cancelled.contains(&id) {
            return ProgressUpdateOutcome::IgnoredStale;
        }
        let Some(position) = self.active.iter().position(|op| op.id == id) else {
            return ProgressUpdateOutcome::IgnoredStale;
        };
        self.active.remove(position);
        ProgressUpdateOutcome::Completed
    }

    /// Record a failure for `id`. If `id` was already cancelled or completed,
    /// the late failure is ignored and no notification is added.
    pub fn fail(
        &mut self,
        id: OperationId,
        failure: ServiceFailure,
        notifications: &mut NotificationCenter,
    ) -> ProgressUpdateOutcome {
        if self.cancelled.contains(&id) {
            return ProgressUpdateOutcome::IgnoredStale;
        }
        let Some(position) = self.active.iter().position(|op| op.id == id) else {
            return ProgressUpdateOutcome::IgnoredStale;
        };
        self.active.remove(position);
        notifications.push_failure(failure);
        ProgressUpdateOutcome::Failed
    }

    /// Cancel an active cancellable operation immediately. Late updates,
    /// completions or failures for `id` will be ignored.
    pub fn cancel(&mut self, id: OperationId) -> bool {
        let Some(position) = self
            .active
            .iter()
            .position(|op| op.id == id && op.cancellable)
        else {
            return false;
        };
        self.active.remove(position);
        self.cancelled.insert(id);
        true
    }
}

/// Visual tone for a [`ModalDialog`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogTone {
    #[default]
    Standard,
    Destructive,
}

/// State model for a modal confirmation dialog.
///
/// Uses only static allowlisted strings and optional typed [`ServiceFailure`]
/// diagnostics so private user text cannot enter dialog state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogState {
    pub id: &'static str,
    pub title: &'static str,
    pub message: &'static str,
    pub diagnostic: Option<ServiceFailure>,
    pub confirm_label: &'static str,
    pub cancel_label: &'static str,
    pub tone: DialogTone,
}

impl DialogState {
    pub const fn confirm(
        id: &'static str,
        title: &'static str,
        message: &'static str,
        confirm_label: &'static str,
    ) -> Self {
        Self {
            id,
            title,
            message,
            diagnostic: None,
            confirm_label,
            cancel_label: "Cancel",
            tone: DialogTone::Standard,
        }
    }

    pub const fn destructive(
        id: &'static str,
        title: &'static str,
        message: &'static str,
        confirm_label: &'static str,
    ) -> Self {
        Self {
            id,
            title,
            message,
            diagnostic: None,
            confirm_label,
            cancel_label: "Cancel",
            tone: DialogTone::Destructive,
        }
    }

    pub const fn with_diagnostic(mut self, failure: ServiceFailure) -> Self {
        self.diagnostic = Some(failure);
        self
    }

    pub const fn with_cancel_label(mut self, label: &'static str) -> Self {
        self.cancel_label = label;
        self
    }
}

/// Reusable notification / toast banner with repeat badge, redacted diagnostic
/// code, optional Retry action and Dismiss button (also Escape-dismissible).
#[derive(gpui::IntoElement)]
pub struct NotificationBanner {
    theme: Theme,
    id: SharedString,
    item: NotificationItem,
    retry_focus: Option<FocusHandle>,
    dismiss_focus: Option<FocusHandle>,
    on_retry: Option<ClickListener>,
    on_dismiss: Option<ClickListener>,
}

impl NotificationBanner {
    pub fn new(theme: Theme, id: impl Into<SharedString>, item: NotificationItem) -> Self {
        Self {
            theme,
            id: id.into(),
            item,
            retry_focus: None,
            dismiss_focus: None,
            on_retry: None,
            on_dismiss: None,
        }
    }

    pub fn retry_focus(mut self, focus: FocusHandle) -> Self {
        self.retry_focus = Some(focus);
        self
    }

    pub fn dismiss_focus(mut self, focus: FocusHandle) -> Self {
        self.dismiss_focus = Some(focus);
        self
    }

    pub fn on_retry(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_retry = Some(Rc::new(listener));
        self
    }

    pub fn on_dismiss(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Rc::new(listener));
        self
    }
}

impl RenderOnce for NotificationBanner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let accent = match self.item.severity {
            NotificationSeverity::Error => palette.danger,
            NotificationSeverity::Warning => palette.warning,
            NotificationSeverity::Success => palette.text_accent,
            NotificationSeverity::Info => palette.border_focus,
        };
        let retry_id = SharedString::from(format!("{}-retry", self.id));
        let dismiss_id = SharedString::from(format!("{}-dismiss", self.id));
        let count_id = SharedString::from(format!("{}-count", self.id));
        let code_id = SharedString::from(format!("{}-code", self.id));
        let occurrences = self.item.occurrences;
        let diagnostic_line = self.item.diagnostic_line();
        let retry_action = self.item.retry_action;
        let dismissible = self.item.dismissible;
        let escape_dismiss = self.on_dismiss.clone();

        let retry_button = retry_action.and_then(|action| {
            let listener = self.on_retry?;
            let focus = self
                .retry_focus
                .unwrap_or_else(|| cx.focus_handle().tab_stop(true));
            Some(
                Button::new(theme, retry_id, action.label(), focus)
                    .variant(ButtonVariant::Primary)
                    .on_click(move |event, window, cx| listener(event, window, cx)),
            )
        });

        let dismiss_button = if dismissible {
            self.on_dismiss.map(|listener| {
                let focus = self
                    .dismiss_focus
                    .unwrap_or_else(|| cx.focus_handle().tab_stop(true));
                Button::new(theme, dismiss_id, "Dismiss", focus)
                    .variant(ButtonVariant::Secondary)
                    .on_click(move |event, window, cx| listener(event, window, cx))
            })
        } else {
            None
        };

        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .flex()
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(theme.spacing.md))
            .p(px(theme.spacing.md))
            .rounded(px(theme.radii.panel))
            .border_1()
            .border_color(accent)
            .bg(palette.surface)
            .when(dismissible, |banner| {
                banner.on_key_down(move |event: &KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if !event.is_held
                        && !key.modifiers.modified()
                        && key.key.as_str() == "escape"
                        && let Some(listener) = &escape_dismiss
                    {
                        cx.stop_propagation();
                        listener(&ClickEvent::default(), window, cx);
                    }
                })
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(theme.spacing.xs))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_wrap()
                            .gap(px(theme.spacing.sm))
                            .child(
                                div()
                                    .flex_none()
                                    .text_token(theme.typography.label)
                                    .text_color(accent)
                                    .child(self.item.severity.badge()),
                            )
                            .child(
                                div()
                                    .text_token(theme.typography.label)
                                    .text_color(palette.text_primary)
                                    .child(self.item.title),
                            )
                            .when(occurrences > 1, |row| {
                                row.child(
                                    div()
                                        .id(count_id.clone())
                                        .debug_selector(selector(&count_id))
                                        .px(px(theme.spacing.xs))
                                        .py(px(theme.spacing.xxs))
                                        .rounded(px(theme.radii.pill))
                                        .border_1()
                                        .border_color(accent)
                                        .text_token(theme.typography.caption)
                                        .text_color(accent)
                                        .child(format!("×{occurrences}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_token(theme.typography.small)
                            .text_color(palette.text_secondary)
                            .whitespace_normal()
                            .child(self.item.message),
                    )
                    .when_some(diagnostic_line, |col, line| {
                        col.child(
                            div()
                                .id(code_id.clone())
                                .debug_selector(selector(&code_id))
                                .text_token(theme.typography.caption)
                                .text_color(palette.text_secondary)
                                .child(line),
                        )
                    }),
            )
            .when(
                retry_button.is_some() || dismiss_button.is_some(),
                |banner| {
                    banner.child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_row()
                            .items_center()
                            .gap(px(theme.spacing.xs))
                            .when_some(retry_button, |actions, button| actions.child(button))
                            .when_some(dismiss_button, |actions, button| actions.child(button)),
                    )
                },
            )
    }
}

/// Reusable inline error state card built directly from an allowlisted
/// [`ServiceFailure`].
#[derive(gpui::IntoElement)]
pub struct ErrorStateCard {
    theme: Theme,
    id: SharedString,
    failure: ServiceFailure,
    occurrences: usize,
    retry_focus: Option<FocusHandle>,
    dismiss_focus: Option<FocusHandle>,
    on_retry: Option<ClickListener>,
    on_dismiss: Option<ClickListener>,
}

impl ErrorStateCard {
    pub fn new(theme: Theme, id: impl Into<SharedString>, failure: ServiceFailure) -> Self {
        Self {
            theme,
            id: id.into(),
            failure,
            occurrences: 1,
            retry_focus: None,
            dismiss_focus: None,
            on_retry: None,
            on_dismiss: None,
        }
    }

    pub fn occurrences(mut self, occurrences: usize) -> Self {
        self.occurrences = occurrences.max(1);
        self
    }

    pub fn retry_focus(mut self, focus: FocusHandle) -> Self {
        self.retry_focus = Some(focus);
        self
    }

    pub fn dismiss_focus(mut self, focus: FocusHandle) -> Self {
        self.dismiss_focus = Some(focus);
        self
    }

    pub fn on_retry(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_retry = Some(Rc::new(listener));
        self
    }

    pub fn on_dismiss(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_dismiss = Some(Rc::new(listener));
        self
    }
}

impl RenderOnce for ErrorStateCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut center = NotificationCenter::new(1);
        for _ in 0..self.occurrences {
            center.push_failure(self.failure);
        }
        let item = center
            .items()
            .first()
            .cloned()
            .expect("error card always produces one item");
        let mut banner = NotificationBanner::new(self.theme, self.id, item);
        if let Some(focus) = self.retry_focus {
            banner = banner.retry_focus(focus);
        }
        if let Some(focus) = self.dismiss_focus {
            banner = banner.dismiss_focus(focus);
        }
        if let Some(listener) = self.on_retry {
            banner = banner.on_retry(move |event, window, cx| listener(event, window, cx));
        }
        if let Some(listener) = self.on_dismiss {
            banner = banner.on_dismiss(move |event, window, cx| listener(event, window, cx));
        }
        banner.render(window, cx)
    }
}

/// Nonblocking determinate or indeterminate progress indicator with optional
/// Cancel action.
#[derive(gpui::IntoElement)]
pub struct ProgressIndicator {
    theme: Theme,
    id: SharedString,
    operation: ProgressOperation,
    cancel_focus: Option<FocusHandle>,
    on_cancel: Option<ClickListener>,
}

impl ProgressIndicator {
    pub fn new(theme: Theme, id: impl Into<SharedString>, operation: ProgressOperation) -> Self {
        Self {
            theme,
            id: id.into(),
            operation,
            cancel_focus: None,
            on_cancel: None,
        }
    }

    pub fn cancel_focus(mut self, focus: FocusHandle) -> Self {
        self.cancel_focus = Some(focus);
        self
    }

    pub fn on_cancel(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_cancel = Some(Rc::new(listener));
        self
    }
}

impl RenderOnce for ProgressIndicator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let bar_id = SharedString::from(format!("{}-bar", self.id));
        let cancel_id = SharedString::from(format!("{}-cancel", self.id));
        let percent = self.operation.mode.percent();
        let status_text = match percent {
            Some(pct) => SharedString::from(format!("{pct}%")),
            None => SharedString::new_static("Working…"),
        };

        let cancel_button = if self.operation.cancellable {
            self.on_cancel.map(|listener| {
                let focus = self
                    .cancel_focus
                    .unwrap_or_else(|| cx.focus_handle().tab_stop(true));
                Button::new(theme, cancel_id, "Cancel", focus)
                    .variant(ButtonVariant::Secondary)
                    .on_click(move |event, window, cx| listener(event, window, cx))
            })
        } else {
            None
        };

        let fill_fraction = match percent {
            Some(pct) => (pct as f32) / 100.0,
            None => 0.35,
        };

        div()
            .id(self.id.clone())
            .debug_selector(selector(&self.id))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(theme.spacing.md))
            .p(px(theme.spacing.md))
            .rounded(px(theme.radii.panel))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(theme.spacing.xs))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(theme.spacing.sm))
                            .child(
                                div()
                                    .text_token(theme.typography.label)
                                    .text_color(palette.text_primary)
                                    .child(self.operation.label),
                            )
                            .child(
                                div()
                                    .text_token(theme.typography.caption)
                                    .text_color(palette.text_accent)
                                    .child(status_text),
                            ),
                    )
                    .when_some(self.operation.detail, |col, detail| {
                        col.child(
                            div()
                                .text_token(theme.typography.small)
                                .text_color(palette.text_secondary)
                                .whitespace_normal()
                                .child(detail),
                        )
                    })
                    .child(
                        div()
                            .id(bar_id.clone())
                            .debug_selector(selector(&bar_id))
                            .w_full()
                            .h(px(6.))
                            .rounded(px(theme.radii.pill))
                            .bg(palette.canvas)
                            .border_1()
                            .border_color(palette.border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fill_fraction))
                                    .rounded(px(theme.radii.pill))
                                    .bg(palette.accent),
                            ),
                    ),
            )
            .when_some(cancel_button, |row, button| {
                row.child(div().flex_none().child(button))
            })
    }
}

/// Modal confirmation dialog with backdrop scrim, Escape dismissal, and
/// keyboard-activatable Confirm / Cancel buttons.
#[derive(gpui::IntoElement)]
pub struct ModalDialog {
    theme: Theme,
    state: DialogState,
    confirm_focus: FocusHandle,
    cancel_focus: FocusHandle,
    on_confirm: Option<ClickListener>,
    on_cancel: Option<ClickListener>,
}

impl ModalDialog {
    pub fn new(
        theme: Theme,
        state: DialogState,
        confirm_focus: FocusHandle,
        cancel_focus: FocusHandle,
    ) -> Self {
        Self {
            theme,
            state,
            confirm_focus,
            cancel_focus,
            on_confirm: None,
            on_cancel: None,
        }
    }

    pub fn on_confirm(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_confirm = Some(Rc::new(listener));
        self
    }

    pub fn on_cancel(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_cancel = Some(Rc::new(listener));
        self
    }
}

impl RenderOnce for ModalDialog {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let backdrop_id = SharedString::from(format!("{}-backdrop", self.state.id));
        let card_id = SharedString::from(format!("{}-card", self.state.id));
        let confirm_id = SharedString::from(format!("{}-confirm", self.state.id));
        let cancel_id = SharedString::from(format!("{}-cancel", self.state.id));
        let code_id = SharedString::from(format!("{}-code", self.state.id));

        let confirm_variant = match self.state.tone {
            DialogTone::Standard => ButtonVariant::Primary,
            DialogTone::Destructive => ButtonVariant::Destructive,
        };
        let border_color = match self.state.tone {
            DialogTone::Standard => palette.border_focus,
            DialogTone::Destructive => palette.danger,
        };
        let scrim = gpui::rgba(0x0000_0066);

        let backdrop_cancel = self.on_cancel.clone();
        let key_cancel = self.on_cancel.clone();
        let button_cancel = self.on_cancel;
        let button_confirm = self.on_confirm;

        let mut cancel_button =
            Button::new(theme, cancel_id, self.state.cancel_label, self.cancel_focus)
                .variant(ButtonVariant::Secondary);
        if let Some(listener) = button_cancel {
            cancel_button =
                cancel_button.on_click(move |event, window, cx| listener(event, window, cx));
        }

        let mut confirm_button = Button::new(
            theme,
            confirm_id,
            self.state.confirm_label,
            self.confirm_focus,
        )
        .variant(confirm_variant);
        if let Some(listener) = button_confirm {
            confirm_button =
                confirm_button.on_click(move |event, window, cx| listener(event, window, cx));
        }

        div()
            .id(backdrop_id.clone())
            .debug_selector(selector(&backdrop_id))
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p(px(theme.spacing.xl))
            .bg(scrim)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if let Some(listener) = &backdrop_cancel {
                    listener(&ClickEvent::default(), window, cx);
                }
            })
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if !event.is_held
                    && !key.modifiers.modified()
                    && key.key.as_str() == "escape"
                    && let Some(listener) = &key_cancel
                {
                    cx.stop_propagation();
                    listener(&ClickEvent::default(), window, cx);
                }
            })
            .child(
                div()
                    .id(card_id.clone())
                    .debug_selector(selector(&card_id))
                    .flex()
                    .flex_col()
                    .w(px(420.))
                    .max_w_full()
                    .gap(px(theme.spacing.md))
                    .p(px(theme.spacing.lg))
                    .rounded(px(theme.radii.panel))
                    .border_1()
                    .border_color(border_color)
                    .bg(palette.surface)
                    // Stop backdrop click-through when interacting inside the dialog card.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .text_token(theme.typography.heading)
                            .text_color(palette.text_primary)
                            .child(self.state.title),
                    )
                    .child(
                        div()
                            .text_token(theme.typography.body)
                            .text_color(palette.text_secondary)
                            .whitespace_normal()
                            .child(self.state.message),
                    )
                    .when_some(self.state.diagnostic, |card, failure| {
                        card.child(
                            div()
                                .id(code_id.clone())
                                .debug_selector(selector(&code_id))
                                .text_token(theme.typography.caption)
                                .text_color(palette.text_secondary)
                                .child(failure.diagnostic_line()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap(px(theme.spacing.sm))
                            .child(cancel_button)
                            .child(confirm_button),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AppContext, Bounds, Context, Entity, Point, Render, Size, TestAppContext,
        VisualTestContext, WindowBounds, WindowOptions,
    };
    use voxa_core::AppState;

    #[test]
    fn repeated_errors_deduplicate_count_and_bound_stack_without_private_text() {
        let mut center = NotificationCenter::new(2);
        let mut state = AppState::default();
        let session = state.begin_recording().unwrap();
        let first = center.push_failure(ServiceFailure::from_app_error(
            AppError::WorkerUnavailable,
            Some(session),
        ));
        let second = center.push_failure(ServiceFailure::from_app_error(
            AppError::WorkerUnavailable,
            Some(session),
        ));
        let third = center.push_failure(ServiceFailure::from_app_error(
            AppError::WorkerUnavailable,
            Some(session),
        ));
        assert_eq!(first, second);
        assert_eq!(second, third);
        assert_eq!(center.len(), 1);
        assert_eq!(center.topmost().unwrap().occurrences(), 3);
        assert_eq!(
            center.topmost().unwrap().retry_action(),
            Some(RetryAction::ReloadModel)
        );

        // Stacking cap evicts older non-error notices first, then oldest error.
        center.push_notice(
            NotificationSeverity::Info,
            "model_cached",
            "Model ready",
            "Selected model is available offline.",
        );
        assert_eq!(center.len(), 2);
        center.push_failure(ServiceFailure::ModelDownloadFailed);
        assert_eq!(center.len(), 2);
        assert_eq!(center.evicted_count(), 1);
        assert!(
            center
                .items()
                .iter()
                .all(|item| item.severity() == NotificationSeverity::Error)
        );

        // DeliveryBlocked intentionally has no automatic retry action.
        let blocked = ServiceFailure::from_app_error(AppError::DeliveryBlocked, Some(session));
        assert_eq!(blocked.retry_action(), None);
        center.push_failure(blocked);
        assert_eq!(center.len(), 2);
        assert_eq!(center.evicted_count(), 2);

        let summary = center.diagnostic_summary();
        assert!(summary.contains("delivery_blocked"));
        assert!(summary.contains("evicted=2"));
    }

    #[test]
    fn private_transcript_events_never_enter_failures_or_diagnostics() {
        let mut state = AppState::default();
        let session = state.begin_recording().unwrap();
        let secret_partial = "my private passphrase alpha-9921";
        let secret_final = "confidential clipboard secret beta-4410";

        let partial = AppEvent::Partial {
            session,
            sequence: 1,
            text: secret_partial.to_owned(),
        };
        let completed = AppEvent::Completed {
            session,
            text: secret_final.to_owned(),
        };
        assert_eq!(ServiceFailure::from_app_event(&partial), None);
        assert_eq!(ServiceFailure::from_app_event(&completed), None);

        let failed = AppEvent::Failed {
            session,
            error: AppError::TranscriptionFailed,
        };
        let failure = ServiceFailure::from_app_event(&failed).expect("failure projected");
        let mut center = NotificationCenter::default();
        center.push_failure(failure);
        let debug_text = format!(
            "{failure:?} {failure} {} {:?}",
            center.diagnostic_summary(),
            center.items()
        );
        assert!(!debug_text.contains(secret_partial));
        assert!(!debug_text.contains(secret_final));
        assert!(debug_text.contains("transcription_failed"));
    }

    #[test]
    fn progress_cancellation_clears_operation_and_ignores_stale_updates_and_errors() {
        let mut tracker = ProgressTracker::new();
        let mut notifications = NotificationCenter::default();

        let op = tracker.start(
            "Downloading Whisper Base",
            Some("Verifying model files…"),
            ProgressMode::Determinate {
                completed: 25,
                total: 100,
            },
            true,
        );
        assert_eq!(tracker.get(op).unwrap().mode().percent(), Some(25));

        assert_eq!(
            tracker.update(
                op,
                ProgressMode::Determinate {
                    completed: 60,
                    total: 100,
                },
                Some("Downloading weights…"),
            ),
            ProgressUpdateOutcome::Updated
        );
        assert_eq!(tracker.get(op).unwrap().mode().percent(), Some(60));

        // Cancel clears immediately.
        assert!(tracker.cancel(op));
        assert!(tracker.is_cancelled(op));
        assert!(tracker.is_empty());
        assert!(!tracker.cancel(op));

        // Late progress, completion, and failure for the cancelled ID are ignored.
        assert_eq!(
            tracker.update(
                op,
                ProgressMode::Determinate {
                    completed: 90,
                    total: 100,
                },
                None,
            ),
            ProgressUpdateOutcome::IgnoredStale
        );
        assert_eq!(tracker.complete(op), ProgressUpdateOutcome::IgnoredStale);
        assert_eq!(
            tracker.fail(op, ServiceFailure::ModelDownloadFailed, &mut notifications),
            ProgressUpdateOutcome::IgnoredStale
        );
        assert!(tracker.is_empty());
        assert!(notifications.is_empty());

        // Non-cancellable indeterminate operation cannot be cancelled, but can fail.
        let op2 = tracker.start(
            "Finalizing recording",
            None,
            ProgressMode::Indeterminate,
            false,
        );
        assert_eq!(tracker.get(op2).unwrap().mode().percent(), None);
        assert!(!tracker.cancel(op2));
        assert_eq!(
            tracker.fail(
                op2,
                ServiceFailure::from_app_error(AppError::TranscriptionFailed, None),
                &mut notifications,
            ),
            ProgressUpdateOutcome::Failed
        );
        assert!(tracker.is_empty());
        assert_eq!(notifications.len(), 1);
    }

    struct FeedbackHarness {
        theme: Theme,
        notifications: NotificationCenter,
        progress: ProgressTracker,
        dialog: Option<DialogState>,
        retries: usize,
        confirmations: usize,
        dismissals: usize,
        cancellations: usize,
        retry_focus: FocusHandle,
        dismiss_focus: FocusHandle,
        cancel_progress_focus: FocusHandle,
        dialog_confirm_focus: FocusHandle,
        dialog_cancel_focus: FocusHandle,
    }

    impl FeedbackHarness {
        fn new(cx: &mut Context<Self>) -> Self {
            Self {
                theme: Theme::light(),
                notifications: NotificationCenter::default(),
                progress: ProgressTracker::new(),
                dialog: None,
                retries: 0,
                confirmations: 0,
                dismissals: 0,
                cancellations: 0,
                retry_focus: cx.focus_handle().tab_stop(true),
                dismiss_focus: cx.focus_handle().tab_stop(true),
                cancel_progress_focus: cx.focus_handle().tab_stop(true),
                dialog_confirm_focus: cx.focus_handle().tab_stop(true),
                dialog_cancel_focus: cx.focus_handle().tab_stop(true),
            }
        }
    }

    impl Render for FeedbackHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = self.theme;
            let topmost = self.notifications.topmost().cloned();
            let active_op = self.progress.active().first().copied();
            let dialog = self.dialog;

            div()
                .id("feedback-harness")
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(theme.spacing.md))
                .p(px(theme.spacing.lg))
                .bg(theme.palette.canvas)
                .when_some(topmost, |root, item| {
                    let id = item.id();
                    root.child(
                        NotificationBanner::new(theme, "harness-banner", item)
                            .retry_focus(self.retry_focus.clone())
                            .dismiss_focus(self.dismiss_focus.clone())
                            .on_retry(cx.listener(move |this, _, _, cx| {
                                this.retries += 1;
                                this.notifications.dismiss(id);
                                cx.notify();
                            }))
                            .on_dismiss(cx.listener(move |this, _, _, cx| {
                                if this.notifications.dismiss(id) {
                                    this.dismissals += 1;
                                }
                                cx.notify();
                            })),
                    )
                })
                .when_some(active_op, |root, op| {
                    let op_id = op.id();
                    root.child(
                        ProgressIndicator::new(theme, "harness-progress", op)
                            .cancel_focus(self.cancel_progress_focus.clone())
                            .on_cancel(cx.listener(move |this, _, _, cx| {
                                if this.progress.cancel(op_id) {
                                    this.cancellations += 1;
                                }
                                cx.notify();
                            })),
                    )
                })
                .when_some(dialog, |root, state| {
                    root.child(
                        ModalDialog::new(
                            theme,
                            state,
                            self.dialog_confirm_focus.clone(),
                            self.dialog_cancel_focus.clone(),
                        )
                        .on_confirm(cx.listener(|this, _, _, cx| {
                            this.confirmations += 1;
                            this.dialog = None;
                            cx.notify();
                        }))
                        .on_cancel(cx.listener(|this, _, _, cx| {
                            this.dismissals += 1;
                            this.dialog = None;
                            cx.notify();
                        })),
                    )
                })
        }
    }

    fn open_harness(cx: &mut TestAppContext) -> (Entity<FeedbackHarness>, VisualTestContext) {
        let bounds = Bounds::new(Point::default(), Size::new(px(640.), px(480.)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(FeedbackHarness::new),
                )
            })
            .expect("harness window opens");
        let view = handle.root(cx).expect("harness root");
        let visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        (view, visual)
    }

    #[gpui::test]
    fn banner_retry_and_escape_dismissal_work_with_pointer_and_keyboard(cx: &mut TestAppContext) {
        let (view, mut visual) = open_harness(cx);
        visual.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.notifications
                    .push_failure(ServiceFailure::from_app_error(
                        AppError::WorkerUnavailable,
                        None,
                    ));
                this.notifications
                    .push_failure(ServiceFailure::from_app_error(
                        AppError::WorkerUnavailable,
                        None,
                    ));
                cx.notify();
            });
            let _ = window.draw(cx);
        });

        assert!(visual.debug_bounds("harness-banner").is_some());
        assert!(visual.debug_bounds("harness-banner-count").is_some());
        assert!(visual.debug_bounds("harness-banner-code").is_some());

        // Retry button clicks and dismisses the failure.
        let retry = visual
            .debug_bounds("harness-banner-retry")
            .expect("retry button")
            .center();
        visual.simulate_click(retry, Default::default());
        visual.update(|_, cx| {
            let harness = view.read(cx);
            assert_eq!(harness.retries, 1);
            assert!(harness.notifications.is_empty());
        });

        // Push another failure, focus Dismiss, and press Escape to dismiss.
        visual.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.notifications
                    .push_failure(ServiceFailure::ModelDownloadFailed);
                this.dismiss_focus.focus(window);
                cx.notify();
            });
            let _ = window.draw(cx);
        });
        visual.simulate_keystrokes("escape");
        visual.update(|_, cx| {
            let harness = view.read(cx);
            assert_eq!(harness.dismissals, 1);
            assert!(harness.notifications.is_empty());
        });
    }

    #[gpui::test]
    fn modal_dialog_supports_escape_dismissal_and_enter_confirmation(cx: &mut TestAppContext) {
        let (view, mut visual) = open_harness(cx);
        let state = DialogState::destructive(
            "harness-dialog",
            "Remove model?",
            "Removing this model deletes its local files. You can download it again later.",
            "Remove",
        )
        .with_diagnostic(ServiceFailure::ModelDownloadFailed);

        visual.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.dialog = Some(state);
                this.dialog_cancel_focus.focus(window);
                cx.notify();
            });
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("harness-dialog-card").is_some());
        assert!(visual.debug_bounds("harness-dialog-code").is_some());

        // Escape dismisses without confirming.
        visual.simulate_keystrokes("escape");
        visual.update(|_, cx| {
            let harness = view.read(cx);
            assert!(harness.dialog.is_none());
            assert_eq!(harness.dismissals, 1);
            assert_eq!(harness.confirmations, 0);
        });

        // Reopen, focus Confirm, press Enter to confirm.
        visual.update(|window, cx| {
            view.update(cx, |this, cx| {
                this.dialog = Some(state);
                this.dialog_confirm_focus.focus(window);
                cx.notify();
            });
            let _ = window.draw(cx);
        });
        visual.simulate_keystrokes("enter");
        visual.update(|_, cx| {
            let harness = view.read(cx);
            assert!(harness.dialog.is_none());
            assert_eq!(harness.confirmations, 1);
        });
    }

    #[gpui::test]
    fn progress_indicator_cancels_and_stays_nonblocking(cx: &mut TestAppContext) {
        let (view, mut visual) = open_harness(cx);
        let op = visual.update(|window, cx| {
            let op = view.update(cx, |this, cx| {
                let op = this.progress.start(
                    "Downloading Parakeet English",
                    Some("42% complete"),
                    ProgressMode::Determinate {
                        completed: 42,
                        total: 100,
                    },
                    true,
                );
                cx.notify();
                op
            });
            let _ = window.draw(cx);
            op
        });

        assert!(visual.debug_bounds("harness-progress").is_some());
        assert!(visual.debug_bounds("harness-progress-bar").is_some());

        let cancel = visual
            .debug_bounds("harness-progress-cancel")
            .expect("cancel button")
            .center();
        visual.simulate_click(cancel, Default::default());
        visual.update(|_, cx| {
            let harness = view.read(cx);
            assert_eq!(harness.cancellations, 1);
            assert!(harness.progress.is_empty());
            assert!(harness.progress.is_cancelled(op));
        });
    }
}
