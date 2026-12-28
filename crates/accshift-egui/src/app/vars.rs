//! Typed style values, filled from the resolved theme once per theme change.
//!
//! One field per CSS custom property a ported component reads, named after
//! the property (`--bg-card` is `bg_card`). Components never look a variable
//! up by name at draw time. A component port adds the fields it needs here,
//! with the property in its doc line, and fills them in [`Vars::new`].

use accshift_theme::ResolvedTheme;

use crate::theme::Rgba;
use crate::ui::css;
use crate::ui::paint::{BoxShadow, Gradient};

#[derive(Clone, Debug, PartialEq)]
pub struct Vars {
    /// `--bg`: the window fill `.app-shell` paints (translucent on glass).
    pub bg: Rgba,
    /// `--bg-solid`: `--bg` at full opacity (macOS title bar).
    pub bg_solid: Rgba,
    /// `--bg-image`: the theme's gradients over `--bg`, first on top. Empty
    /// for `none`.
    pub bg_image: Vec<Gradient>,
    /// `--bg-card`.
    pub bg_card: Rgba,
    /// `--bg-card-hover`.
    pub bg_card_hover: Rgba,
    /// `--card-bg-image`: the theme's card gradients, first on top. Empty
    /// for `none`.
    pub card_bg_image: Vec<Gradient>,
    /// `--bg-muted`.
    pub bg_muted: Rgba,
    /// `--bg-elevated`.
    pub bg_elevated: Rgba,
    /// `--bg-input`.
    pub bg_input: Rgba,
    /// `--bg-overlay`.
    pub bg_overlay: Rgba,
    /// `--fg`.
    pub fg: Rgba,
    /// `--fg-muted`.
    pub fg_muted: Rgba,
    /// `--fg-subtle`.
    pub fg_subtle: Rgba,
    /// `--border`.
    pub border: Rgba,
    /// `--border-width`, CSS px.
    pub border_width: f32,
    /// `--border-style` is `none`: borders drawn with it vanish.
    pub border_style_none: bool,
    /// `--danger`.
    pub danger: Rgba,
    /// `--afk-text`: the AFK screen's wordmark and version.
    pub afk_text: Rgba,
    /// `--success`.
    pub success: Rgba,
    /// `--warning`.
    pub warning: Rgba,
    /// `--elevation-medium`, first on top.
    pub elevation_medium: Vec<BoxShadow>,
    /// `--accent`.
    pub accent: Rgba,
    /// `--accent-text`.
    pub accent_text: Rgba,
    /// `--motion-page-entrance`, seconds: 0, see [`Vars::new`].
    pub motion_page_entrance: f64,
    /// `--motion-card-entrance`, seconds: 0, see [`Vars::new`].
    pub motion_card_entrance: f64,
    /// `--motion-avatar-fade`, seconds.
    pub motion_avatar_fade: f64,
    /// `--radius-sm`, CSS px.
    pub radius_sm: f32,
    /// `--radius-md`, CSS px (`--grid-card-radius`).
    pub radius_md: f32,
    /// `--avatar-radius`, CSS px (`var(--avatar-radius-default, 6px)`; a
    /// percentage falls back to 6 px until the full account card lands).
    pub avatar_radius: f32,
    /// `--density-scale`.
    pub density_scale: f32,
    /// `--motion-avatar-defer`, seconds.
    pub motion_avatar_defer: f64,
    /// `--line-height` (unitless), the body's `line-height`.
    pub line_height: f32,
    /// The theme's dark colour scheme: it picks the outer colour of the
    /// focus ring.
    pub dark: bool,
    /// `--overlay-blur`, CSS px: the dialogs' `backdrop-filter: blur()`.
    pub overlay_blur: f32,
}

/// `accshift_theme::Rgba` (channels 0 to 1) in the painter's colour type
/// (channels 0 to 255, alpha 0 to 1).
pub fn rgba(c: accshift_theme::Rgba) -> Rgba {
    Rgba::new(c.r * 255.0, c.g * 255.0, c.b * 255.0, c.a)
}

