//! Recording indicator view. The window is owned by `windows::DesktopWindows`;
//! this view renders only and never requests or tracks keyboard focus.

// The controller and view-state API is tested now and will be driven by the
// application snapshot bridge in issue #91.
#![allow(dead_code)]

use gpui::{Context, Render, Window, div, prelude::*, rgb};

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
}

impl RecordingOverlay {
    pub fn new(state: OverlayViewState) -> Self {
        Self { state }
    }

    pub fn state(&self) -> &OverlayViewState {
        &self.state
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
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_full()
                    .bg(rgb(0x163c2b))
                    .text_color(rgb(0xf5fafb))
                    .child(
                        div()
                            .id("voxa-overlay-status")
                            .debug_selector(|| "voxa-overlay-status".to_owned())
                            .text_sm()
                            .child(phase.label()),
                    )
                    .when_some(preview, |row, preview| {
                        row.child(
                            div()
                                .id("voxa-overlay-preview")
                                .debug_selector(|| "voxa-overlay-preview".to_owned())
                                .text_sm()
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
}
