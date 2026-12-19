//! Recording indicator view. The window is owned by `windows::DesktopWindows`;
//! this view renders only and never requests or tracks keyboard focus.

// The controller and view-state API is tested now and will be driven by the
// application snapshot bridge in issue #91.
#![allow(dead_code)]

use crate::theme::{StyledText, Theme, ThemeAppearance};
use gpui::{Context, Render, Subscription, Window, div, prelude::*, px};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndicatorPhase {
    #[default]
    Idle,
    Recording,
    Finalizing,
    Processing,
}

impl IndicatorPhase {
    pub fn is_active(self) -> bool {
        self != Self::Idle
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Recording => "Recording",
            Self::Finalizing => "Finalizing",
            Self::Processing => "Processing",
        }
    }
}

/// View state for the indicator. Preview text is display-only and will later
/// carry provisional words from streaming engines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayViewState {
    pub phase: IndicatorPhase,
    pub preview: Option<String>,
}

impl OverlayViewState {
    pub const fn idle() -> Self {
        Self {
            phase: IndicatorPhase::Idle,
            preview: None,
        }
    }

    pub const fn recording() -> Self {
        Self {
            phase: IndicatorPhase::Recording,
            preview: None,
        }
    }

    pub const fn finalizing() -> Self {
        Self {
            phase: IndicatorPhase::Finalizing,
            preview: None,
        }
    }

    pub const fn processing() -> Self {
        Self {
            phase: IndicatorPhase::Processing,
            preview: None,
        }
    }

    pub fn with_preview(mut self, preview: impl Into<String>) -> Self {
        self.preview = Some(preview.into());
        self
    }

    pub fn is_active(&self) -> bool {
        self.phase.is_active()
    }

    /// Project the core recording phase into the indicator state. Preview
    /// text is supplied separately from the display-only preview stream.
    pub fn from_snapshot(snapshot: voxa_core::snapshot::UiSnapshot) -> Self {
        let phase = match snapshot.recording {
            voxa_core::RecordingState::Idle => IndicatorPhase::Idle,
            voxa_core::RecordingState::Recording { .. } => IndicatorPhase::Recording,
            voxa_core::RecordingState::Finalizing { .. } => IndicatorPhase::Finalizing,
            voxa_core::RecordingState::Inferring { .. }
            | voxa_core::RecordingState::Delivering { .. } => IndicatorPhase::Processing,
        };
        Self {
            phase,
            preview: None,
        }
    }
}

pub struct RecordingOverlay {
    state: OverlayViewState,
    theme: Theme,
    _appearance_subscription: Subscription,
}

impl RecordingOverlay {
    pub fn new(state: OverlayViewState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let appearance_subscription =
            cx.observe_window_appearance(window, |this: &mut Self, window, cx| {
                let appearance = ThemeAppearance::from(window.appearance());
                if this.theme.appearance != appearance {
                    this.theme = Theme::from_appearance(appearance);
                    cx.notify();
                }
            });
        Self {
            state,
            theme: Theme::for_window(window),
            _appearance_subscription: appearance_subscription,
        }
    }

