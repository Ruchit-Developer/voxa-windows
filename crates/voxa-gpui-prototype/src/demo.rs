//! Interactive component gallery for the reusable GPUI controls.
//!
//! The demo isolates draft state only: editing a field or clicking a button
//! never changes preferences, playback, files or the application core. It
//! exercises disabled, focused, invalid, busy, open and validation states in
//! both system appearances and is reachable from the sidebar as Components.

use crate::{
    a11y::{AccessibilityNode, AccessibleRole, AccessibleState},
    controls::{
        Button, ButtonVariant, Select, SelectOptionClick, TextField, TextFieldState, Toggle,
        ValidationMessage,
    },
    feedback::{
        DialogState, ErrorStateCard, ModalDialog, NotificationBanner, NotificationCenter,
        ProgressIndicator, ProgressMode, ProgressTracker, ServiceFailure,
    },
    theme::{StyledText, Theme},
};
use gpui::{ClickEvent, Context, FocusHandle, Render, SharedString, Window, div, prelude::*, px};
use voxa_core::AppError;

pub struct ComponentDemo {
    theme: Theme,
    name: TextFieldState,
    email: TextFieldState,
    disabled_field: TextFieldState,
    busy_field: TextFieldState,
    live_transcription: bool,
    disabled_toggle: bool,
    busy_toggle: bool,
    select_model: Option<usize>,
    select_model_open: bool,
    select_disabled: Option<usize>,
    select_busy: Option<usize>,
    select_invalid: Option<usize>,
    select_invalid_open: bool,
    button_clicks: usize,
    name_focus: FocusHandle,
    button_primary_focus: FocusHandle,
    button_secondary_focus: FocusHandle,
    button_disabled_focus: FocusHandle,
    button_busy_focus: FocusHandle,
    email_focus: FocusHandle,
    disabled_field_focus: FocusHandle,
    busy_field_focus: FocusHandle,
    toggle_live_focus: FocusHandle,
    toggle_disabled_focus: FocusHandle,
    toggle_busy_focus: FocusHandle,
    select_model_focus: FocusHandle,
    select_disabled_focus: FocusHandle,
    select_busy_focus: FocusHandle,
    select_invalid_focus: FocusHandle,
    notifications: NotificationCenter,
    progress: ProgressTracker,
    dialog: Option<DialogState>,
    dialog_return_focus: Option<FocusHandle>,
    show_error_card: bool,
    feedback_retries: usize,
    dialog_confirmations: usize,
    feedback_fail_focus: FocusHandle,
    feedback_blocked_focus: FocusHandle,
    feedback_progress_focus: FocusHandle,
    feedback_dialog_focus: FocusHandle,
    dialog_confirm_focus: FocusHandle,
    dialog_cancel_focus: FocusHandle,
}

impl ComponentDemo {
    pub fn new(theme: Theme, cx: &mut Context<Self>) -> Self {
        let active_focus = |cx: &mut Context<Self>| cx.focus_handle().tab_stop(true);
        let name_focus = active_focus(cx);
        let button_primary_focus = active_focus(cx);
        let button_secondary_focus = active_focus(cx);
        let button_disabled_focus = cx.focus_handle().tab_stop(false);
        let button_busy_focus = cx.focus_handle().tab_stop(false);
        let email_focus = active_focus(cx);
        let disabled_field_focus = cx.focus_handle().tab_stop(false);
        let busy_field_focus = cx.focus_handle().tab_stop(false);
        let toggle_live_focus = active_focus(cx);
        let toggle_disabled_focus = cx.focus_handle().tab_stop(false);
        let toggle_busy_focus = cx.focus_handle().tab_stop(false);
        let select_model_focus = active_focus(cx);
        let select_disabled_focus = cx.focus_handle().tab_stop(false);
        let select_busy_focus = cx.focus_handle().tab_stop(false);
        let select_invalid_focus = active_focus(cx);
        let feedback_fail_focus = active_focus(cx);
        let feedback_blocked_focus = active_focus(cx);
        let feedback_progress_focus = active_focus(cx);
        let feedback_dialog_focus = active_focus(cx);
        let dialog_confirm_focus = active_focus(cx);
        let dialog_cancel_focus = active_focus(cx);
        Self {
            theme,
            name: TextFieldState::new("Ada Lovelace"),
            email: TextFieldState::new("not-an-email"),
            disabled_field: TextFieldState::new("Locked workspace"),
            busy_field: TextFieldState::new("ada@example.com"),
            live_transcription: true,
            disabled_toggle: true,
            busy_toggle: false,
            select_model: Some(0),
            select_model_open: false,
            select_disabled: Some(1),
            select_busy: None,
            select_invalid: None,
            select_invalid_open: false,
            button_clicks: 0,
            name_focus,
            button_primary_focus,
            button_secondary_focus,
            button_disabled_focus,
            button_busy_focus,
            email_focus,
            disabled_field_focus,
            busy_field_focus,
            toggle_live_focus,
            toggle_disabled_focus,
            toggle_busy_focus,
            select_model_focus,
            select_disabled_focus,
            select_busy_focus,
            select_invalid_focus,
            notifications: NotificationCenter::default(),
            progress: ProgressTracker::new(),
            dialog: None,
            dialog_return_focus: None,
            show_error_card: true,
            feedback_retries: 0,
            dialog_confirmations: 0,
            feedback_fail_focus,
            feedback_blocked_focus,
            feedback_progress_focus,
            feedback_dialog_focus,
            dialog_confirm_focus,
            dialog_cancel_focus,
        }
    }

