//! Central visual tokens for the GPUI desktop surface.
//!
//! Every color, type role, spacing step, radius and window measurement used by
//! the prototype views comes from this module. [`Theme::for_window`] follows the
//! operating system appearance (light or dark, including vibrant variants), and
//! views update through `observe_window_appearance` when the system appearance
//! changes. Contrast and layout checks live with the tokens so new appearances
//! cannot drift from the shared palette.

use gpui::{BoxShadow, FontWeight, Rgba, Styled, Window, WindowAppearance, point, px};

/// System UI font family shared by the GPUI surface.
#[cfg(not(target_os = "windows"))]
pub const SYSTEM_FONT: &str = ".SystemUIFont";
#[cfg(target_os = "windows")]
pub const SYSTEM_FONT: &str = "Segoe UI";

/// Coarse appearance selected from the operating system.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeAppearance {
    #[default]
    Light,
    Dark,
}

impl ThemeAppearance {
    pub fn from_window_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Light,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Dark,
        }
    }
}

impl From<WindowAppearance> for ThemeAppearance {
    fn from(appearance: WindowAppearance) -> Self {
        Self::from_window_appearance(appearance)
    }
}

/// One typography role.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyleToken {
    pub family: &'static str,
    pub size: f32,
    pub line_height: f32,
    pub weight: FontWeight,
}

impl TextStyleToken {
    const fn new(size: f32, line_height: f32, weight: FontWeight) -> Self {
        Self {
            family: SYSTEM_FONT,
            size,
            line_height,
            weight,
        }
    }
}

/// Named text roles used by every view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Typography {
    pub display: TextStyleToken,
    pub heading: TextStyleToken,
    pub body: TextStyleToken,
    pub label: TextStyleToken,
    pub small: TextStyleToken,
    pub caption: TextStyleToken,
}

impl Typography {
    pub const fn standard() -> Self {
        Self {
            display: TextStyleToken::new(30.0, 38.0, FontWeight::SEMIBOLD),
            heading: TextStyleToken::new(20.0, 26.0, FontWeight::SEMIBOLD),
            body: TextStyleToken::new(15.0, 22.0, FontWeight::NORMAL),
            label: TextStyleToken::new(14.0, 20.0, FontWeight::MEDIUM),
            small: TextStyleToken::new(13.0, 18.0, FontWeight::NORMAL),
            caption: TextStyleToken::new(12.0, 16.0, FontWeight::MEDIUM),
        }
    }

    /// All text roles in descending size order for consistency audits.
    #[cfg(test)]
    pub const fn all(self) -> [TextStyleToken; 6] {
        [
            self.display,
            self.heading,
            self.body,
            self.label,
            self.small,
            self.caption,
        ]
    }
}

/// Four-pixel spacing ramp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spacing {
    pub none: f32,
    pub xxs: f32,
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
    pub xxl: f32,
}

impl Spacing {
    pub const fn standard() -> Self {
        Self {
            none: 0.0,
            xxs: 2.0,
            xs: 4.0,
            sm: 8.0,
            md: 12.0,
            lg: 16.0,
            xl: 24.0,
            xxl: 32.0,
        }
    }

    #[cfg(test)]
    pub const fn all(self) -> [f32; 8] {
        [
            self.none, self.xxs, self.xs, self.sm, self.md, self.lg, self.xl, self.xxl,
        ]
    }
}

/// Shared corner radii.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radii {
    pub control: f32,
    pub panel: f32,
    pub pill: f32,
}

impl Radii {
    pub const fn standard() -> Self {
        Self {
            control: 6.0,
            panel: 8.0,
            pill: 999.0,
        }
    }
}

/// Focus ring geometry shared by every keyboard-focusable control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusTokens {
    pub ring_width: f32,
    pub ring_offset: f32,
}

impl FocusTokens {
    pub const fn standard() -> Self {
        Self {
            ring_width: 2.0,
            ring_offset: 1.5,
        }
    }
}

/// Dashboard and overlay measurements used across views and window setup.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutTokens {
    pub dashboard_width: f32,
    pub dashboard_height: f32,
    pub dashboard_min_width: f32,
    pub dashboard_min_height: f32,
    pub sidebar_width: f32,
    pub sidebar_item_height: f32,
    pub overlay_width: f32,
    pub overlay_height: f32,
}

