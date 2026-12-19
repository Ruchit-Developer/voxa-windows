//! Desktop window ownership for the GPUI prototype.
//!
//! `DesktopWindows` tracks the dashboard and recording indicator handles. The
//! indicator is always a non-activating `WindowKind::PopUp` opened with
//! `focus: false`; this module never activates it or moves focus to it. GPUI
//! 0.2.2 has no public set-window-bounds operation, so placement, display or
//! scale changes close and recreate the indicator with its view state intact.

// The controller API is exercised by tests now and will be driven by the
// application snapshot bridge in issue #91.
#![allow(dead_code)]

use crate::{
    overlay::{IndicatorPhase, OverlayViewState, RecordingOverlay},
    theme::LayoutTokens,
};
use gpui::{
    AnyWindowHandle, App, AppContext, Bounds, DisplayId as GpuiDisplayId, Entity, Pixels,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, point, px, size,
};
use voxa_core::overlay::{
    DEFAULT_OVERLAY_MARGIN, DisplayDescriptor, DisplayId, OverlayCapabilities, OverlayFallback,
    OverlayFallbackReason, OverlayPlacement, OverlayPresentation, OverlayRequest, Rect, Size,
    plan_overlay,
};

/// Logical size and bottom margin used when placing the indicator window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayGeometry {
    pub size: Size,
    pub margin: f32,
}

impl Default for OverlayGeometry {
    fn default() -> Self {
        let layout = LayoutTokens::standard();
        Self {
            size: Size::new(layout.overlay_width, layout.overlay_height),
            margin: DEFAULT_OVERLAY_MARGIN,
        }
    }
}

/// Display and focus information used to place the overlay for one sync.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayEnvironment {
    pub displays: Vec<DisplayDescriptor>,
    pub anchor: Option<Rect>,
    pub preferred_display: Option<DisplayId>,
}

impl OverlayEnvironment {
    pub fn new(displays: Vec<DisplayDescriptor>) -> Self {
        Self {
            displays,
            anchor: None,
            preferred_display: None,
        }
    }

    pub fn with_anchor(mut self, anchor: Rect) -> Self {
        self.anchor = Some(anchor);
        self
    }

    pub fn with_preferred_display(mut self, display: DisplayId) -> Self {
        self.preferred_display = Some(display);
        self
    }
}

