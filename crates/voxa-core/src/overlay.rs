//! Portable recording-overlay placement and capability policy.
//!
//! Window systems differ in how they report displays, work areas and scaling.
//! This module keeps those decisions independent of GPUI so multi-monitor
//! placement, work-area clamping and focus-safety fallbacks can be tested with
//! simulated displays. Coordinates are logical pixels in the platform's global
//! top-left display space, which may include negative values.

use std::{error::Error, fmt};

/// Default distance between the overlay and the bottom of the visible work area.
pub const DEFAULT_OVERLAY_MARGIN: f32 = 24.0;

/// A stable identifier for a display while it remains connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DisplayId(pub u64);

impl DisplayId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for DisplayId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<DisplayId> for u64 {
    fn from(value: DisplayId) -> Self {
        value.0
    }
}

/// A logical size in the same space as [`Rect`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    /// A size is usable only when both dimensions are finite and positive.
    pub fn is_valid(self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width > 0.0 && self.height > 0.0
    }
}

/// A logical rectangle with a top-left origin and positive dimensions.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
    }

    pub fn is_valid(self) -> bool {
        self.is_finite() && self.width > 0.0 && self.height > 0.0
    }

    /// Intersection area in logical pixels, clamped to zero for disjoint or
    /// invalid rectangles.
    pub fn intersection_area(self, other: Self) -> f32 {
        if !self.is_valid() || !other.is_valid() {
            return 0.0;
        }
        let width = self.right().min(other.right()) - self.x.max(other.x);
        let height = self.bottom().min(other.bottom()) - self.y.max(other.y);
        if width > 0.0 && height > 0.0 {
            width * height
        } else {
            0.0
        }
    }

    pub fn contains_rect(self, inner: Self) -> bool {
        self.is_valid()
            && inner.is_valid()
            && inner.x >= self.x
            && inner.y >= self.y
            && inner.right() <= self.right()
            && inner.bottom() <= self.bottom()
    }
}

/// A connected display described in logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayDescriptor {
    pub id: DisplayId,
    /// Full logical display bounds.
    pub bounds: Rect,
    /// Work area excluding menu bars, docks and panels.
    pub visible_bounds: Rect,
    /// Logical-to-device scale factor; must be finite and positive.
    pub scale_factor: f32,
    /// Whether the platform designates this as the primary display.
    pub is_primary: bool,
}

impl DisplayDescriptor {
    pub fn new(id: DisplayId, bounds: Rect) -> Self {
        Self {
            id,
            bounds,
            visible_bounds: bounds,
            scale_factor: 1.0,
            is_primary: false,
        }
    }

    pub fn with_visible_bounds(mut self, visible_bounds: Rect) -> Self {
        self.visible_bounds = visible_bounds;
        self
    }

    pub fn with_scale_factor(mut self, scale_factor: f32) -> Self {
        self.scale_factor = scale_factor;
        self
    }

    pub fn primary(mut self) -> Self {
        self.is_primary = true;
        self
    }

    /// Whether this display can safely take part in placement.
    pub fn is_usable(&self) -> bool {
        self.bounds.is_valid()
            && self.visible_bounds.is_valid()
            && self.scale_factor.is_finite()
            && self.scale_factor > 0.0
    }

    /// The work area clamped to the display's own bounds. Malformed platform
    /// work areas fall back to the display bounds instead of escaping the screen.
    pub fn work_area(&self) -> Rect {
        if !self.is_usable() {
            return Rect::default();
        }
        let left = self.bounds.x.max(self.visible_bounds.x);
        let top = self.bounds.y.max(self.visible_bounds.y);
        let right = self.bounds.right().min(self.visible_bounds.right());
        let bottom = self.bounds.bottom().min(self.visible_bounds.bottom());
        let clamped = Rect::new(left, top, right - left, bottom - top);
        if clamped.is_valid() {
            clamped
        } else {
            self.bounds
        }
    }
}

/// Inputs for choosing a display and placing the overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayRequest {
    /// The active editor or focused window in global logical coordinates.
    pub anchor: Option<Rect>,
    /// The active/preferred display when the anchor does not identify one.
    pub preferred_display: Option<DisplayId>,
    /// Desired logical overlay size. It is shrunk to fit a tiny work area.
    pub size: Size,
    /// Distance from the bottom work-area edge. Invalid values become zero.
    pub margin: f32,
}