impl LayoutTokens {
    pub const fn standard() -> Self {
        Self {
            dashboard_width: 740.0,
            dashboard_height: 570.0,
            dashboard_min_width: 620.0,
            dashboard_min_height: 530.0,
            sidebar_width: 195.0,
            sidebar_item_height: 36.0,
            overlay_width: 200.0,
            overlay_height: 40.0,
        }
    }
}

/// Semantic colors for one appearance. All colors are opaque.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub canvas: Rgba,
    pub sidebar: Rgba,
    pub sidebar_hover: Rgba,
    pub sidebar_selected: Rgba,
    pub surface: Rgba,
    pub surface_hover: Rgba,
    pub border: Rgba,
    pub border_focus: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_accent: Rgba,
    pub accent: Rgba,
    pub text_on_accent: Rgba,
    pub danger: Rgba,
    pub warning: Rgba,
    pub overlay_background: Rgba,
    pub overlay_text: Rgba,
}

impl Palette {
    pub fn light() -> Self {
        Self {
            canvas: gpui::rgb(0xf5f2e9),
            sidebar: gpui::rgb(0xeaf0e2),
            sidebar_hover: gpui::rgb(0xdfe8d6),
            sidebar_selected: gpui::rgb(0xd3e3ca),
            surface: gpui::rgb(0xfbfaf5),
            surface_hover: gpui::rgb(0xe8ede4),
            border: gpui::rgb(0x828c7d),
            border_focus: gpui::rgb(0x1d6044),
            text_primary: gpui::rgb(0x1d2c23),
            text_secondary: gpui::rgb(0x465246),
            text_accent: gpui::rgb(0x15543a),
            accent: gpui::rgb(0x1d6044),
            text_on_accent: gpui::rgb(0xffffff),
            danger: gpui::rgb(0x983122),
            warning: gpui::rgb(0x754015),
            overlay_background: gpui::rgb(0x163c2b),
            overlay_text: gpui::rgb(0xf5fafb),
        }
    }

    pub fn dark() -> Self {
        Self {
            canvas: gpui::rgb(0x15212c),
            sidebar: gpui::rgb(0x10202a),
            sidebar_hover: gpui::rgb(0x27414b),
            sidebar_selected: gpui::rgb(0x265653),
            surface: gpui::rgb(0x1b2a36),
            surface_hover: gpui::rgb(0x27414b),
            border: gpui::rgb(0x627883),
            border_focus: gpui::rgb(0x95f2dc),
            text_primary: gpui::rgb(0xf5fafb),
            text_secondary: gpui::rgb(0xc2d8d5),
            text_accent: gpui::rgb(0x95f2dc),
            accent: gpui::rgb(0x2c7564),
            text_on_accent: gpui::rgb(0xf7fffd),
            danger: gpui::rgb(0xf3b3b3),
            warning: gpui::rgb(0xf0c674),
            overlay_background: gpui::rgb(0x163c2b),
            overlay_text: gpui::rgb(0xf5fafb),
        }
    }
}

/// Complete visual token set for one system appearance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub appearance: ThemeAppearance,
    pub palette: Palette,
    pub typography: Typography,
    pub spacing: Spacing,
    pub radii: Radii,
    pub focus: FocusTokens,
    pub layout: LayoutTokens,
}

impl Theme {
    pub fn light() -> Self {
        Self {
            appearance: ThemeAppearance::Light,
            palette: Palette::light(),
            typography: Typography::standard(),
            spacing: Spacing::standard(),
            radii: Radii::standard(),
            focus: FocusTokens::standard(),
            layout: LayoutTokens::standard(),
        }
    }

    pub fn dark() -> Self {
        Self {
            appearance: ThemeAppearance::Dark,
            palette: Palette::dark(),
            typography: Typography::standard(),
            spacing: Spacing::standard(),
            radii: Radii::standard(),
            focus: FocusTokens::standard(),
            layout: LayoutTokens::standard(),
        }
    }