    pub fn state(&self) -> &OverlayViewState {
        &self.state
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    #[cfg(test)]
    pub(crate) fn apply_appearance(&mut self, appearance: ThemeAppearance, cx: &mut Context<Self>) {
        let theme = Theme::from_appearance(appearance);
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    pub fn set_state(&mut self, state: OverlayViewState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }
}

impl Render for RecordingOverlay {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let phase = self.state.phase;
        let preview = self.state.preview.clone().filter(|text| !text.is_empty());
        div()
            .id("voxa-recording-overlay")
            .debug_selector(|| "voxa-recording-overlay".to_owned())
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("voxa-overlay-pill")
                    .debug_selector(|| "voxa-overlay-pill".to_owned())
                    .flex()
                    .items_center()
                    .w_full()
                    .h_full()
                    .gap(px(theme.spacing.sm))
                    .px(px(theme.spacing.md))
                    .py(px(theme.spacing.sm))
                    .rounded(px(theme.radii.pill))
                    .bg(theme.palette.overlay_background)
                    .text_color(theme.palette.overlay_text)
                    .child(
                        div()
                            .id("voxa-overlay-status")
                            .debug_selector(|| "voxa-overlay-status".to_owned())
                            .text_token(theme.typography.label)
                            .whitespace_nowrap()
                            .child(phase.label()),
                    )
                    .when_some(preview, |row, preview| {
                        row.child(
                            div()
                                .id("voxa-overlay-preview")
                                .debug_selector(|| "voxa-overlay-preview".to_owned())
                                .flex_1()
                                .min_w(px(0.))
                                .text_token(theme.typography.label)
                                .whitespace_nowrap()
                                .truncate()
                                .child(preview),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Bounds, Point, Size, TestAppContext, VisualTestContext, WindowBounds, WindowOptions,
    };

    fn assert_inside(inner: Bounds<gpui::Pixels>, outer: Bounds<gpui::Pixels>) {
        assert!(
            inner.origin.x >= outer.origin.x,
            "{inner:?} outside {outer:?}"
        );
        assert!(
            inner.origin.y >= outer.origin.y,
            "{inner:?} outside {outer:?}"
        );
        assert!(
            inner.origin.x + inner.size.width <= outer.origin.x + outer.size.width,
            "{inner:?} outside {outer:?}"
        );
        assert!(
            inner.origin.y + inner.size.height <= outer.origin.y + outer.size.height,
            "{inner:?} outside {outer:?}"
        );
    }

    #[test]
    fn view_state_exposes_status_labels_and_preview() {
        assert_eq!(OverlayViewState::idle().phase.label(), "Idle");
        assert_eq!(OverlayViewState::recording().phase.label(), "Recording");
        assert_eq!(OverlayViewState::finalizing().phase.label(), "Finalizing");
        assert_eq!(OverlayViewState::processing().phase.label(), "Processing");
        assert!(OverlayViewState::recording().is_active());
        assert!(!OverlayViewState::idle().is_active());

        let state = OverlayViewState::finalizing().with_preview("provisional");
        assert_eq!(state.phase, IndicatorPhase::Finalizing);
        assert_eq!(state.preview.as_deref(), Some("provisional"));
        assert!(state.is_active());
    }

    #[gpui::test]
    fn compact_overlay_fits_both_appearances_without_clipping(cx: &mut TestAppContext) {
        let layout = Theme::light().layout;
        let compact = Bounds::new(
            Point::default(),
            Size::new(
                gpui::px(layout.overlay_width),
                gpui::px(layout.overlay_height),
            ),
        );
        let state = OverlayViewState::recording()
            .with_preview("a very long provisional transcript that must truncate cleanly");
        let handle = cx
            .update(|cx| {
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(compact)),
                        ..Default::default()
                    },
                    |window, cx| cx.new(|cx| RecordingOverlay::new(state.clone(), window, cx)),
                )
            })
            .expect("overlay window opens");
        let view = handle.root(cx).expect("overlay root view");
        let mut cx = VisualTestContext::from_window(handle.into(), cx);
        cx.run_until_parked();

        for appearance in [ThemeAppearance::Light, ThemeAppearance::Dark] {
            cx.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.apply_appearance(appearance, cx);
                    assert_eq!(view.theme().appearance, appearance);
                });
            });
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            let window_bounds = cx.update(|window, _| window.bounds());
            let overlay = cx
                .debug_bounds("voxa-recording-overlay")
                .expect("overlay bounds");
            let pill = cx.debug_bounds("voxa-overlay-pill").expect("pill bounds");
            let status = cx
                .debug_bounds("voxa-overlay-status")
                .expect("status bounds");
            let preview = cx
                .debug_bounds("voxa-overlay-preview")
                .expect("preview bounds");
            assert_inside(overlay, window_bounds);
            assert_inside(pill, window_bounds);
            assert_inside(status, pill);
            assert_inside(preview, pill);
            assert!(
                status.origin.x + status.size.width <= preview.origin.x,
                "status and truncated preview overlap in {appearance:?}"
            );
            assert!(
                preview.size.width > gpui::px(0.),
                "preview collapses instead of truncating"
            );
            cx.update(|_, cx| assert_eq!(view.read(cx).state(), &state));
        }
    }
}