impl OverlayRequest {
    pub fn new(size: Size) -> Self {
        Self {
            anchor: None,
            preferred_display: None,
            size,
            margin: DEFAULT_OVERLAY_MARGIN,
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

    pub fn with_margin(mut self, margin: f32) -> Self {
        self.margin = margin;
        self
    }
}

/// A logical window rectangle already placed inside the selected work area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayPlacement {
    pub display_id: DisplayId,
    pub bounds: Rect,
    pub scale_factor: f32,
}

impl OverlayPlacement {
    pub fn is_within(self, display: &DisplayDescriptor) -> bool {
        display.id == self.display_id && display.work_area().contains_rect(self.bounds)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayPlacementError {
    InvalidOverlaySize,
    NoUsableDisplay,
}

impl fmt::Display for OverlayPlacementError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOverlaySize => {
                formatter.write_str("overlay size must be finite and positive")
            }
            Self::NoUsableDisplay => formatter.write_str("no usable display is available"),
        }
    }
}

impl Error for OverlayPlacementError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplaySelectionReason {
    /// The anchor overlapped this display (largest area, deterministic ties).
    AnchorOverlap,
    /// The anchor was absent, invalid or outside every display.
    PreferredDisplay,
    /// Neither an anchor nor a connected preferred display was available.
    PrimaryDisplay,
    /// No primary display was marked; use the first usable descriptor.
    FirstDisplay,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplaySelection<'a> {
    pub display: &'a DisplayDescriptor,
    pub reason: DisplaySelectionReason,
}

/// Choose the display using deterministic rules:
///
/// 1. Valid anchor rectangles select the usable display with the greatest
///    intersection area. Ties prefer the requested preferred display, then the
///    primary display, then descriptor order.
/// 2. A missing, invalid or off-screen anchor falls back to the preferred
///    display if that ID is still connected.
/// 3. A removed preferred display or missing anchor falls back to the primary
///    display, then the first usable descriptor.
pub fn select_display(
    displays: &[DisplayDescriptor],
    anchor: Option<Rect>,
    preferred_display: Option<DisplayId>,
) -> Result<DisplaySelection<'_>, OverlayPlacementError> {
    let anchor = anchor.filter(|rect| rect.is_valid());
    if let Some(anchor) = anchor {
        let mut best: Option<(usize, f32)> = None;
        for (index, display) in displays.iter().enumerate() {
            if !display.is_usable() {
                continue;
            }
            let overlap = display.bounds.intersection_area(anchor);
            if overlap <= 0.0 {
                continue;
            }
            let better = match best {
                None => true,
                Some((best_index, best_overlap)) => {
                    overlap > best_overlap
                        || (overlap == best_overlap
                            && tie_breaks_before(display, &displays[best_index], preferred_display))
                }
            };
            if better {
                best = Some((index, overlap));
            }
        }
        if let Some((index, _)) = best {
            return Ok(DisplaySelection {
                display: &displays[index],
                reason: DisplaySelectionReason::AnchorOverlap,
            });
        }
    }

    if let Some(preferred) = preferred_display
        && let Some(display) = displays
            .iter()
            .find(|display| display.id == preferred && display.is_usable())
    {
        return Ok(DisplaySelection {
            display,
            reason: DisplaySelectionReason::PreferredDisplay,
        });
    }

    if let Some(display) = displays
        .iter()
        .find(|display| display.is_usable() && display.is_primary)
    {
        return Ok(DisplaySelection {
            display,
            reason: DisplaySelectionReason::PrimaryDisplay,
        });
    }

    displays
        .iter()
        .find(|display| display.is_usable())
        .map(|display| DisplaySelection {
            display,
            reason: DisplaySelectionReason::FirstDisplay,
        })
        .ok_or(OverlayPlacementError::NoUsableDisplay)
}

fn tie_breaks_before(
    candidate: &DisplayDescriptor,
    current: &DisplayDescriptor,
    preferred_display: Option<DisplayId>,
) -> bool {
    let candidate_preferred = Some(candidate.id) == preferred_display;
    let current_preferred = Some(current.id) == preferred_display;
    if candidate_preferred != current_preferred {
        return candidate_preferred;
    }
    candidate.is_primary && !current.is_primary
}