    /// Outer focus ring painted via zero-blur box shadow so layout bounds stay
    /// stable when keyboard focus moves.
    pub fn focus_ring_shadows(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: self.palette.border_focus.into(),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(self.focus.ring_width),
        }]
    }

    /// Two-layer focus ring for controls filled with `palette.accent`, adding a
    /// canvas separation ring before the outer focus ring.
    pub fn focus_ring_on_accent_shadows(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: self.palette.canvas.into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(self.focus.ring_offset),
            },
            BoxShadow {
                color: self.palette.border_focus.into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(self.focus.ring_offset + self.focus.ring_width),
            },
        ]
    }

    pub fn from_appearance(appearance: ThemeAppearance) -> Self {
        match appearance {
            ThemeAppearance::Light => Self::light(),
            ThemeAppearance::Dark => Self::dark(),
        }
    }

    /// Resolve the theme for the current OS window appearance.
    pub fn for_window(window: &Window) -> Self {
        Self::from_appearance(window.appearance().into())
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::light()
    }
}

/// Apply one centralized typography token to a GPUI element.
pub trait StyledText: Styled + Sized {
    fn text_token(mut self, token: TextStyleToken) -> Self {
        self = self
            .font_family(token.family)
            .text_size(px(token.size))
            .line_height(px(token.line_height))
            .font_weight(token.weight);
        self
    }
}

