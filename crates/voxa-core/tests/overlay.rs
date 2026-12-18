//! Portable overlay placement, scaling, multi-monitor and capability tests.
//! No window system or hardware display is required.

use voxa_core::overlay::{
    DisplayDescriptor, DisplayId, DisplaySelectionReason, OverlayCapabilities,
    OverlayFallbackReason, OverlayPlacementError, OverlayPresentation, OverlayRequest, Rect, Size,
    place_overlay, plan_overlay, select_display,
};

fn primary_display() -> DisplayDescriptor {
    DisplayDescriptor::new(DisplayId(1), Rect::new(0.0, 0.0, 1920.0, 1080.0))
        .with_visible_bounds(Rect::new(0.0, 25.0, 1920.0, 1031.0))
        .with_scale_factor(1.0)
        .primary()
}

fn left_display() -> DisplayDescriptor {
    DisplayDescriptor::new(DisplayId(2), Rect::new(-2560.0, 0.0, 2560.0, 1440.0))
        .with_visible_bounds(Rect::new(-2560.0, 25.0, 2560.0, 1379.0))
        .with_scale_factor(1.0)
}

fn right_display() -> DisplayDescriptor {
    DisplayDescriptor::new(DisplayId(3), Rect::new(1920.0, 0.0, 1920.0, 1080.0))
        .with_visible_bounds(Rect::new(1920.0, 25.0, 1920.0, 1031.0))
        .with_scale_factor(1.0)
}

#[test]
fn anchor_overlap_selects_monitor_with_negative_coordinates() {
    let displays = [primary_display(), left_display(), right_display()];
    let anchor = Rect::new(-1500.0, 300.0, 800.0, 600.0);
    let selection = select_display(&displays, Some(anchor), Some(DisplayId(1))).unwrap();
    assert_eq!(selection.display.id, DisplayId(2));
    assert_eq!(selection.reason, DisplaySelectionReason::AnchorOverlap);

    let request = OverlayRequest::new(Size::new(240.0, 48.0))
        .with_anchor(anchor)
        .with_margin(24.0);
    let placement = place_overlay(&displays, &request).unwrap();
    assert_eq!(placement.display_id, DisplayId(2));
    assert_eq!(placement.bounds, Rect::new(-1400.0, 1332.0, 240.0, 48.0));
    assert!(placement.bounds.x < 0.0);
    assert!(placement.is_within(&left_display()));

    let spanning_right = Rect::new(1700.0, 100.0, 600.0, 400.0);
    let selection = select_display(&displays, Some(spanning_right), Some(DisplayId(1))).unwrap();
    assert_eq!(selection.display.id, DisplayId(3));
}

#[test]
fn display_overlap_ties_are_deterministic() {
    let first = DisplayDescriptor::new(DisplayId(10), Rect::new(0.0, 0.0, 1000.0, 1000.0));
    let second =
        DisplayDescriptor::new(DisplayId(11), Rect::new(0.0, 0.0, 1000.0, 1000.0)).primary();
    let overlap = [first, second];
    let anchor = Rect::new(100.0, 100.0, 200.0, 200.0);

    let by_primary = select_display(&overlap, Some(anchor), None).unwrap();
    assert_eq!(by_primary.display.id, DisplayId(11));
    assert_eq!(by_primary.reason, DisplaySelectionReason::AnchorOverlap);

    let by_preferred = select_display(&overlap, Some(anchor), Some(DisplayId(10))).unwrap();
    assert_eq!(by_preferred.display.id, DisplayId(10));

    let a = DisplayDescriptor::new(DisplayId(20), Rect::new(0.0, 0.0, 1000.0, 1000.0));
    let b = DisplayDescriptor::new(DisplayId(21), Rect::new(0.0, 0.0, 1000.0, 1000.0));
    let ordered = [a, b];
    let by_order = select_display(&ordered, Some(anchor), None).unwrap();
    assert_eq!(by_order.display.id, DisplayId(20));
}

#[test]
fn missing_anchor_and_removed_display_use_documented_fallbacks() {
    let displays = [primary_display(), left_display()];

    let preferred = select_display(&displays, None, Some(DisplayId(2))).unwrap();
    assert_eq!(preferred.display.id, DisplayId(2));
    assert_eq!(preferred.reason, DisplaySelectionReason::PreferredDisplay);

    let removed = select_display(&displays, None, Some(DisplayId(99))).unwrap();
    assert_eq!(removed.display.id, DisplayId(1));
    assert_eq!(removed.reason, DisplaySelectionReason::PrimaryDisplay);

    let off_screen = Rect::new(9000.0, 9000.0, 200.0, 200.0);
    let removed_with_offscreen =
        select_display(&displays, Some(off_screen), Some(DisplayId(99))).unwrap();
    assert_eq!(removed_with_offscreen.display.id, DisplayId(1));
    assert_eq!(
        removed_with_offscreen.reason,
        DisplaySelectionReason::PrimaryDisplay
    );

    let secondary_only = [left_display(), right_display()];
    let first = select_display(&secondary_only, None, Some(DisplayId(99))).unwrap();
    assert_eq!(first.display.id, DisplayId(2));
    assert_eq!(first.reason, DisplaySelectionReason::FirstDisplay);
}

