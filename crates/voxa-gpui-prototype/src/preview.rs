//! Standalone provisional preview view for the GPUI prototype.
//!
//! [`PreviewView`] subscribes to the core preview publisher and updates through
//! GPUI notifications without polling during rendering. It renders only
//! provisional words and clears automatically on final, cancellation, failure,
//! a new session or publisher shutdown. The overlay migration can embed this
//! view directly without depending on preview text being present in snapshots.

// The overlay workstream hosts this view; keep it compiled and tested before
// the host wiring lands.
#![allow(dead_code)]

use crate::theme::{StyledText, Theme, ThemeAppearance};
use gpui::{Context, Render, Subscription, Task, Window, div, prelude::*, px};
use voxa_core::{Preview, PreviewSubscription};

/// Displays the latest provisional preview text, if any.
pub struct PreviewView {
    preview: Preview,
    theme: Theme,
    _appearance_subscription: Subscription,
    _subscription_task: Task<()>,
}

impl PreviewView {
    pub fn new(
        mut subscription: PreviewSubscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let appearance_subscription =
            cx.observe_window_appearance(window, |this: &mut Self, window, cx| {
                let appearance = ThemeAppearance::from(window.appearance());
                if this.theme.appearance != appearance {
                    this.theme = Theme::from_appearance(appearance);
                    cx.notify();
                }
            });
        let subscription_task = cx.spawn(async move |this, cx| {
            while let Some(preview) = subscription.changed().await {
                if this
                    .update(cx, |view, cx| {
                        if view.preview != preview {
                            view.preview = preview;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            preview: Preview::Empty,
            theme: Theme::for_window(window),
            _appearance_subscription: appearance_subscription,
            _subscription_task: subscription_task,
        }
    }

    /// Latest provisional preview state.
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// Provisional display text, or `None` when no preview is shown.
    pub fn text(&self) -> Option<&str> {
        self.preview.text()
    }
}

impl Render for PreviewView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let text = self.preview().text().map(str::to_owned);
        div()
            .id("voxa-preview")
            .debug_selector(|| "voxa-preview".to_owned())
            .when_some(text, |container, text| {
                container.child(
                    div()
                        .px(px(theme.spacing.sm))
                        .py(px(theme.spacing.xs))
                        .text_token(theme.typography.small)
                        .text_color(theme.palette.overlay_text)
                        .debug_selector(|| "voxa-preview-text".to_owned())
                        .child(text),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use voxa_core::{
        AppCommand, AppEvent, AppState, CommandOutcome, SessionId, TranscriptOutcome,
        TranscriptWorkflow,
    };

    struct Harness {
        state: AppState,
        workflow: TranscriptWorkflow,
    }

    impl Harness {
        fn new(live: bool) -> Self {
            let mut state = AppState::default();
            let mut workflow = TranscriptWorkflow::new();
            workflow
                .apply_command(&mut state, AppCommand::SetLiveTranscription(live))
                .unwrap();
            Self { state, workflow }
        }

        fn start(&mut self) -> SessionId {
            let CommandOutcome::RecordingStarted(session) = self
                .workflow
                .apply_command(&mut self.state, AppCommand::StartRecording)
                .unwrap()
            else {
                panic!("expected a recording session");
            };
            assert_eq!(
                self.workflow
                    .accept_event(&mut self.state, AppEvent::RecordingStarted(session)),
                TranscriptOutcome::Accepted
            );
            session
        }

        fn preview(&mut self, session: SessionId, sequence: u64, text: &str) -> TranscriptOutcome {
            self.workflow.accept_event(
                &mut self.state,
                AppEvent::Partial {
                    session,
                    sequence,
                    text: text.to_owned(),
                },
            )
        }

        fn finalize(&mut self, session: SessionId, text: &str) -> TranscriptOutcome {
            self.workflow
                .apply_command(&mut self.state, AppCommand::StopRecording(session))
                .unwrap();
            assert_eq!(
                self.workflow
                    .accept_event(&mut self.state, AppEvent::CaptureFinalized(session)),
                TranscriptOutcome::Accepted
            );
            self.workflow.accept_event(
                &mut self.state,
                AppEvent::Completed {
                    session,
                    text: text.to_owned(),
                },
            )
        }
    }

    fn view_text(
        view: &gpui::Entity<PreviewView>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<String> {
        cx.update(|_, cx| view.read(cx).text().map(str::to_owned))
    }

    #[gpui::test]
    fn provisional_words_appear_update_and_clear_when_final_arrives(cx: &mut TestAppContext) {
        let mut harness = Harness::new(true);
        let session = harness.start();
        let subscription = harness.workflow.subscribe_preview();
        let (view, cx) =
            cx.add_window_view(|window, cx| PreviewView::new(subscription, window, cx));
        assert_eq!(view_text(&view, cx), None);

        assert_eq!(
            harness.preview(session, 1, "hel"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("hel"));

        assert_eq!(
            harness.preview(session, 2, "hello world"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("hello world"));
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert!(cx.debug_bounds("voxa-preview-text").is_some());

        let TranscriptOutcome::Deliver(pending) = harness.finalize(session, "Hello, world.") else {
            panic!("expected delivery");
        };
        assert_eq!(pending.text(), "Hello, world.");
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);
    }

    #[gpui::test]
    fn late_duplicate_and_reordered_previews_do_not_corrupt_the_view(cx: &mut TestAppContext) {
        let mut harness = Harness::new(true);
        let session = harness.start();
        let subscription = harness.workflow.subscribe_preview();
        let (view, cx) =
            cx.add_window_view(|window, cx| PreviewView::new(subscription, window, cx));

        assert_eq!(
            harness.preview(session, 1, "one"),
            TranscriptOutcome::Preview
        );
        assert_eq!(
            harness.preview(session, 3, "three"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("three"));

        for (sequence, text) in [(2, "two late"), (3, "three duplicate"), (0, "zero")] {
            assert_eq!(
                harness.preview(session, sequence, text),
                TranscriptOutcome::Rejected
            );
            cx.run_until_parked();
            assert_eq!(view_text(&view, cx).as_deref(), Some("three"));
        }

        assert_eq!(
            harness.preview(session, 4, "four"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("four"));
    }

    #[gpui::test]
    fn cancellation_failure_and_shutdown_clear_the_view(cx: &mut TestAppContext) {
        let mut harness = Harness::new(true);
        let session = harness.start();
        let subscription = harness.workflow.subscribe_preview();
        let (view, cx) =
            cx.add_window_view(|window, cx| PreviewView::new(subscription, window, cx));

        assert_eq!(
            harness.preview(session, 1, "about to cancel"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("about to cancel"));

        harness
            .workflow
            .apply_command(&mut harness.state, AppCommand::CancelRecording(session))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);

        let next = harness.start();
        assert_eq!(
            harness.preview(next, 1, "about to fail"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("about to fail"));
        assert_eq!(
            harness.workflow.accept_event(
                &mut harness.state,
                AppEvent::Failed {
                    session: next,
                    error: voxa_core::AppError::TranscriptionFailed,
                }
            ),
            TranscriptOutcome::Accepted
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);

        let third = harness.start();
        assert_eq!(
            harness.preview(third, 1, "before shutdown"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("before shutdown"));
        harness.workflow.shutdown();
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);
    }

    #[gpui::test]
    fn batch_only_engine_leaves_view_empty_while_final_is_delivered(cx: &mut TestAppContext) {
        let mut harness = Harness::new(true);
        let session = harness.start();
        let subscription = harness.workflow.subscribe_preview();
        let (view, cx) =
            cx.add_window_view(|window, cx| PreviewView::new(subscription, window, cx));

        let TranscriptOutcome::Deliver(pending) = harness.finalize(session, "batch final") else {
            panic!("expected delivery");
        };
        assert_eq!(pending.text(), "batch final");
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);
    }

    #[gpui::test]
    fn protected_destination_hides_preview_without_exposing_text(cx: &mut TestAppContext) {
        use voxa_core::protection::DestinationState;

        let mut harness = Harness::new(true);
        let session = harness.start();
        let subscription = harness.workflow.subscribe_preview();
        let (view, cx) =
            cx.add_window_view(|window, cx| PreviewView::new(subscription, window, cx));

        assert_eq!(
            harness.preview(session, 1, "private preview"),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx).as_deref(), Some("private preview"));

        assert!(
            harness
                .workflow
                .observe_destination(session, DestinationState::Protected)
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);

        assert_eq!(
            harness.preview(session, 2, "more private words"),
            TranscriptOutcome::Accepted
        );
        cx.run_until_parked();
        assert_eq!(view_text(&view, cx), None);
    }
}