impl<T: Styled> StyledText for T {}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(value: f32) -> f32 {
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }

    fn luminance(color: Rgba) -> f32 {
        0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
    }

    fn contrast_ratio(foreground: Rgba, background: Rgba) -> f32 {
        let first = luminance(foreground);
        let second = luminance(background);
        let (lighter, darker) = if first >= second {
            (first, second)
        } else {
            (second, first)
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    fn assert_contrast(
        appearance: ThemeAppearance,
        foreground: Rgba,
        background: Rgba,
        minimum: f32,
        label: &str,
    ) {
        let ratio = contrast_ratio(foreground, background);
        assert!(
            ratio >= minimum,
            "{appearance:?} {label} contrast {ratio:.2} is below {minimum:.2}"
        );
    }

    #[test]
    fn system_appearances_map_to_light_and_dark_themes() {
        for (appearance, expected) in [
            (WindowAppearance::Light, ThemeAppearance::Light),
            (WindowAppearance::VibrantLight, ThemeAppearance::Light),
            (WindowAppearance::Dark, ThemeAppearance::Dark),
            (WindowAppearance::VibrantDark, ThemeAppearance::Dark),
        ] {
            let theme = Theme::from_appearance(appearance.into());
            assert_eq!(theme.appearance, expected);
            assert_eq!(
                ThemeAppearance::from_window_appearance(appearance),
                expected
            );
        }
        assert_eq!(Theme::light().palette, Palette::light());
        assert_eq!(Theme::dark().palette, Palette::dark());
        assert_ne!(Theme::light().palette.canvas, Theme::dark().palette.canvas);
    }

    #[test]
    fn light_and_dark_palettes_meet_contrast_targets() {
        for theme in [Theme::light(), Theme::dark()] {
            let p = theme.palette;
            let appearance = theme.appearance;
            for background in [
                ("canvas", p.canvas),
                ("sidebar", p.sidebar),
                ("sidebar_hover", p.sidebar_hover),
                ("sidebar_selected", p.sidebar_selected),
                ("surface", p.surface),
                ("surface_hover", p.surface_hover),
            ] {
                assert_contrast(
                    appearance,
                    p.text_primary,
                    background.1,
                    7.0,
                    &format!("primary on {}", background.0),
                );
            }
            for background in [
                ("canvas", p.canvas),
                ("sidebar", p.sidebar),
                ("surface", p.surface),
            ] {
                assert_contrast(
                    appearance,
                    p.text_secondary,
                    background.1,
                    4.5,
                    &format!("secondary on {}", background.0),
                );
            }
            assert_contrast(
                appearance,
                p.text_accent,
                p.sidebar_selected,
                4.5,
                "selected label",
            );
            assert_contrast(appearance, p.text_on_accent, p.accent, 4.5, "accent button");
            assert_contrast(appearance, p.danger, p.canvas, 4.5, "danger on canvas");
            assert_contrast(appearance, p.danger, p.surface, 4.5, "danger on surface");
            assert_contrast(appearance, p.warning, p.canvas, 4.5, "warning on canvas");
            assert_contrast(appearance, p.warning, p.surface, 4.5, "warning on surface");
            assert_contrast(
                appearance,
                p.overlay_text,
                p.overlay_background,
                7.0,
                "overlay text",
            );
            assert_contrast(
                appearance,
                p.border_focus,
                p.canvas,
                3.0,
                "focus ring on canvas",
            );
            assert_contrast(
                appearance,
                p.border_focus,
                p.surface,
                3.0,
                "focus ring on surface",
            );
            assert_contrast(
                appearance,
                p.border_focus,
                p.sidebar,
                3.0,
                "focus ring on sidebar",
            );
            assert_contrast(
                appearance,
                p.border_focus,
                p.sidebar_selected,
                3.0,
                "focus ring on selected sidebar row",
            );
            assert_contrast(appearance, p.border, p.canvas, 3.0, "border on canvas");
            assert_contrast(appearance, p.border, p.surface, 3.0, "border on surface");
            assert_contrast(appearance, p.border, p.sidebar, 3.0, "border on sidebar");
            for (name, color) in [
                ("canvas", p.canvas),
                ("surface", p.surface),
                ("border", p.border),
                ("text_primary", p.text_primary),
                ("overlay_background", p.overlay_background),
            ] {
                assert_eq!(color.a, 1.0, "{appearance:?} {name} must be opaque");
            }
        }
    }

    #[test]
    fn tokens_are_consistent_across_display_scales() {
        // Logical values are resolution independent; physical metrics must stay
        // legible and non-overlapping at common macOS and scaled desktop factors.
        for theme in [Theme::light(), Theme::dark()] {
            let spacing = theme.spacing.all();
            for pair in spacing.windows(2) {
                assert!(pair[0] < pair[1], "spacing ramp must increase: {spacing:?}");
            }
            assert!(theme.radii.control > 0.0);
            assert!(theme.radii.panel >= theme.radii.control);
            assert!(theme.radii.pill >= theme.layout.overlay_height / 2.0);
            let tokens = theme.typography.all();
            for pair in tokens.windows(2) {
                assert!(
                    pair[0].size >= pair[1].size,
                    "type ramp must not grow downward"
                );
            }
            for token in tokens {
                assert_eq!(token.family, SYSTEM_FONT);
                assert!(token.line_height >= token.size, "line height clips glyphs");
                assert!(token.size >= 12.0, "text below 12 px is hard to read");
            }
            let layout = theme.layout;
            let content_min = 280.0;
            assert!(
                layout.dashboard_min_width
                    >= layout.sidebar_width + 2.0 * theme.spacing.xl + content_min
            );
            assert!(
                layout.dashboard_min_height
                    >= 2.0 * theme.spacing.xl
                        + theme.typography.display.line_height
                        + 3.0 * theme.spacing.md
                        + 4.0 * theme.typography.label.line_height
            );
            assert!(
                layout.sidebar_item_height
                    >= theme.typography.label.line_height + 2.0 * theme.spacing.xs
            );
            assert!(
                layout.overlay_height
                    >= 2.0 * theme.spacing.sm + theme.typography.label.line_height
            );
            assert!(layout.overlay_width >= 2.0 * theme.spacing.md + 120.0);

            for scale in [1.0f32, 1.25, 1.5, 2.0, 3.0] {
                for token in tokens {
                    let physical_size = token.size * scale;
                    let physical_line = token.line_height * scale;
                    assert!(physical_size.is_finite() && physical_size >= 12.0);
                    assert!(physical_line.is_finite() && physical_line >= physical_size);
                }
                let device_overlay_height = layout.overlay_height * scale;
                assert!(device_overlay_height >= 40.0);
                let control_radius = theme.radii.control * scale;
                assert!(control_radius >= 6.0 && control_radius <= device_overlay_height / 2.0);
                let stroke = 1.0 * scale;
                assert!(stroke >= 1.0, "borders must remain visible at {scale}x");
                assert!(
                    theme.focus.ring_width * scale >= 2.0,
                    "focus ring must remain >= 2 px at {scale}x"
                );
                assert!(theme.focus.ring_offset > 0.0);
                assert_eq!(theme.focus_ring_shadows().len(), 1);
                assert_eq!(theme.focus_ring_on_accent_shadows().len(), 2);
                assert!(contrast_ratio(theme.palette.text_primary, theme.palette.canvas) >= 7.0);
            }
        }
    }
}