#[test]
fn invalid_displays_and_inputs_fall_back_safely() {
    let mut nan_display =
        DisplayDescriptor::new(DisplayId(1), Rect::new(f32::NAN, 0.0, 100.0, 100.0));
    nan_display.is_primary = true;
    let zero_scale = DisplayDescriptor::new(DisplayId(2), Rect::new(0.0, 0.0, 800.0, 600.0))
        .with_scale_factor(0.0);
    let valid = DisplayDescriptor::new(DisplayId(3), Rect::new(0.0, 0.0, 800.0, 600.0));

    let candidates = [nan_display, zero_scale, valid];
    let selection = select_display(&candidates, None, None).unwrap();
    assert_eq!(selection.display.id, DisplayId(3));
    assert_eq!(selection.reason, DisplaySelectionReason::FirstDisplay);

    assert_eq!(
        place_overlay(&[], &OverlayRequest::new(Size::new(100.0, 20.0))),
        Err(OverlayPlacementError::NoUsableDisplay)
    );
    assert_eq!(
        place_overlay(&[nan_display], &OverlayRequest::new(Size::new(100.0, 20.0))),
        Err(OverlayPlacementError::NoUsableDisplay)
    );

    let invalid_anchor = Rect::new(f32::NAN, 0.0, 100.0, 100.0);
    let request = OverlayRequest::new(Size::new(100.0, 20.0))
        .with_anchor(invalid_anchor)
        .with_preferred_display(DisplayId(3))
        .with_margin(f32::NAN);
    let placement = place_overlay(&[valid], &request).unwrap();
    assert_eq!(placement.display_id, DisplayId(3));
    assert_eq!(placement.bounds, Rect::new(350.0, 580.0, 100.0, 20.0));

    for size in [
        Size::new(0.0, 20.0),
        Size::new(100.0, 0.0),
        Size::new(-1.0, 20.0),
        Size::new(f32::NAN, 20.0),
        Size::new(100.0, f32::INFINITY),
    ] {
        assert_eq!(
            place_overlay(&[valid], &OverlayRequest::new(size)),
            Err(OverlayPlacementError::InvalidOverlaySize)
        );
    }

    let mut malformed_work_area =
        DisplayDescriptor::new(DisplayId(4), Rect::new(0.0, 0.0, 800.0, 600.0))
            .with_visible_bounds(Rect::new(-100.0, -100.0, 1000.0, 800.0));
    let placement = place_overlay(
        &[malformed_work_area],
        &OverlayRequest::new(Size::new(100.0, 20.0)).with_margin(-10.0),
    )
    .unwrap();
    assert_eq!(placement.bounds, Rect::new(350.0, 580.0, 100.0, 20.0));
    assert!(placement.is_within(&malformed_work_area));
    malformed_work_area.visible_bounds = Rect::new(0.0, 0.0, 800.0, 600.0);
    assert_eq!(
        malformed_work_area.work_area(),
        Rect::new(0.0, 0.0, 800.0, 600.0)
    );
}

#[test]
fn bottom_center_placement_uses_visible_bounds_and_margin() {
    let display = primary_display();
    let placement = place_overlay(
        &[display],
        &OverlayRequest::new(Size::new(200.0, 40.0)).with_margin(24.0),
    )
    .unwrap();
    assert_eq!(placement.display_id, DisplayId(1));
    assert_eq!(placement.bounds, Rect::new(860.0, 992.0, 200.0, 40.0));
    assert_eq!(placement.scale_factor, 1.0);
    assert!(placement.is_within(&display));

    let zero_margin = OverlayRequest::new(Size::new(200.0, 40.0)).with_margin(-8.0);
    let placement = place_overlay(&[display], &zero_margin).unwrap();
    assert_eq!(placement.bounds, Rect::new(860.0, 1016.0, 200.0, 40.0));
}