/// Place the overlay at the bottom-center of the selected display's work area,
/// clamped on-screen. A work area smaller than the requested overlay shrinks
/// the returned bounds so tiny displays remain safe.
pub fn place_overlay(
    displays: &[DisplayDescriptor],
    request: &OverlayRequest,
) -> Result<OverlayPlacement, OverlayPlacementError> {
    if !request.size.is_valid() {
        return Err(OverlayPlacementError::InvalidOverlaySize);
    }
    let selection = select_display(displays, request.anchor, request.preferred_display)?;
    let display = selection.display;
    let work_area = display.work_area();
    let width = request.size.width.min(work_area.width);
    let height = request.size.height.min(work_area.height);
    let margin = if request.margin.is_finite() && request.margin > 0.0 {
        request.margin
    } else {
        0.0
    };

    let min_x = work_area.x;
    let max_x = work_area.right() - width;
    let centered_x = work_area.x + (work_area.width - width) * 0.5;
    let x = centered_x.clamp(min_x, max_x);

    let min_y = work_area.y;
    let max_y = work_area.bottom() - height;
    let y = (work_area.bottom() - margin - height).clamp(min_y, max_y);

    Ok(OverlayPlacement {
        display_id: display.id,
        bounds: Rect::new(x, y, width, height),
        scale_factor: display.scale_factor,
    })
}

/// What the window system can safely provide for the recording indicator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayCapabilities {
    /// The platform can show a popup/panel without activating it or moving
    /// keyboard focus away from the active editor.
    pub non_activating_popup: bool,
    /// The platform can position a popup on a chosen display/work area.
    pub positioned_window: bool,
}

impl OverlayCapabilities {
    /// A window system that supports both requirements above.
    pub const fn non_activating() -> Self {
        Self {
            non_activating_popup: true,
            positioned_window: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayFallbackReason {
    /// The platform cannot guarantee a popup that leaves focus in the editor.
    NonActivatingOverlayUnsupported,
    /// The platform cannot place a separate popup on the chosen display.
    WindowPositioningUnsupported,
    /// No connected display produced usable placement bounds.
    NoUsableDisplay,
    /// The requested overlay size was not usable.
    InvalidOverlaySize,
    /// The platform failed to create the non-activating overlay window.
    OverlayWindowUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayFallback {
    pub reason: OverlayFallbackReason,
    /// A display that can host the docked/status fallback, when known.
    pub display_id: Option<DisplayId>,
}

/// The safe result of overlay policy evaluation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayPresentation {
    /// A separate popup can be shown without stealing focus.
    Floating(OverlayPlacement),
    /// Fail closed: render a docked/status indicator inside an existing
    /// non-focus-stealing surface, or omit the indicator. Never open an
    /// activating window or call activate/focus as a fallback.
    Docked { fallback: OverlayFallback },
}

/// Decide whether Voxa may open a non-activating floating overlay. Any
/// unsupported capability or unusable placement fails closed to a docked
/// status presentation that never activates a window or steals focus.
pub fn plan_overlay(
    capabilities: OverlayCapabilities,
    displays: &[DisplayDescriptor],
    request: &OverlayRequest,
) -> OverlayPresentation {
    let anchor = request.anchor.filter(|rect| rect.is_valid());
    let fallback_display = select_display(displays, anchor, request.preferred_display)
        .ok()
        .map(|selection| selection.display.id);

    if !capabilities.non_activating_popup {
        return OverlayPresentation::Docked {
            fallback: OverlayFallback {
                reason: OverlayFallbackReason::NonActivatingOverlayUnsupported,
                display_id: fallback_display,
            },
        };
    }
    if !capabilities.positioned_window {
        return OverlayPresentation::Docked {
            fallback: OverlayFallback {
                reason: OverlayFallbackReason::WindowPositioningUnsupported,
                display_id: fallback_display,
            },
        };
    }

    match place_overlay(displays, request) {
        Ok(placement) => OverlayPresentation::Floating(placement),
        Err(OverlayPlacementError::NoUsableDisplay) => OverlayPresentation::Docked {
            fallback: OverlayFallback {
                reason: OverlayFallbackReason::NoUsableDisplay,
                display_id: None,
            },
        },
        Err(OverlayPlacementError::InvalidOverlaySize) => OverlayPresentation::Docked {
            fallback: OverlayFallback {
                reason: OverlayFallbackReason::InvalidOverlaySize,
                display_id: fallback_display,
            },
        },
    }
}