/// Capture the active window anchor and connected displays from GPUI. GPUI
/// 0.2.2 exposes display bounds but no work-area or per-display scale API, so
/// `visible_bounds` starts as the display bounds and scale is taken from any
/// open window on that display (falling back to 1.0). Callers can supply an
/// explicit [`OverlayEnvironment`] when more detail is available.
pub fn capture_environment(cx: &mut App, excluded: Option<AnyWindowHandle>) -> OverlayEnvironment {
    let active = cx
        .active_window()
        .filter(|handle| Some(*handle) != excluded)
        .or_else(|| {
            cx.window_stack()
                .and_then(|stack| stack.into_iter().find(|handle| Some(*handle) != excluded))
        });
    let active_info = active.and_then(|handle| {
        handle
            .update(cx, |_, window, cx| {
                (
                    window.display(cx).map(|display| display.id()),
                    window.bounds(),
                )
            })
            .ok()
    });
    let anchor = active_info.map(|(_, bounds)| core_rect(bounds));
    let preferred_display = active_info
        .and_then(|(display, _)| display)
        .map(core_display_id);

    let mut scales: Vec<(GpuiDisplayId, f32)> = Vec::new();
    let window_handles = cx.windows();
    for handle in window_handles {
        if let Ok((Some(display), scale)) = handle.update(cx, |_, window, cx| {
            (
                window.display(cx).map(|display| display.id()),
                window.scale_factor(),
            )
        }) && !scales.iter().any(|(known, _)| *known == display)
        {
            scales.push((display, scale));
        }
    }

    let primary_id = cx.primary_display().map(|display| display.id());
    let displays = cx
        .displays()
        .into_iter()
        .map(|display| {
            let gpui_id = display.id();
            let bounds = core_rect(display.bounds());
            let scale_factor = scales
                .iter()
                .find(|(known, _)| *known == gpui_id)
                .map_or(1.0, |(_, scale)| *scale);
            DisplayDescriptor {
                id: core_display_id(gpui_id),
                bounds,
                visible_bounds: bounds,
                scale_factor,
                is_primary: Some(gpui_id) == primary_id,
            }
        })
        .collect();

    OverlayEnvironment {
        displays,
        anchor,
        preferred_display,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct OverlayLayoutKey {
    placement: OverlayPlacement,
    display: Option<DisplayDescriptor>,
}

struct OverlayWindow {
    handle: AnyWindowHandle,
    view: Entity<RecordingOverlay>,
    key: OverlayLayoutKey,
}

/// Owns the dashboard handle and the optional recording indicator window.
pub struct DesktopWindows {
    dashboard: Option<AnyWindowHandle>,
    overlay: Option<OverlayWindow>,
    capabilities: OverlayCapabilities,
    geometry: OverlayGeometry,
    state: OverlayViewState,
    fallback: Option<OverlayFallback>,
    placement: Option<OverlayPlacement>,
}

impl DesktopWindows {
    pub fn new(capabilities: OverlayCapabilities) -> Self {
        Self::with_geometry(capabilities, OverlayGeometry::default())
    }

    pub fn with_geometry(capabilities: OverlayCapabilities, geometry: OverlayGeometry) -> Self {
        Self {
            dashboard: None,
            overlay: None,
            capabilities,
            geometry,
            state: OverlayViewState::idle(),
            fallback: None,
            placement: None,
        }
    }

    pub fn capabilities(&self) -> OverlayCapabilities {
        self.capabilities
    }

    pub fn set_capabilities(&mut self, capabilities: OverlayCapabilities) {
        self.capabilities = capabilities;
    }

    pub fn set_dashboard(&mut self, handle: AnyWindowHandle) {
        self.dashboard = Some(handle);
    }

    pub fn dashboard(&self) -> Option<AnyWindowHandle> {
        self.dashboard
    }

    pub fn overlay_window(&self) -> Option<AnyWindowHandle> {
        self.overlay.as_ref().map(|overlay| overlay.handle)
    }

    pub fn overlay_state(&self) -> &OverlayViewState {
        &self.state
    }

    pub fn fallback(&self) -> Option<&OverlayFallback> {
        self.fallback.as_ref()
    }

    pub fn placement(&self) -> Option<&OverlayPlacement> {
        self.placement.as_ref()
    }

    /// Apply one state/environment update. Active sessions show or reposition
    /// the indicator; idle sessions remove it. Unsupported capabilities fail
    /// closed to the docked status fallback without opening a window.
    pub fn sync(
        &mut self,
        cx: &mut App,
        environment: &OverlayEnvironment,
        state: OverlayViewState,
    ) {
        self.state = state;
        if !self.state.is_active() {
            self.remove_overlay_window(cx);
            self.fallback = None;
            self.placement = None;
            return;
        }

        let request = OverlayRequest {
            anchor: environment.anchor,
            preferred_display: environment.preferred_display,
            size: self.geometry.size,
            margin: self.geometry.margin,
        };
        match plan_overlay(self.capabilities, &environment.displays, &request) {
            OverlayPresentation::Floating(placement) => {
                self.fallback = None;
                let key = overlay_layout_key(placement, environment);
                if self
                    .overlay
                    .as_ref()
                    .is_some_and(|overlay| overlay.key == key)
                {
                    self.placement = Some(placement);
                    self.refresh_view(cx);
                    return;
                }
                self.remove_overlay_window(cx);
                self.placement = Some(placement);
                self.open_overlay_window(cx, placement, key);
            }
            OverlayPresentation::Docked { fallback } => {
                self.remove_overlay_window(cx);
                self.fallback = Some(fallback);
                self.placement = None;
            }
        }
    }

    /// Show the indicator even when the supplied state is idle. Prefer
    /// [`Self::sync`] when state comes directly from a snapshot.
    pub fn show(
        &mut self,
        cx: &mut App,
        environment: &OverlayEnvironment,
        state: OverlayViewState,
    ) {
        let state = if state.is_active() {
            state
        } else {
            OverlayViewState {
                phase: IndicatorPhase::Recording,
                ..state
            }
        };
        self.sync(cx, environment, state);
    }

    /// Capture the current GPUI displays and active window, then sync. The
    /// overlay is excluded from the anchor so a platform that activates it by
    /// mistake cannot feed its own bounds back into placement.
    pub fn sync_from_app(&mut self, cx: &mut App, state: OverlayViewState) {
        let mut environment = capture_environment(cx, self.overlay_window());
        if environment.anchor.is_none() && environment.preferred_display.is_none() {
            environment.preferred_display = self.placement.map(|placement| placement.display_id);
        }
        self.sync(cx, &environment, state);
    }

    /// Update view content (for example streaming preview text) without
    /// recalculating or recreating the window. Returns whether a live overlay
    /// was updated. An idle state removes the overlay.
    pub fn update_state(&mut self, cx: &mut App, state: OverlayViewState) -> bool {
        self.state = state;
        if !self.state.is_active() {
            self.remove_overlay_window(cx);
            self.fallback = None;
            self.placement = None;
            return false;
        }
        if self.overlay.is_some() {
            self.refresh_view(cx);
            true
        } else {
            false
        }
    }

    /// Update display-only provisional preview text without changing the
    /// recording phase or recreating the indicator window. Returns whether a
    /// live overlay was updated.
    pub fn set_preview(&mut self, cx: &mut App, preview: Option<String>) -> bool {
        if self.state.preview == preview {
            return self.overlay.is_some();
        }
        self.state.preview = preview;
        if self.overlay.is_some() {
            self.refresh_view(cx);
            true
        } else {
            false
        }
    }

    /// Remove the indicator and clear transient state.
    pub fn close(&mut self, cx: &mut App) {
        self.remove_overlay_window(cx);
        self.fallback = None;
        self.placement = None;
        self.state = OverlayViewState::idle();
    }

    fn refresh_view(&mut self, cx: &mut App) {
        if let Some(overlay) = &self.overlay {
            let state = self.state.clone();
            overlay
                .view
                .update(cx, |view, cx| view.set_state(state, cx));
        }
    }

    fn remove_overlay_window(&mut self, cx: &mut App) {
        if let Some(overlay) = self.overlay.take() {
            let _ = overlay
                .handle
                .update(cx, |_, window, _| window.remove_window());
        }
    }

    fn open_overlay_window(
        &mut self,
        cx: &mut App,
        placement: OverlayPlacement,
        key: OverlayLayoutKey,
    ) {
        let display_id = find_gpui_display(cx, placement.display_id);
        let options = overlay_window_options(gpui_bounds(placement.bounds), display_id);
        let state = self.state.clone();
        let mut view_slot = None;
        let opened = cx.open_window(options, |window, cx| {
            let view = cx.new(|cx| RecordingOverlay::new(state, window, cx));
            view_slot = Some(view.clone());
            view
        });
        match opened {
            Ok(handle) => {
                let view = view_slot.expect("root view is built synchronously");
                self.overlay = Some(OverlayWindow {
                    handle: handle.into(),
                    view,
                    key,
                });
            }
            Err(error) => {
                eprintln!("Voxa could not open the recording indicator: {error}");
                self.overlay = None;
                self.placement = None;
                self.fallback = Some(OverlayFallback {
                    reason: OverlayFallbackReason::OverlayWindowUnavailable,
                    display_id: Some(placement.display_id),
                });
            }
        }
    }
}

fn overlay_window_options(
    bounds: Bounds<Pixels>,
    display_id: Option<GpuiDisplayId>,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: true,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

fn overlay_layout_key(
    placement: OverlayPlacement,
    environment: &OverlayEnvironment,
) -> OverlayLayoutKey {
    OverlayLayoutKey {
        placement,
        display: environment
            .displays
            .iter()
            .copied()
            .find(|display| display.id == placement.display_id),
    }
}

fn core_display_id(id: GpuiDisplayId) -> DisplayId {
    DisplayId::new(u64::from(u32::from(id)))
}

fn find_gpui_display(cx: &App, id: DisplayId) -> Option<GpuiDisplayId> {
    cx.displays()
        .into_iter()
        .map(|display| display.id())
        .find(|display| core_display_id(*display) == id)
}

fn core_rect(bounds: Bounds<Pixels>) -> Rect {
    Rect::new(
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    )
}

fn gpui_bounds(rect: Rect) -> Bounds<Pixels> {
    Bounds::new(
        point(px(rect.x), px(rect.y)),
        size(px(rect.width), px(rect.height)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, FocusHandle, Render, TestAppContext, Window, WindowHandle, div, prelude::*,
    };
    use voxa_core::overlay::place_overlay;

    struct Editor {
        focus: FocusHandle,
    }

    impl Editor {
        fn new(cx: &mut Context<Self>) -> Self {
            Self {
                focus: cx.focus_handle(),
            }
        }
    }

    impl Render for Editor {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().track_focus(&self.focus).child("Editor")
        }
    }

    fn open_editor(cx: &mut TestAppContext) -> (WindowHandle<Editor>, AnyWindowHandle) {
        let handle = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(80.0), px(90.0)),
                        size(px(800.0), px(600.0)),
                    ))),
                    focus: false,
                    ..Default::default()
                },
                |_window, cx| cx.new(Editor::new),
            )
            .expect("editor window")
        });
        cx.update(|cx| {
            handle
                .update(cx, |editor, window, _| {
                    editor.focus.focus(window);
                    window.activate_window();
                })
                .expect("focus editor");
        });
        cx.run_until_parked();
        (handle, handle.into())
    }

    fn assert_editor_preserved(
        cx: &mut TestAppContext,
        editor: WindowHandle<Editor>,
        editor_handle: AnyWindowHandle,
    ) {
        cx.update(|cx| {
            assert!(cx.active_window() == Some(editor_handle));
            editor
                .update(cx, |editor, window, _| {
                    assert!(editor.focus.is_focused(window));
                })
                .expect("editor window remains open");
        });
    }

    fn display(
        id: u64,
        bounds: Rect,
        visible_bounds: Rect,
        scale_factor: f32,
        is_primary: bool,
    ) -> DisplayDescriptor {
        let mut display = DisplayDescriptor::new(DisplayId(id), bounds)
            .with_visible_bounds(visible_bounds)
            .with_scale_factor(scale_factor);
        display.is_primary = is_primary;
        display
    }

    fn expected_placement(
        windows: &DesktopWindows,
        environment: &OverlayEnvironment,
    ) -> OverlayPlacement {
        place_overlay(
            &environment.displays,
            &OverlayRequest {
                anchor: environment.anchor,
                preferred_display: environment.preferred_display,
                size: windows.geometry.size,
                margin: windows.geometry.margin,
            },
        )
        .expect("test environment is placeable")
    }

    fn overlay_view_state(handle: AnyWindowHandle, cx: &mut App) -> OverlayViewState {
        handle
            .downcast::<RecordingOverlay>()
            .expect("overlay root view type")
            .read(cx)
            .expect("overlay window remains open")
            .state()
            .clone()
    }

    fn overlay_window_bounds(handle: AnyWindowHandle, cx: &mut App) -> Bounds<Pixels> {
        handle
            .update(cx, |_, window, _| window.bounds())
            .expect("overlay window remains open")
    }

    #[test]
    fn overlay_window_options_are_non_activating_and_transparent() {
        let rect = Rect::new(860.0, 992.0, 200.0, 40.0);
        let options = overlay_window_options(gpui_bounds(rect), None);
        assert_eq!(options.kind, WindowKind::PopUp);
        assert!(!options.focus);
        assert!(options.show);
        assert!(!options.is_resizable);
        assert!(!options.is_movable);
        assert!(!options.is_minimizable);
        assert!(options.titlebar.is_none());
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Transparent
        );
        assert_eq!(options.display_id, None);
        let Some(WindowBounds::Windowed(bounds)) = options.window_bounds else {
            panic!("overlay must be windowed");
        };
        assert_eq!(core_rect(bounds), rect);
    }

    #[gpui::test]
    fn opening_closing_and_updating_overlay_preserve_active_editor(cx: &mut TestAppContext) {
        let (editor, editor_handle) = open_editor(cx);
        let environment = OverlayEnvironment::new(vec![display(
            1,
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(0.0, 25.0, 1920.0, 1031.0),
            1.0,
            true,
        )]);
        let captured = cx.update(|cx| capture_environment(cx, None));
        assert_eq!(captured.displays.len(), 1);
        assert_eq!(captured.displays[0].id, DisplayId(1));
        assert_eq!(captured.displays[0].scale_factor, 2.0);
        assert!(captured.displays[0].is_primary);
        assert_eq!(captured.preferred_display, Some(DisplayId(1)));
        assert_eq!(captured.anchor, Some(Rect::new(80.0, 90.0, 800.0, 600.0)));

        let mut windows = DesktopWindows::new(OverlayCapabilities::non_activating());
        let state = OverlayViewState::recording().with_preview("hello world");
        cx.update(|cx| {
            windows.sync(cx, &environment, state.clone());
            assert_eq!(cx.windows().len(), 2);
            let overlay = windows.overlay_window().expect("overlay opened");
            assert!(overlay != editor_handle);
            let placement = *windows.placement().expect("placement recorded");
            assert_eq!(placement.display_id, DisplayId(1));
            assert_eq!(placement.bounds, Rect::new(860.0, 992.0, 200.0, 40.0));
            assert_eq!(
                core_rect(overlay_window_bounds(overlay, cx)),
                placement.bounds
            );
            assert_eq!(overlay_view_state(overlay, cx), state);
            let typed = overlay.downcast::<RecordingOverlay>().unwrap();
            let focused = typed
                .update(cx, |_, window, cx| window.focused(cx))
                .unwrap();
            assert!(focused.is_none());
            assert!(
                !overlay
                    .update(cx, |_, window, _| window.is_window_active())
                    .unwrap()
            );
        });
        assert_editor_preserved(cx, editor, editor_handle);

        let updated_state = OverlayViewState::recording().with_preview("provisional words");
        cx.update(|cx| {
            let overlay = windows.overlay_window().expect("overlay still open");
            assert!(windows.update_state(cx, updated_state.clone()));
            assert!(windows.overlay_window() == Some(overlay));
            assert_eq!(cx.windows().len(), 2);
            assert_eq!(overlay_view_state(overlay, cx), updated_state);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        cx.update(|cx| {
            windows.sync(cx, &environment, OverlayViewState::idle());
            assert!(windows.overlay_window().is_none());
            assert_eq!(windows.fallback(), None);
            assert_eq!(windows.placement(), None);
            assert_eq!(cx.windows().len(), 1);
        });
        assert_editor_preserved(cx, editor, editor_handle);
    }

    #[gpui::test]
    fn sync_from_app_captures_displays_and_active_window(cx: &mut TestAppContext) {
        let (editor, editor_handle) = open_editor(cx);
        let mut windows = DesktopWindows::new(OverlayCapabilities::non_activating());
        cx.update(|cx| {
            assert_eq!(
                windows.capabilities(),
                OverlayCapabilities::non_activating()
            );
            windows.sync_from_app(cx, OverlayViewState::recording());
            let overlay = windows
                .overlay_window()
                .expect("overlay opened from app state");
            let placement = *windows.placement().expect("placement recorded");
            assert_eq!(placement.display_id, DisplayId(1));
            assert_eq!(
                core_rect(overlay_window_bounds(overlay, cx)),
                placement.bounds
            );
            assert!(windows.update_state(
                cx,
                OverlayViewState::recording().with_preview("preview update")
            ));
            assert!(windows.overlay_window() == Some(overlay));
            assert_eq!(
                overlay_view_state(overlay, cx),
                OverlayViewState::recording().with_preview("preview update")
            );
            windows.sync_from_app(
                cx,
                OverlayViewState::recording().with_preview("captured preview"),
            );
            assert!(windows.overlay_window() == Some(overlay));
            assert_eq!(
                overlay_view_state(overlay, cx),
                OverlayViewState::recording().with_preview("captured preview")
            );
            assert_eq!(cx.windows().len(), 2);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        cx.update(|cx| {
            windows.close(cx);
            assert_eq!(cx.windows().len(), 1);
        });
        assert_editor_preserved(cx, editor, editor_handle);
    }

    #[gpui::test]
    fn changed_placement_scale_and_removed_display_recreate_overlay(cx: &mut TestAppContext) {
        let (editor, editor_handle) = open_editor(cx);
        let primary = display(
            1,
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(0.0, 25.0, 1920.0, 1031.0),
            1.0,
            true,
        );
        let left = display(
            2,
            Rect::new(-2560.0, 0.0, 2560.0, 1440.0),
            Rect::new(-2560.0, 25.0, 2560.0, 1379.0),
            1.0,
            false,
        );
        let environment = OverlayEnvironment::new(vec![primary, left])
            .with_anchor(Rect::new(-1500.0, 300.0, 800.0, 600.0))
            .with_preferred_display(DisplayId(1));
        let state = OverlayViewState::recording().with_preview("first words");
        let mut windows = DesktopWindows::new(OverlayCapabilities::non_activating());

        let first = expected_placement(&windows, &environment);
        let first_handle = cx.update(|cx| {
            windows.sync(cx, &environment, state.clone());
            let overlay = windows
                .overlay_window()
                .expect("overlay opened on left display");
            assert_eq!(windows.placement(), Some(&first));
            assert_eq!(first.display_id, DisplayId(2));
            assert!(first.bounds.x < 0.0);
            assert_eq!(core_rect(overlay_window_bounds(overlay, cx)), first.bounds);
            assert_eq!(cx.windows().len(), 2);
            overlay
        });
        assert_editor_preserved(cx, editor, editor_handle);

        cx.update(|cx| {
            windows.sync(cx, &environment, state.clone());
            assert!(windows.overlay_window() == Some(first_handle));
            assert_eq!(cx.windows().len(), 2);
        });

        let scaled_left = display(
            2,
            Rect::new(-1280.0, 0.0, 1280.0, 720.0),
            Rect::new(-1280.0, 10.0, 1280.0, 710.0),
            2.0,
            false,
        );
        let changed = OverlayEnvironment::new(vec![primary, scaled_left])
            .with_anchor(Rect::new(-700.0, 200.0, 400.0, 250.0))
            .with_preferred_display(DisplayId(1));
        let second = expected_placement(&windows, &changed);
        let updated_state = OverlayViewState::recording().with_preview("second words");
        let second_handle = cx.update(|cx| {
            windows.sync(cx, &changed, updated_state.clone());
            let overlay = windows.overlay_window().expect("recreated overlay");
            assert!(overlay != first_handle);
            assert!(!cx.windows().contains(&first_handle));
            assert_eq!(cx.windows().len(), 2);
            assert_eq!(windows.placement(), Some(&second));
            assert_eq!(second.display_id, DisplayId(2));
            assert_eq!(second.scale_factor, 2.0);
            assert_eq!(core_rect(overlay_window_bounds(overlay, cx)), second.bounds);
            assert_eq!(overlay_view_state(overlay, cx), updated_state);
            overlay
        });
        assert_editor_preserved(cx, editor, editor_handle);

        let removed = OverlayEnvironment::new(vec![primary]).with_preferred_display(DisplayId(2));
        let third = expected_placement(&windows, &removed);
        cx.update(|cx| {
            windows.sync(cx, &removed, updated_state.clone());
            let overlay = windows
                .overlay_window()
                .expect("recreated on primary display");
            assert!(overlay != second_handle);
            assert!(!cx.windows().contains(&second_handle));
            assert_eq!(cx.windows().len(), 2);
            assert_eq!(windows.placement(), Some(&third));
            assert_eq!(third.display_id, DisplayId(1));
            assert_eq!(core_rect(overlay_window_bounds(overlay, cx)), third.bounds);
            assert_eq!(overlay_view_state(overlay, cx), updated_state);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        cx.update(|cx| {
            windows.close(cx);
            assert!(windows.overlay_window().is_none());
            assert_eq!(cx.windows().len(), 1);
            assert_eq!(windows.overlay_state(), &OverlayViewState::idle());
        });
        assert_editor_preserved(cx, editor, editor_handle);
    }

    #[gpui::test]
    fn snapshot_bridge_drives_non_activating_overlay(cx: &mut TestAppContext) {
        use crate::bridge::{AppOwner, SnapshotUpdate};
        use std::cell::RefCell as StdRefCell;
        use std::rc::Rc as StdRc;
        use voxa_core::AppCommand;

        let (editor, editor_handle) = open_editor(cx);
        let (mut owner, bridge) = AppOwner::create();
        let windows = StdRc::new(StdRefCell::new(DesktopWindows::new(
            OverlayCapabilities::non_activating(),
        )));
        let overlay_windows = windows.clone();
        cx.update(|cx| {
            let subscription = bridge.subscribe_app(cx, move |cx, update| {
                let mut windows = overlay_windows.borrow_mut();
                match update {
                    SnapshotUpdate::Snapshot(snapshot) => {
                        windows.sync_from_app(cx, OverlayViewState::from_snapshot(snapshot));
                    }
                    SnapshotUpdate::Disconnected => windows.close(cx),
                }
            });
            subscription.detach();
        });

        bridge.dispatch_command(AppCommand::StartRecording).unwrap();
        assert!(owner.dispatch_next().unwrap().is_ok());
        cx.run_until_parked();
        cx.update(|cx| {
            let windows = windows.borrow();
            let overlay = windows
                .overlay_window()
                .expect("recording snapshot opened overlay");
            assert_eq!(
                overlay_view_state(overlay, cx),
                OverlayViewState::recording()
            );
            assert_eq!(cx.windows().len(), 2);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        // Dropping the core owner closes the publisher, which removes the overlay.
        drop(owner);
        cx.run_until_parked();
        cx.update(|_| {
            let windows = windows.borrow();
            assert!(windows.overlay_window().is_none());
            assert_eq!(windows.overlay_state(), &OverlayViewState::idle());
        });
        assert_editor_preserved(cx, editor, editor_handle);
    }

    #[gpui::test]
    fn preview_stream_updates_overlay_and_final_delivers_once(cx: &mut TestAppContext) {
        use crate::bridge::{AppOwner, SnapshotUpdate};
        use std::cell::RefCell as StdRefCell;
        use std::rc::Rc as StdRc;
        use voxa_core::{AppCommand, AppEvent, TranscriptOutcome};

        let (editor, editor_handle) = open_editor(cx);
        let (mut owner, bridge) = AppOwner::create();
        let windows = StdRc::new(StdRefCell::new(DesktopWindows::new(
            OverlayCapabilities::non_activating(),
        )));
        let latest_preview: StdRc<StdRefCell<Option<String>>> = StdRc::new(StdRefCell::new(None));

        let snapshot_windows = windows.clone();
        let snapshot_preview = latest_preview.clone();
        let preview_windows = windows.clone();
        let preview_text = latest_preview.clone();
        cx.update(|cx| {
            let subscription = bridge.subscribe_app(cx, move |cx, update| {
                let mut windows = snapshot_windows.borrow_mut();
                match update {
                    SnapshotUpdate::Snapshot(snapshot) => {
                        let mut state = OverlayViewState::from_snapshot(snapshot);
                        if state.is_active() {
                            state.preview = snapshot_preview.borrow().clone();
                        } else {
                            *snapshot_preview.borrow_mut() = None;
                        }
                        windows.sync_from_app(cx, state);
                    }
                    SnapshotUpdate::Disconnected => windows.close(cx),
                }
            });
            subscription.detach();
            let previews = bridge.subscribe_preview_app(cx, move |cx, preview| {
                let text = preview.text().map(str::to_owned);
                *preview_text.borrow_mut() = text.clone();
                preview_windows.borrow_mut().set_preview(cx, text);
            });
            previews.detach();
        });

        bridge
            .dispatch_command(AppCommand::SetLiveTranscription(true))
            .unwrap();
        assert!(owner.dispatch_next().unwrap().is_ok());
        bridge.dispatch_command(AppCommand::StartRecording).unwrap();
        assert!(owner.dispatch_next().unwrap().is_ok());
        let session = owner.active_session().expect("recording session");
        assert_eq!(
            owner.accept_event(AppEvent::RecordingStarted(session)),
            TranscriptOutcome::Accepted
        );
        cx.run_until_parked();

        let provisional = "héllo 世界";
        assert_eq!(
            owner.accept_event(AppEvent::Partial {
                session,
                sequence: 1,
                text: provisional.to_owned(),
            }),
            TranscriptOutcome::Preview
        );
        cx.run_until_parked();
        cx.update(|cx| {
            let windows = windows.borrow();
            let overlay = windows.overlay_window().expect("overlay open");
            assert_eq!(
                overlay_view_state(overlay, cx),
                OverlayViewState::recording().with_preview(provisional)
            );
        });
        assert_editor_preserved(cx, editor, editor_handle);

        bridge
            .dispatch_command(AppCommand::StopRecording(session))
            .unwrap();
        assert!(owner.dispatch_next().unwrap().is_ok());
        assert_eq!(
            owner.accept_event(AppEvent::CaptureFinalized(session)),
            TranscriptOutcome::Accepted
        );
        let TranscriptOutcome::Deliver(pending) = owner.accept_event(AppEvent::Completed {
            session,
            text: "Héllo, world.".to_owned(),
        }) else {
            panic!("expected one pending delivery");
        };
        assert_eq!(pending.text(), "Héllo, world.");
        cx.run_until_parked();
        cx.update(|cx| {
            let windows = windows.borrow();
            let overlay = windows.overlay_window().expect("overlay stays open");
            let state = overlay_view_state(overlay, cx);
            assert_eq!(state.phase, IndicatorPhase::Processing);
            assert_eq!(state.preview, None);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        assert!(owner.confirm_delivery(session));
        assert!(!owner.confirm_delivery(session));
        cx.run_until_parked();
        cx.update(|cx| {
            let windows = windows.borrow();
            assert!(windows.overlay_window().is_none());
            assert_eq!(cx.windows().len(), 1);
        });
        assert_editor_preserved(cx, editor, editor_handle);
    }

    #[gpui::test]
    fn unsupported_capabilities_fail_closed_without_activating_or_opening(cx: &mut TestAppContext) {
        let (editor, editor_handle) = open_editor(cx);
        let environment = OverlayEnvironment::new(vec![display(
            1,
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(0.0, 25.0, 1920.0, 1031.0),
            1.0,
            true,
        )]);
        let mut windows = DesktopWindows::new(OverlayCapabilities {
            non_activating_popup: false,
            positioned_window: true,
        });

        cx.update(|cx| {
            windows.sync(cx, &environment, OverlayViewState::recording());
            assert!(windows.overlay_window().is_none());
            assert_eq!(cx.windows().len(), 1);
            let fallback = *windows.fallback().expect("docked fallback");
            assert_eq!(
                fallback.reason,
                OverlayFallbackReason::NonActivatingOverlayUnsupported
            );
            assert_eq!(fallback.display_id, Some(DisplayId(1)));

            windows.show(cx, &environment, OverlayViewState::default());
            assert!(windows.overlay_window().is_none());
            assert_eq!(cx.windows().len(), 1);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        cx.update(|cx| {
            windows.set_capabilities(OverlayCapabilities::non_activating());
            windows.show(cx, &environment, OverlayViewState::default());
            assert!(windows.overlay_window().is_some());
            assert_eq!(windows.fallback(), None);
            assert_eq!(windows.overlay_state().phase, IndicatorPhase::Recording);
            assert_eq!(cx.windows().len(), 2);
        });
        assert_editor_preserved(cx, editor, editor_handle);

        cx.update(|cx| {
            windows.close(cx);
            assert_eq!(cx.windows().len(), 1);
        });
        assert_editor_preserved(cx, editor, editor_handle);
    }
}