#[test]
fn scale_changes_keep_logical_placement_on_screen_and_centered() {
    let scale_one = DisplayDescriptor::new(DisplayId(7), Rect::new(0.0, 0.0, 2560.0, 1440.0))
        .with_visible_bounds(Rect::new(0.0, 20.0, 2560.0, 1420.0))
        .with_scale_factor(1.0)
        .primary();
    let scale_two = DisplayDescriptor::new(DisplayId(7), Rect::new(0.0, 0.0, 1280.0, 720.0))
        .with_visible_bounds(Rect::new(0.0, 10.0, 1280.0, 710.0))
        .with_scale_factor(2.0)
        .primary();
    let request = OverlayRequest::new(Size::new(240.0, 48.0))
        .with_preferred_display(DisplayId(7))
        .with_margin(24.0);

    let at_one = place_overlay(&[scale_one], &request).unwrap();
    assert_eq!(at_one.display_id, DisplayId(7));
    assert_eq!(at_one.scale_factor, 1.0);
    assert_eq!(at_one.bounds, Rect::new(1160.0, 1368.0, 240.0, 48.0));
    assert!(at_one.is_within(&scale_one));

    let at_two = place_overlay(&[scale_two], &request).unwrap();
    assert_eq!(at_two.display_id, DisplayId(7));
    assert_eq!(at_two.scale_factor, 2.0);
    assert_eq!(at_two.bounds, Rect::new(520.0, 648.0, 240.0, 48.0));
    assert!(at_two.is_within(&scale_two));
    assert_eq!(
        (at_two.bounds.x + at_two.bounds.width / 2.0) - scale_two.work_area().width / 2.0,
        0.0
    );
    assert_eq!(
        scale_two.work_area().bottom() - at_two.bounds.bottom(),
        24.0
    );

    let same_logical_bounds = scale_one.with_scale_factor(2.0);
    let unchanged = place_overlay(&[same_logical_bounds], &request).unwrap();
    assert_eq!(unchanged.bounds, at_one.bounds);
    assert_eq!(unchanged.scale_factor, 2.0);
}

#[test]
fn tiny_displays_and_large_margins_shrink_and_clamp_without_overflow() {
    let tiny = DisplayDescriptor::new(DisplayId(5), Rect::new(10.0, 20.0, 80.0, 30.0));
    let request = OverlayRequest::new(Size::new(200.0, 40.0)).with_margin(24.0);
    let placement = place_overlay(&[tiny], &request).unwrap();
    assert_eq!(placement.bounds, Rect::new(10.0, 20.0, 80.0, 30.0));
    assert!(placement.is_within(&tiny));

    let tall_enough = OverlayRequest::new(Size::new(200.0, 20.0)).with_margin(1000.0);
    let placement = place_overlay(&[tiny], &tall_enough).unwrap();
    assert_eq!(placement.bounds, Rect::new(10.0, 20.0, 80.0, 20.0));
    assert!(placement.is_within(&tiny));

    let small = DisplayDescriptor::new(DisplayId(6), Rect::new(0.0, 0.0, 400.0, 300.0));
    let huge_margin = OverlayRequest::new(Size::new(200.0, 100.0)).with_margin(1000.0);
    let placement = place_overlay(&[small], &huge_margin).unwrap();
    assert_eq!(placement.bounds, Rect::new(100.0, 0.0, 200.0, 100.0));
    assert!(placement.is_within(&small));
}

#[test]
fn capability_policy_prefers_non_activating_overlay_and_fails_closed() {
    let displays = [primary_display(), left_display()];
    let anchor = Rect::new(-1500.0, 300.0, 800.0, 600.0);
    let request = OverlayRequest::new(Size::new(240.0, 48.0))
        .with_anchor(anchor)
        .with_preferred_display(DisplayId(1))
        .with_margin(24.0);
    let capabilities = OverlayCapabilities::non_activating();

    let presentation = plan_overlay(capabilities, &displays, &request);
    let OverlayPresentation::Floating(placement) = presentation else {
        panic!("expected a floating overlay, got {presentation:?}");
    };
    assert_eq!(placement, place_overlay(&displays, &request).unwrap());
    assert_eq!(placement.display_id, DisplayId(2));

    let activating_only = OverlayCapabilities {
        non_activating_popup: false,
        positioned_window: true,
    };
    let presentation = plan_overlay(activating_only, &displays, &request);
    assert_eq!(
        presentation,
        OverlayPresentation::Docked {
            fallback: voxa_core::overlay::OverlayFallback {
                reason: OverlayFallbackReason::NonActivatingOverlayUnsupported,
                display_id: Some(DisplayId(2)),
            }
        }
    );

    let no_positioning = OverlayCapabilities {
        non_activating_popup: true,
        positioned_window: false,
    };
    let presentation = plan_overlay(no_positioning, &displays, &request);
    assert_eq!(
        presentation,
        OverlayPresentation::Docked {
            fallback: voxa_core::overlay::OverlayFallback {
                reason: OverlayFallbackReason::WindowPositioningUnsupported,
                display_id: Some(DisplayId(2)),
            }
        }
    );

    let no_displays = plan_overlay(capabilities, &[], &request);
    assert_eq!(
        no_displays,
        OverlayPresentation::Docked {
            fallback: voxa_core::overlay::OverlayFallback {
                reason: OverlayFallbackReason::NoUsableDisplay,
                display_id: None,
            }
        }
    );

    let invalid_size = plan_overlay(
        capabilities,
        &displays,
        &OverlayRequest::new(Size::new(0.0, 48.0)).with_anchor(anchor),
    );
    assert_eq!(
        invalid_size,
        OverlayPresentation::Docked {
            fallback: voxa_core::overlay::OverlayFallback {
                reason: OverlayFallbackReason::InvalidOverlaySize,
                display_id: Some(DisplayId(2)),
            }
        }
    );
}