impl Vars {
    pub fn new(theme: &ResolvedTheme) -> Vars {
        let color = |name: &str| theme.color(name).map(rgba).unwrap_or(Rgba::TRANSPARENT);
        let images = |name: &str| -> Vec<Gradient> {
            theme
                .substitute(name)
                .map(|value| {
                    let value = value.trim();
                    if value.is_empty() || value == "none" {
                        return Vec::new();
                    }
                    css::split_top(value, ',')
                        .into_iter()
                        .filter_map(css::gradient)
                        .collect()
                })
                .unwrap_or_default()
        };
        let seconds = |name: &str, default: f32| {
            f64::from(theme.duration_ms(name).unwrap_or(default)) / 1000.0
        };
        let density_scale = theme
            .number("--density-scale")
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0);
        Vars {
            bg: color("--bg"),
            bg_solid: color("--bg-solid"),
            bg_image: images("--bg-image"),
            bg_card: color("--bg-card"),
            bg_card_hover: color("--bg-card-hover"),
            card_bg_image: images("--card-bg-image"),
            bg_muted: color("--bg-muted"),
            bg_elevated: color("--bg-elevated"),
            bg_input: color("--bg-input"),
            bg_overlay: color("--bg-overlay"),
            fg: color("--fg"),
            fg_muted: color("--fg-muted"),
            fg_subtle: color("--fg-subtle"),
            border: color("--border"),
            border_width: theme.length_px("--border-width").unwrap_or(1.0),
            border_style_none: theme
                .substitute("--border-style")
                .is_some_and(|style| style.trim() == "none"),
            danger: color("--danger"),
            afk_text: color("--afk-text"),
            success: color("--success"),
            warning: color("--warning"),
            elevation_medium: theme
                .substitute("--elevation-medium")
                .and_then(|value| css::shadows(&value))
                .unwrap_or_default(),
            accent: color("--accent"),
            accent_text: color("--accent-text"),
            // No entrances: a panel, a list or a card that fades in from
            // `opacity: 0` (200 and 260 ms in the theme) reads as loading.
            // A 0 s animation does nothing, as in CSS.
            motion_page_entrance: 0.0,
            motion_card_entrance: 0.0,
            motion_avatar_fade: seconds("--motion-avatar-fade", 220.0),
            radius_sm: theme.length_px("--radius-sm").unwrap_or(4.0),
            radius_md: theme.length_px("--radius-md").unwrap_or(8.0),
            avatar_radius: theme.length_px("--avatar-radius").unwrap_or(6.0),
            density_scale,
            dark: true,
            motion_avatar_defer: seconds("--motion-avatar-defer", 380.0),
            line_height: theme
                .number("--line-height")
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(1.5),
            overlay_blur: theme.length_px("--overlay-blur").unwrap_or(4.0),
        }
    }

    /// Faint text on a settings row, whose fill is lighter than the card: in a
    /// dark theme `--fg-subtle` alone falls under 4.5:1 there.
    pub fn fg_subtle_raised(&self) -> Rgba {
        if self.dark {
            self.fg_subtle.mix(0.6, self.fg)
        } else {
            self.fg_subtle
        }
    }

    /// A dialog's fill: `--bg-overlay` with nothing showing through.
    pub fn bg_dialog(&self) -> Rgba {
        self.bg_overlay.alpha(1.0)
    }

    /// The text of a tinted badge or error in `tone`: `on_dark` in a dark
    /// theme, a deep shade of the tone in a light one.
    pub fn tone_text(&self, tone: Rgba, on_dark: Rgba) -> Rgba {
        if self.dark {
            on_dark
        } else {
            tone.mix(0.3, self.fg)
        }
    }

    /// `--grid-card-width`: `calc(100px * var(--density-scale))`.
    pub fn grid_card_width(&self) -> f32 {
        100.0 * self.density_scale
    }

    /// `--grid-card-min-height`: `calc(136px * var(--density-scale))`.
    pub fn grid_card_min_height(&self) -> f32 {
        136.0 * self.density_scale
    }

    /// `--grid-card-padding`: `calc(8px * var(--density-scale))`.
    pub fn grid_card_padding(&self) -> f32 {
        8.0 * self.density_scale
    }

    /// `--grid-card-avatar-size`: `calc(68px * var(--density-scale))`.
    pub fn grid_card_avatar_size(&self) -> f32 {
        68.0 * self.density_scale
    }

    /// `var(--border-width) var(--border-style) var(--border)` as a width,
    /// zero when the style is `none`.
    pub fn border_px(&self) -> f32 {
        if self.border_style_none {
            0.0
        } else {
            self.border_width
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accshift_theme::{theme_application, ThemeRegistry};

    fn vars(id: &str, opacity: f64, backdrop: bool) -> Vars {
        let registry = ThemeRegistry::new();
        let theme = registry.theme(Some(id));
        Vars::new(&ResolvedTheme::new(&theme_application(
            &theme, opacity, backdrop,
        )))
    }

    #[test]
    fn glass_dark_fills_the_shell_values() {
        let v = vars("glass-dark", 85.0, true);
        // Same numbers the theme crate's doc example checks.
        let c = v.bg_card;
        let alpha = (c.a * 255.0).round();
        assert_eq!(
            [c.r.round(), c.g.round(), c.b.round(), alpha],
            [19.0, 19.0, 24.0, 166.0]
        );
        assert!(
            v.bg.a > 0.0 && v.bg.a < 1.0,
            "glass window fill is translucent"
        );
        assert_eq!(v.bg_solid.a, 1.0);
        assert!(v.bg_image.is_empty());
        assert_eq!(v.border_px(), 1.0);
        assert_eq!(v.motion_page_entrance, 0.0);
        assert_eq!(v.motion_card_entrance, 0.0);
        assert!((v.motion_avatar_fade - 0.22).abs() < 1e-9);
        assert_eq!(v.grid_card_width(), 100.0);
        assert_eq!(v.grid_card_min_height(), 136.0);
        assert_eq!(v.radius_md, 8.0);
        assert_eq!(v.avatar_radius, 6.0);
    }

    /// Text painted on `under`, both flattened over the window's colour.
    fn ratio(text: Rgba, under: &[Rgba]) -> f64 {
        use accshift_theme::contrast::{blend, contrast_ratio, Rgb};
        let rgb = |c: Rgba| Rgb::new(f64::from(c.r), f64::from(c.g), f64::from(c.b));
        let ground = under.iter().fold(Rgb::new(0.0, 0.0, 0.0), |back, layer| {
            blend(rgb(*layer), f64::from(layer.a), back)
        });
        contrast_ratio(blend(rgb(text), f64::from(text.a), ground), ground)
    }

    /// Hints, placeholders and tinted texts of the settings reach the 4.5:1 of
    /// small text on every surface they are painted on, in every built-in theme.
    #[test]
    fn small_text_reads_on_every_settings_surface() {
        const WHITE: Rgba = Rgba::hex(0xffffff, 1.0);
        const BLACK: Rgba = Rgba::hex(0x000000, 1.0);
        let mut faint = Vec::new();
        for theme in ThemeRegistry::new().built_in_themes() {
            let v = Vars {
                dark: theme.color_scheme == accshift_theme::ColorScheme::Dark,
                ..vars(&theme.id, 100.0, true)
            };
            let card = v.bg_card.mix(0.84, BLACK);
            let mut check = |name: &str, text: Rgba, under: &[Rgba]| {
                let ratio = ratio(text, under);
                if ratio < 4.5 {
                    faint.push(format!("{} {name} {ratio:.2}", theme.id));
                }
            };
            check("hint on a card", v.fg_subtle, &[v.bg_solid, card]);
            // Liquid Glass rows show the desktop through: no fixed ratio there.
            let rows: &[f32] = if theme.liquid { &[] } else { &[0.88, 0.84] };
            for &lit in rows {
                let row = v.bg_card.mix(lit, WHITE);
                check(
                    "hint on a row",
                    v.fg_subtle_raised(),
                    &[v.bg_solid, card, row],
                );
            }
            let field = crate::ui::components::controls::text_input::settings_style(&v);
            check(
                "placeholder",
                field.placeholder,
                &[v.bg_solid, card, field.background],
            );
            let field = crate::ui::components::controls::text_input::dialog_style(&v);
            for backdrop in [true, false] {
                let bg = vars(&theme.id, 100.0, backdrop).bg_dialog();
                assert_eq!(bg.a, 1.0, "{}", theme.id);
                check("dialog message", v.fg_muted, &[bg]);
            }
            check("dialog placeholder", field.placeholder, &[field.background]);
            for (name, tone, on_dark) in [
                ("green badge", 0x22c55e, 0x4ade80),
                ("red badge", 0xef4444, 0xfca5a5),
                ("yellow badge", 0xeab308, 0xfde047),
            ] {
                let tone = Rgba::hex(tone, 1.0);
                let text = v.tone_text(tone, Rgba::hex(on_dark, 1.0));
                check(
                    name,
                    text,
                    &[v.bg_solid, card, tone.mix(0.14, Rgba::TRANSPARENT)],
                );
            }
        }
        assert!(faint.is_empty(), "{faint:#?}");
    }

    #[test]
    fn dark_is_opaque() {
        let v = vars("dark", 100.0, true);
        assert_eq!(v.bg.a, 1.0);
        assert_eq!(
            v.fg.to_color32().to_srgba_unmultiplied(),
            [250, 250, 250, 255]
        );
    }
}