    /// Dismiss the active demo dialog or topmost demo notification on Escape.
    pub fn dismiss_active(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dialog.is_some() {
            self.dialog = None;
            if let Some(focus) = self.dialog_return_focus.take() {
                focus.focus(window);
            }
            cx.notify();
            return true;
        }
        if self.notifications.dismiss_topmost().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    /// Focus the first editable control when the demo page becomes active.
    pub fn focus_initial(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_focus.focus(window);
        cx.notify();
    }

    /// Accessibility metadata for every control and message in visual order.
    pub fn accessible_nodes(&self) -> Vec<AccessibilityNode> {
        let active_state = AccessibleState {
            focusable: true,
            ..Default::default()
        };
        let disabled_state = AccessibleState {
            disabled: true,
            ..Default::default()
        };
        let busy_state = AccessibleState {
            busy: true,
            ..Default::default()
        };
        vec![
            AccessibilityNode::new("demo-button-primary", AccessibleRole::Button, "Save")
                .state(active_state)
                .tab_stop(true),
            AccessibilityNode::new("demo-button-secondary", AccessibleRole::Button, "Cancel")
                .state(active_state)
                .tab_stop(true),
            AccessibilityNode::new(
                "demo-button-destructive-disabled",
                AccessibleRole::Button,
                "Delete",
            )
            .state(disabled_state),
            AccessibilityNode::new(
                "demo-button-primary-busy",
                AccessibleRole::Button,
                "Saving…",
            )
            .state(busy_state),
            AccessibilityNode::new("demo-field-name", AccessibleRole::TextField, "Display name")
                .description("Focused editing works with keyboard and pointer.")
                .state(active_state)
                .tab_stop(true),
            AccessibilityNode::new("demo-field-email", AccessibleRole::TextField, "Email")
                .description("Enter a valid email address.")
                .state(AccessibleState {
                    focusable: true,
                    invalid: true,
                    ..Default::default()
                })
                .tab_stop(true),
            AccessibilityNode::new(
                "demo-field-disabled",
                AccessibleRole::TextField,
                "Workspace",
            )
            .state(disabled_state),
            AccessibilityNode::new("demo-field-busy", AccessibleRole::TextField, "Availability")
                .state(busy_state),
            AccessibilityNode::new(
                "demo-toggle-live",
                AccessibleRole::Switch,
                "Live transcription",
            )
            .state(AccessibleState {
                focusable: true,
                checked: Some(self.live_transcription),
                ..Default::default()
            })
            .tab_stop(true),
            AccessibilityNode::new(
                "demo-toggle-disabled",
                AccessibleRole::Switch,
                "Sound cues (disabled)",
            )
            .state(AccessibleState {
                disabled: true,
                checked: Some(self.disabled_toggle),
                ..Default::default()
            }),
            AccessibilityNode::new("demo-toggle-busy", AccessibleRole::Switch, "Model sync").state(
                AccessibleState {
                    busy: true,
                    checked: Some(self.busy_toggle),
                    ..Default::default()
                },
            ),
            AccessibilityNode::new(
                "demo-select-model",
                AccessibleRole::ComboBox,
                "Speech model",
            )
            .state(AccessibleState {
                focusable: true,
                expanded: Some(self.select_model_open),
                ..Default::default()
            })
            .tab_stop(true),
            AccessibilityNode::new("demo-select-invalid", AccessibleRole::ComboBox, "Language")
                .description("Choose a language before importing.")
                .state(AccessibleState {
                    focusable: true,
                    invalid: true,
                    expanded: Some(self.select_invalid_open),
                    ..Default::default()
                })
                .tab_stop(true),
            AccessibilityNode::new(
                "demo-select-disabled",
                AccessibleRole::ComboBox,
                "Output device (disabled)",
            )
            .state(AccessibleState {
                disabled: true,
                expanded: Some(false),
                ..Default::default()
            }),
            AccessibilityNode::new(
                "demo-select-busy",
                AccessibleRole::ComboBox,
                "Download source",
            )
            .state(AccessibleState {
                busy: true,
                expanded: Some(false),
                ..Default::default()
            }),
            AccessibilityNode::new(
                "demo-message-error",
                AccessibleRole::Alert,
                "Enter a valid email address.",
            ),
            AccessibilityNode::new(
                "demo-message-warning",
                AccessibleRole::Alert,
                "Playback control is unsupported on this output device.",
            ),
            AccessibilityNode::new(
                "demo-message-hint-secondary",
                AccessibleRole::Status,
                "Changes apply only to new recordings.",
            ),
        ]
    }
}

impl Render for ComponentDemo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let palette = theme.palette;
        let section_title = |title: &'static str| {
            div()
                .text_token(theme.typography.caption)
                .text_color(palette.text_secondary)
                .child(title)
        };
        let panel = |id: &'static str| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .flex()
                .flex_col()
                .gap(px(theme.spacing.sm))
                .p(px(theme.spacing.md))
                .rounded(px(theme.radii.panel))
                .border_1()
                .border_color(palette.border)
                .bg(palette.surface)
        };

        let buttons = panel("demo-section-buttons")
            .child(section_title(
                "Buttons • primary, secondary and destructive; disabled and busy",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(
                        Button::new(
                            theme,
                            "demo-button-primary",
                            "Save",
                            self.button_primary_focus.clone(),
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.button_clicks += 1;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        Button::new(
                            theme,
                            "demo-button-secondary",
                            "Cancel",
                            self.button_secondary_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.button_clicks = 0;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        Button::new(
                            theme,
                            "demo-button-destructive-disabled",
                            "Delete",
                            self.button_disabled_focus.clone(),
                        )
                        .variant(ButtonVariant::Destructive)
                        .disabled(true),
                    )
                    .child(
                        Button::new(
                            theme,
                            "demo-button-primary-busy",
                            "Save changes",
                            self.button_busy_focus.clone(),
                        )
                        .busy(true)
                        .busy_label("Saving…"),
                    ),
            );

        let fields = panel("demo-section-fields")
            .child(section_title(
                "Text fields • focused, invalid, disabled and busy states",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(theme.spacing.md))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(170.))
                            .child(
                                TextField::new(
                                    theme,
                                    "demo-field-name",
                                    self.name.clone(),
                                    self.name_focus.clone(),
                                )
                                .label("Display name")
                                .placeholder("Your name")
                                .on_change(cx.listener(
                                    |this, state: &TextFieldState, _, cx| {
                                        this.name = state.clone();
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(ValidationMessage::hint(
                                theme,
                                "demo-message-hint",
                                "Focused editing works with keyboard and pointer.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(170.))
                            .child(
                                TextField::new(
                                    theme,
                                    "demo-field-email",
                                    self.email.clone(),
                                    self.email_focus.clone(),
                                )
                                .label("Email")
                                .invalid(true)
                                .on_change(cx.listener(
                                    |this, state: &TextFieldState, _, cx| {
                                        this.email = state.clone();
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(ValidationMessage::error(
                                theme,
                                "demo-email-error",
                                "Enter a valid email address.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(170.))
                            .child(
                                TextField::new(
                                    theme,
                                    "demo-field-disabled",
                                    self.disabled_field.clone(),
                                    self.disabled_field_focus.clone(),
                                )
                                .label("Workspace")
                                .disabled(true),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(170.))
                            .child(
                                TextField::new(
                                    theme,
                                    "demo-field-busy",
                                    self.busy_field.clone(),
                                    self.busy_field_focus.clone(),
                                )
                                .label("Availability")
                                .busy(true)
                                .busy_label("Checking…"),
                            ),
                    ),
            );

        let toggles = panel("demo-section-toggles")
            .child(section_title(
                "Toggles • enabled, disabled and busy; Space or Enter activates",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(
                        Toggle::new(
                            theme,
                            "demo-toggle-live",
                            "Live transcription",
                            self.live_transcription,
                            self.toggle_live_focus.clone(),
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.live_transcription = !this.live_transcription;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        Toggle::new(
                            theme,
                            "demo-toggle-disabled",
                            "Sound cues (disabled)",
                            self.disabled_toggle,
                            self.toggle_disabled_focus.clone(),
                        )
                        .disabled(true),
                    )
                    .child(
                        Toggle::new(
                            theme,
                            "demo-toggle-busy",
                            "Model sync",
                            self.busy_toggle,
                            self.toggle_busy_focus.clone(),
                        )
                        .busy(true)
                        .busy_label("Syncing…"),
                    ),
            );

        let selectors = panel("demo-section-selectors")
            .child(section_title(
                "Selectors • open, invalid, disabled and busy; arrows choose when open",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(theme.spacing.md))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(150.))
                            .child(
                                Select::new(
                                    theme,
                                    "demo-select-model",
                                    self.select_model_focus.clone(),
                                )
                                .label("Speech model")
                                .placeholder("Choose a model")
                                .options(["Parakeet English", "Whisper Base", "Whisper Small"])
                                .selected(self.select_model)
                                .expanded(self.select_model_open)
                                .on_toggle(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.select_model_open = !this.select_model_open;
                                    cx.notify();
                                }))
                                .on_select(cx.listener(
                                    |this, event: &SelectOptionClick, _, cx| {
                                        this.select_model = Some(event.index);
                                        this.select_model_open = false;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(150.))
                            .child(
                                Select::new(
                                    theme,
                                    "demo-select-invalid",
                                    self.select_invalid_focus.clone(),
                                )
                                .label("Language")
                                .placeholder("Choose a language")
                                .options(["Auto", "English", "Spanish"])
                                .selected(self.select_invalid)
                                .expanded(self.select_invalid_open)
                                .invalid(true)
                                .on_toggle(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.select_invalid_open = !this.select_invalid_open;
                                    cx.notify();
                                }))
                                .on_select(cx.listener(
                                    |this, event: &SelectOptionClick, _, cx| {
                                        this.select_invalid = Some(event.index);
                                        this.select_invalid_open = false;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(ValidationMessage::error(
                                theme,
                                "demo-select-invalid-error",
                                "Choose a language before importing.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(150.))
                            .child(
                                Select::new(
                                    theme,
                                    "demo-select-disabled",
                                    self.select_disabled_focus.clone(),
                                )
                                .label("Output device (disabled)")
                                .options(["Speakers", "Headphones"])
                                .selected(self.select_disabled)
                                .disabled(true),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(theme.spacing.xs))
                            .flex_1()
                            .min_w(px(150.))
                            .child(
                                Select::new(
                                    theme,
                                    "demo-select-busy",
                                    self.select_busy_focus.clone(),
                                )
                                .label("Download source")
                                .placeholder("Choose a source")
                                .options(["Offline", "Local mirror"])
                                .selected(self.select_busy)
                                .busy(true)
                                .busy_label("Checking…"),
                            ),
                    ),
            );

        let messages = panel("demo-section-messages")
            .child(section_title(
                "Validation messages • error, warning and hint",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.xs))
                    .child(ValidationMessage::error(
                        theme,
                        "demo-message-error",
                        "Enter a valid email address.",
                    ))
                    .child(ValidationMessage::warning(
                        theme,
                        "demo-message-warning",
                        "Playback control is unsupported on this output device.",
                    ))
                    .child(ValidationMessage::hint(
                        theme,
                        "demo-message-hint-secondary",
                        "Changes apply only to new recordings.",
                    )),
            );

        let notifications: Vec<_> = self.notifications.items().to_vec();
        let active_operations: Vec<_> = self.progress.active().to_vec();
        let active_dialog = self.dialog;
        let show_error_card = self.show_error_card;

        let feedback = panel("demo-section-feedback")
            .child(section_title(
                "Feedback • notifications, nonblocking progress, error states and dialogs",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(theme.spacing.sm))
                    .child(
                        Button::new(
                            theme,
                            "demo-feedback-trigger-error",
                            "Simulate worker error",
                            self.feedback_fail_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.notifications
                                .push_failure(ServiceFailure::from_app_error(
                                    AppError::WorkerUnavailable,
                                    None,
                                ));
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            theme,
                            "demo-feedback-trigger-blocked",
                            "Simulate delivery blocked",
                            self.feedback_blocked_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.notifications
                                .push_failure(ServiceFailure::from_app_error(
                                    AppError::DeliveryBlocked,
                                    None,
                                ));
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            theme,
                            "demo-feedback-start-progress",
                            "Start download",
                            self.feedback_progress_focus.clone(),
                        )
                        .variant(ButtonVariant::Secondary)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.progress.start(
                                "Downloading Whisper Base",
                                Some("Verifying checksum offline…"),
                                ProgressMode::Determinate {
                                    completed: 45,
                                    total: 100,
                                },
                                true,
                            );
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            theme,
                            "demo-feedback-open-dialog",
                            "Open confirmation",
                            self.feedback_dialog_focus.clone(),
                        )
                        .variant(ButtonVariant::Destructive)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.dialog_return_focus = window.focused(cx);
                            this.dialog = Some(
                                DialogState::destructive(
                                    "demo-confirm-dialog",
                                    "Remove local model?",
                                    "Removing this model deletes its local files. You can download it again later.",
                                    "Remove",
                                )
                                .with_diagnostic(ServiceFailure::ModelDownloadFailed),
                            );
                            this.dialog_cancel_focus.focus(window);
                            cx.notify();
                        })),
                    ),
            )
            .children(notifications.into_iter().map(|item| {
                let id = item.id();
                let banner_id = format!("demo-notification-{}", id.get());
                let retry_action = item.retry_action();
                let mut banner = NotificationBanner::new(theme, banner_id, item).on_dismiss(
                    cx.listener(move |this, _, _, cx| {
                        this.notifications.dismiss(id);
                        cx.notify();
                    }),
                );
                if retry_action.is_some() {
                    banner = banner.on_retry(cx.listener(move |this, _, _, cx| {
                        this.feedback_retries += 1;
                        this.notifications.dismiss(id);
                        cx.notify();
                    }));
                }
                banner
            }))
            .children(active_operations.into_iter().map(|operation| {
                let op_id = operation.id();
                let progress_id = format!("demo-progress-{}", op_id.get());
                ProgressIndicator::new(theme, progress_id, operation).on_cancel(cx.listener(
                    move |this, _, _, cx| {
                        this.progress.cancel(op_id);
                        cx.notify();
                    },
                ))
            }))
            .when(show_error_card, |section| {
                section.child(
                    ErrorStateCard::new(
                        theme,
                        "demo-error-card",
                        ServiceFailure::ModelDownloadFailed,
                    )
                    .on_retry(cx.listener(|this, _, _, cx| {
                        this.feedback_retries += 1;
                        this.show_error_card = false;
                        cx.notify();
                    }))
                    .on_dismiss(cx.listener(|this, _, _, cx| {
                        this.show_error_card = false;
                        cx.notify();
                    })),
                )
            });

        let click_count = if self.button_clicks == 0 {
            SharedString::new_static("No primary button clicks yet")
        } else if self.button_clicks == 1 {
            SharedString::new_static("Primary button clicked once")
        } else {
            SharedString::from(format!(
                "Primary button clicked {} times",
                self.button_clicks
            ))
        };

        let _ = window;
        div()
            .id("voxa-component-demo")
            .debug_selector(|| "voxa-component-demo".to_owned())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .gap(px(theme.spacing.md))
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme.spacing.sm))
                    .child(
                        div()
                            .text_token(theme.typography.small)
                            .text_color(palette.text_secondary)
                            .child("Preview only • component drafts are discarded when you close this window."),
                    )
                    .child(
                        div()
                            .id("demo-button-status")
                            .debug_selector(|| "demo-button-status".to_owned())
                            .text_token(theme.typography.caption)
                            .text_color(palette.text_accent)
                            .child(click_count),
                    ),
            )
            .child(buttons)
            .child(fields)
            .child(toggles)
            .child(selectors)
            .child(messages)
            .child(feedback)
            .when_some(active_dialog, |root, state| {
                root.child(
                    ModalDialog::new(
                        theme,
                        state,
                        self.dialog_confirm_focus.clone(),
                        self.dialog_cancel_focus.clone(),
                    )
                    .on_confirm(cx.listener(|this, _, window, cx| {
                        this.dialog_confirmations += 1;
                        this.dialog = None;
                        if let Some(focus) = this.dialog_return_focus.take() {
                            focus.focus(window);
                        }
                        cx.notify();
                    }))
                    .on_cancel(cx.listener(|this, _, window, cx| {
                        this.dialog = None;
                        if let Some(focus) = this.dialog_return_focus.take() {
                            focus.focus(window);
                        }
                        cx.notify();
                    })),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::AppOwner;
    use crate::controls::ValidationKind;
    use crate::navigation::{Dashboard, bind_keys};
    use crate::theme::ThemeAppearance;
    use gpui::{
        Bounds, KeyDownEvent, Keystroke, Point, Size, TestAppContext, VisualTestContext,
        WindowBounds, WindowOptions, px,
    };

    fn open_demo(
        cx: &mut TestAppContext,
        width: f32,
        height: f32,
    ) -> (gpui::Entity<ComponentDemo>, VisualTestContext) {
        let bounds = Bounds::new(Point::default(), Size::new(px(width), px(height)));
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|cx| ComponentDemo::new(Theme::light(), cx)),
                )
            })
            .expect("component demo window opens");
        let view = handle.root(cx).expect("demo root view");
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        visual.update(|window, cx| {
            view.update(cx, |view, cx| view.focus_initial(window, cx));
            let _ = window.draw(cx);
        });
        (view, visual)
    }

    fn assert_inside(inner: Bounds<gpui::Pixels>, outer: Bounds<gpui::Pixels>, label: &str) {
        assert!(
            inner.origin.x >= outer.origin.x
                && inner.origin.y >= outer.origin.y
                && inner.origin.x + inner.size.width <= outer.origin.x + outer.size.width
                && inner.origin.y + inner.size.height <= outer.origin.y + outer.size.height,
            "{label} {inner:?} is clipped by {outer:?}"
        );
    }

    #[gpui::test]
    fn demo_exercises_focused_invalid_disabled_and_busy_states(cx: &mut TestAppContext) {
        let (view, mut visual) = open_demo(cx, 760., 900.);
        visual.update(|window, cx| {
            let demo = view.read(cx);
            assert!(demo.name_focus.is_focused(window));
            assert_eq!(demo.name.value(), "Ada Lovelace");
        });

        // Primary click increments; disabled and busy buttons ignore clicks.
        let primary = visual.debug_bounds("demo-button-primary").unwrap().center();
        visual.simulate_click(primary, Default::default());
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).button_clicks, 1);
        });
        let disabled = visual
            .debug_bounds("demo-button-destructive-disabled")
            .unwrap()
            .center();
        visual.simulate_click(disabled, Default::default());
        let busy = visual
            .debug_bounds("demo-button-primary-busy")
            .unwrap()
            .center();
        visual.simulate_click(busy, Default::default());
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).button_clicks, 1);
        });
        assert!(visual.debug_bounds("demo-button-status").is_some());

        // Focused field edits from the keyboard, including Space.
        let name_input = visual
            .debug_bounds("demo-field-name-input")
            .unwrap()
            .center();
        visual.simulate_click(name_input, Default::default());
        visual.simulate_keystrokes("x backspace space y");
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).name.value(), "Ada Lovelace y");
        });

        // Invalid field shows its error and is editable; disabled and busy
        // fields reject pointer focus and keyboard edits.
        assert!(visual.debug_bounds("demo-email-error").is_some());
        assert!(visual.debug_bounds("demo-select-invalid-error").is_some());
        let disabled_field = visual
            .debug_bounds("demo-field-disabled-input")
            .unwrap()
            .center();
        visual.simulate_click(disabled_field, Default::default());
        visual.simulate_keystrokes("z");
        let busy_field = visual
            .debug_bounds("demo-field-busy-input")
            .unwrap()
            .center();
        visual.simulate_click(busy_field, Default::default());
        visual.simulate_keystrokes("q");
        visual.update(|window, cx| {
            let demo = view.read(cx);
            assert_eq!(demo.disabled_field.value(), "Locked workspace");
            assert_eq!(demo.busy_field.value(), "ada@example.com");
            assert!(demo.name_focus.is_focused(window));
        });

        // Toggle click and keyboard activation; disabled/busy toggles ignored.
        let live_toggle = visual.debug_bounds("demo-toggle-live").unwrap().center();
        visual.simulate_click(live_toggle, Default::default());
        visual.update(|_, cx| {
            assert!(!view.read(cx).live_transcription);
        });
        visual.simulate_keystrokes("space");
        visual.update(|_, cx| {
            assert!(view.read(cx).live_transcription);
        });
        let disabled_toggle = visual
            .debug_bounds("demo-toggle-disabled")
            .unwrap()
            .center();
        visual.simulate_click(disabled_toggle, Default::default());
        let busy_toggle = visual.debug_bounds("demo-toggle-busy").unwrap().center();
        visual.simulate_click(busy_toggle, Default::default());
        visual.update(|_, cx| {
            let demo = view.read(cx);
            assert!(demo.disabled_toggle);
            assert!(!demo.busy_toggle);
        });

        // Selector opens, option click selects and closes, and keyboard arrows
        // move the selection while open.
        let trigger = visual
            .debug_bounds("demo-select-model-trigger")
            .unwrap()
            .center();
        visual.simulate_click(trigger, Default::default());
        visual.update(|_, cx| {
            assert!(view.read(cx).select_model_open);
        });
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let option = visual
            .debug_bounds("demo-select-model-option-1")
            .unwrap()
            .center();
        visual.simulate_click(option, Default::default());
        visual.update(|window, cx| {
            let demo = view.read(cx);
            assert_eq!(demo.select_model, Some(1));
            assert!(!demo.select_model_open);
            let _ = window.draw(cx);
        });
        // Focus the trigger and operate it with the keyboard.
        let trigger = visual
            .debug_bounds("demo-select-model-trigger")
            .unwrap()
            .center();
        visual.simulate_click(trigger, Default::default());
        visual.simulate_keystrokes("down");
        visual.update(|_, cx| {
            let demo = view.read(cx);
            assert_eq!(demo.select_model, Some(2));
            assert!(!demo.select_model_open);
        });
        let trigger = visual
            .debug_bounds("demo-select-model-trigger")
            .unwrap()
            .center();
        visual.simulate_click(trigger, Default::default());
        visual.simulate_keystrokes("escape");
        visual.update(|_, cx| {
            assert!(!view.read(cx).select_model_open);
        });
        // Invalid selector is usable and reveals its validation message.
        let invalid_trigger = visual
            .debug_bounds("demo-select-invalid-trigger")
            .unwrap()
            .center();
        visual.simulate_click(invalid_trigger, Default::default());
        visual.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let invalid_option = visual
            .debug_bounds("demo-select-invalid-option-1")
            .unwrap()
            .center();
        visual.simulate_click(invalid_option, Default::default());
        visual.update(|_, cx| {
            let demo = view.read(cx);
            assert_eq!(demo.select_invalid, Some(1));
            assert!(!demo.select_invalid_open);
        });
        // Disabled and busy selectors ignore activation.
        let disabled_select = visual
            .debug_bounds("demo-select-disabled-trigger")
            .unwrap()
            .center();
        visual.simulate_click(disabled_select, Default::default());
        let busy_select = visual
            .debug_bounds("demo-select-busy-trigger")
            .unwrap()
            .center();
        visual.simulate_click(busy_select, Default::default());
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).select_disabled, Some(1));
            assert_eq!(view.read(cx).select_busy, None);
        });
        for id in [
            "demo-message-error",
            "demo-message-warning",
            "demo-message-hint",
        ] {
            assert!(visual.debug_bounds(id).is_some(), "missing {id}");
        }

        // Invalid email field accepts edits too.
        let email = visual
            .debug_bounds("demo-field-email-input")
            .unwrap()
            .center();
        visual.simulate_click(email, Default::default());
        visual.simulate_keystrokes("backspace");
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).email.value(), "not-an-emai");
        });
    }

    #[gpui::test]
    fn keyboard_activation_fires_once_for_repeated_key_down(cx: &mut TestAppContext) {
        let (view, mut visual) = open_demo(cx, 760., 900.);
        let primary = visual.debug_bounds("demo-button-primary").unwrap().center();
        visual.simulate_click(primary, Default::default());
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).button_clicks, 1);
        });
        let stroke = Keystroke::parse("enter").unwrap();
        visual.simulate_event(KeyDownEvent {
            keystroke: stroke.clone(),
            is_held: false,
        });
        visual.simulate_event(KeyDownEvent {
            keystroke: stroke.clone(),
            is_held: true,
        });
        visual.update(|_, cx| {
            assert_eq!(view.read(cx).button_clicks, 2);
        });
    }

    #[gpui::test]
    fn validation_kinds_and_compact_layout_fit_without_clipping(cx: &mut TestAppContext) {
        assert_eq!(ValidationKind::Error, ValidationKind::Error);
        cx.update(bind_keys);
        for (width, height) in [(620.0, 530.0), (740.0, 570.0)] {
            let (owner, bridge) = AppOwner::create();
            let bounds = Bounds::new(Point::default(), Size::new(px(width), px(height)));
            let handle = cx
                .update(|cx| {
                    cx.open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(bounds)),
                            ..Default::default()
                        },
                        |window, cx| cx.new(|cx| Dashboard::new(bridge, window, cx)),
                    )
                })
                .expect("dashboard window opens");
            let dashboard = handle.root(cx).expect("dashboard root");
            let mut visual = VisualTestContext::from_window(handle.into(), cx);
            visual.simulate_keystrokes("cmd-shift-c");
            visual.run_until_parked();
            for appearance in [ThemeAppearance::Light, ThemeAppearance::Dark] {
                visual.update(|_, cx| {
                    dashboard.update(cx, |dashboard, cx| {
                        // Dashboard applies the appearance through its demo update.
                        dashboard.apply_appearance(appearance, cx);
                    });
                });
                visual.update(|window, cx| {
                    let _ = window.draw(cx);
                });
                let window_bounds = visual.update(|window, _| window.bounds());
                let content = visual.debug_bounds("voxa-content").expect("content");
                let demo = visual
                    .debug_bounds("voxa-component-demo")
                    .expect("demo root");
                assert_inside(demo, content, "component demo");
                assert!(demo.origin.y >= content.origin.y);
                assert!(demo.origin.x + demo.size.width <= content.origin.x + content.size.width);
                let current = visual.update(|_, cx| dashboard.read(cx).theme().appearance);
                assert_eq!(current, appearance);
                let primary = visual
                    .debug_bounds("demo-button-primary")
                    .expect("primary button");
                assert_inside(primary, demo, "primary button");
                let name = visual
                    .debug_bounds("demo-field-name-input")
                    .expect("name input");
                assert_inside(name, demo, "name input");
                let width_ok = f32::from(window_bounds.size.width) == width;
                let height_ok = f32::from(window_bounds.size.height) == height;
                assert!(width_ok && height_ok);
            }
            drop(owner);
        }
    }

    #[gpui::test]
    fn demo_feedback_exercises_repeated_errors_progress_cancellation_and_dialog(
        cx: &mut TestAppContext,
    ) {
        use crate::feedback::ProgressUpdateOutcome;

        let (view, mut visual) = open_demo(cx, 760., 1400.);

        // Repeated worker errors deduplicate into one notification with a repeat badge.
        let trigger_error = visual
            .debug_bounds("demo-feedback-trigger-error")
            .expect("trigger error button")
            .center();
        visual.simulate_click(trigger_error, Default::default());
        visual.simulate_click(trigger_error, Default::default());
        visual.update(|window, cx| {
            let demo = view.read(cx);
            assert_eq!(demo.notifications.len(), 1);
            assert_eq!(demo.notifications.topmost().unwrap().occurrences(), 2);
            let _ = window.draw(cx);
        });
        let first_id =
            visual.update(|_, cx| view.read(cx).notifications.topmost().unwrap().id().get());
        assert_eq!(first_id, 1);
        assert!(visual.debug_bounds("demo-notification-1-count").is_some());
        let retry = visual
            .debug_bounds("demo-notification-1-retry")
            .expect("retry button")
            .center();
        visual.simulate_click(retry, Default::default());
        visual.update(|_, cx| {
            let demo = view.read(cx);
            assert_eq!(demo.feedback_retries, 1);
            assert!(demo.notifications.is_empty());
        });

        // DeliveryBlocked surfaces a warning with no automatic retry button.
        let trigger_blocked = visual
            .debug_bounds("demo-feedback-trigger-blocked")
            .expect("trigger blocked button")
            .center();
        visual.simulate_click(trigger_blocked, Default::default());
        visual.update(|window, cx| {
            assert_eq!(view.read(cx).notifications.len(), 1);
            let _ = window.draw(cx);
        });
        let blocked_id =
            visual.update(|_, cx| view.read(cx).notifications.topmost().unwrap().id().get());
        assert_eq!(blocked_id, 2);
        assert!(visual.debug_bounds("demo-notification-2-retry").is_none());
        visual.update(|window, cx| {
            assert!(view.update(cx, |demo, cx| demo.dismiss_active(window, cx)));
        });
        visual.update(|_, cx| assert!(view.read(cx).notifications.is_empty()));

        // Start determinate download progress, cancel it, and confirm late errors are ignored.
        let start_progress = visual
            .debug_bounds("demo-feedback-start-progress")
            .expect("start progress button")
            .center();
        visual.simulate_click(start_progress, Default::default());
        let op_id = visual.update(|window, cx| {
            let id = view.read(cx).progress.active()[0].id();
            let _ = window.draw(cx);
            id
        });
        assert_eq!(op_id.get(), 1);
        let cancel_progress = visual
            .debug_bounds("demo-progress-1-cancel")
            .expect("cancel progress button")
            .center();
        visual.simulate_click(cancel_progress, Default::default());
        visual.update(|_, cx| {
            view.update(cx, |demo, _| {
                assert!(demo.progress.is_empty());
                assert_eq!(
                    demo.progress.fail(
                        op_id,
                        ServiceFailure::ModelDownloadFailed,
                        &mut demo.notifications,
                    ),
                    ProgressUpdateOutcome::IgnoredStale
                );
                assert!(demo.notifications.is_empty());
            });
        });

        // Open confirmation dialog, dismiss with Escape, reopen and confirm with Enter.
        let open_dialog = visual
            .debug_bounds("demo-feedback-open-dialog")
            .expect("open dialog button")
            .center();
        visual.simulate_click(open_dialog, Default::default());
        visual.update(|window, cx| {
            assert!(view.read(cx).dialog.is_some());
            let _ = window.draw(cx);
        });
        assert!(visual.debug_bounds("demo-confirm-dialog-card").is_some());
        visual.simulate_keystrokes("escape");
        visual.update(|_, cx| {
            let demo = view.read(cx);
            assert!(demo.dialog.is_none());
            assert_eq!(demo.dialog_confirmations, 0);
        });
        visual.simulate_click(open_dialog, Default::default());
        visual.update(|window, cx| {
            view.update(cx, |demo, _| demo.dialog_confirm_focus.focus(window));
            let _ = window.draw(cx);
        });
        visual.simulate_keystrokes("enter");
        visual.update(|_, cx| {
            let demo = view.read(cx);
            assert!(demo.dialog.is_none());
            assert_eq!(demo.dialog_confirmations, 1);
        });
    }

    #[gpui::test]
    fn component_demo_supports_pointer_free_tab_order_and_control_activation(
        cx: &mut TestAppContext,
    ) {
        cx.update(bind_keys);
        let (_owner, bridge) = AppOwner::create();
        let (dashboard, cx) = cx.add_window_view(|window, cx| Dashboard::new(bridge, window, cx));
        cx.simulate_keystrokes("cmd-shift-c");
        cx.run_until_parked();

        // Tab from initial name field through every remaining active control in
        // visual order, skipping all disabled and busy controls.
        let expected_from_name = [
            "demo-field-name",
            "demo-field-email",
            "demo-toggle-live",
            "demo-select-model",
            "demo-select-invalid",
        ];
        for (step, expected) in expected_from_name.iter().enumerate() {
            cx.update(|window, cx| {
                let demo = dashboard.read(cx).demo_view().read(cx);
                let focused = match *expected {
                    "demo-field-name" => demo.name_focus.is_focused(window),
                    "demo-field-email" => demo.email_focus.is_focused(window),
                    "demo-toggle-live" => demo.toggle_live_focus.is_focused(window),
                    "demo-select-model" => demo.select_model_focus.is_focused(window),
                    "demo-select-invalid" => demo.select_invalid_focus.is_focused(window),
                    _ => unreachable!(),
                };
                assert!(focused, "step {step}: expected focus on {expected}");
                // Disabled and busy controls must never receive keyboard focus.
                assert!(!demo.button_disabled_focus.is_focused(window));
                assert!(!demo.button_busy_focus.is_focused(window));
                assert!(!demo.disabled_field_focus.is_focused(window));
                assert!(!demo.busy_field_focus.is_focused(window));
                assert!(!demo.toggle_disabled_focus.is_focused(window));
                assert!(!demo.toggle_busy_focus.is_focused(window));
                assert!(!demo.select_disabled_focus.is_focused(window));
                assert!(!demo.select_busy_focus.is_focused(window));
            });
            if step + 1 < expected_from_name.len() {
                cx.simulate_keystrokes("tab");
            }
        }

        // Operate invalid select purely from the keyboard: open, end, reopen, home.
        cx.simulate_keystrokes("space");
        cx.update(|_, cx| {
            let demo = dashboard.read(cx).demo_view().read(cx);
            assert!(demo.select_invalid_open);
            let nodes = demo.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            let select = nodes
                .iter()
                .find(|node| node.id == "demo-select-invalid")
                .unwrap();
            assert_eq!(select.state.expanded, Some(true));
        });
        cx.simulate_keystrokes("end");
        cx.update(|_, cx| {
            let demo = dashboard.read(cx).demo_view().read(cx);
            assert_eq!(demo.select_invalid, Some(2));
            assert!(!demo.select_invalid_open);
        });
        cx.simulate_keystrokes("enter home");
        cx.update(|_, cx| {
            let demo = dashboard.read(cx).demo_view().read(cx);
            assert_eq!(demo.select_invalid, Some(0));
        });

        // Reverse-tab back to the toggle and flip it via Space without a pointer.
        cx.simulate_keystrokes("shift-tab shift-tab space");
        cx.update(|_, cx| {
            let demo = dashboard.read(cx).demo_view().read(cx);
            assert!(!demo.live_transcription);
            let nodes = demo.accessible_nodes();
            let toggle = nodes
                .iter()
                .find(|node| node.id == "demo-toggle-live")
                .unwrap();
            assert_eq!(toggle.state.checked, Some(false));
        });

        // Reverse-tab past fields to the primary button and activate with Enter.
        cx.simulate_keystrokes("shift-tab shift-tab shift-tab shift-tab enter");
        cx.update(|window, cx| {
            let demo = dashboard.read(cx).demo_view().read(cx);
            assert!(demo.button_primary_focus.is_focused(window));
            assert_eq!(demo.button_clicks, 1);
            let nodes = demo.accessible_nodes();
            assert_eq!(crate::a11y::validate_nodes(&nodes), Ok(()));
            // Privacy: typed field values must not appear in accessible names.
            for node in &nodes {
                assert!(!node.name.contains(demo.name.value()));
                assert!(!node.name.contains(demo.email.value()));
            }
        });
    }
}
