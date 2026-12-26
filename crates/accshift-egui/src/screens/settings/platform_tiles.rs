//! The Platforms tab's grid of tiles: one per platform, its logo over its
//! name, and the whole tile turns the platform on or off.

use egui::accesskit::{Role, Toggled};
use egui::{pos2, vec2, Id, Key, Rect, Sense, Ui, Vec2, WidgetInfo};

use super::shortcuts_tab::tip;
use super::Ctx;
use crate::app::settings_panel::SettingsAction;
use crate::theme::Rgba;
use crate::ui::anim;
use crate::ui::components::controls::{focus_ring, take_focus, T120, WHITE};
use crate::ui::components::platform_icons::{self, Logo};
use crate::ui::paint::{Border, BoxStyle, Corners};
use crate::ui::snap;
use crate::ui::text::{self, LineHeight, TextAlign, TextStyle};

/// The gap between tiles.
const GAP: f32 = 8.0;
/// The narrowest a tile gets: the longest shipped name fits on its line.
const MIN_W: f32 = 124.0;
const RADIUS: f32 = 10.0;
/// Inside the border: above the badge and under the name, then on the sides.
const PAD_Y: f32 = 12.0;
const PAD_X: f32 = 5.0;
/// The square behind the logo, and the logo in it.
const BADGE: f32 = 44.0;
const BADGE_RADIUS: f32 = 10.0;
const LOGO: f32 = 26.0;
const NAME_GAP: f32 = 8.0;
/// Between a tile and its tip.
const TIP_GAP: f32 = 4.0;
const NAME_H: f32 = 18.0;
/// The logo on a light accent, where white would not read.
const DARK_INK: Rgba = Rgba::hex(0x111114, 1.0);

/// One platform. The tile is a `role="switch"` button.
pub struct Tile {
    /// The platform id: it picks the logo.
    pub key: String,
    /// The full name, for assistive tech and the tip.
    pub name: String,
    /// Why the tile is locked or where the platform came from, in the tip;
    /// empty for none.
    pub note: String,
    pub enabled: bool,
    /// The platform does not run on this system and is not already on.
    pub locked: bool,
    pub accent: Rgba,
}

/// The name a tile shows: a tile is too narrow for "Launcher", which says
/// nothing there.
fn short_name(name: &str) -> &str {
    name.strip_suffix(" Launcher").unwrap_or(name)
}

/// White, or near black on an accent too light for it (3:1, WCAG's floor
/// for a graphic).
fn ink_on(accent: Rgba) -> Rgba {
    use accshift_theme::contrast::{contrast_ratio, Rgb};
    let rgb = |c: Rgba| Rgb::new(f64::from(c.r), f64::from(c.g), f64::from(c.b));
    if contrast_ratio(rgb(WHITE), rgb(accent)) >= 3.0 {
        WHITE
    } else {
        DARK_INK
    }
}

/// As many tiles as fit, at least one. The slack keeps the count the same
/// for the width a card is measured at and the one it is painted at, a float
/// rounding step apart.
fn columns(width: f32) -> usize {
    (((width + GAP + 0.01) / (MIN_W + GAP)).floor() as usize).max(1)
}

/// The top of a tip `height` tall for a tile whose visible part is `seen`:
/// under it, or over it when the window ends first, never above the window.
fn tip_top(seen: Rect, height: f32, bounds: Rect) -> f32 {
    let below = seen.bottom() + TIP_GAP;
    if below + height > bounds.bottom() - GAP {
        (seen.top() - TIP_GAP - height).max(bounds.top() + GAP)
    } else {
        below
    }
}

fn tile_h(ppp: f32) -> f32 {
    2.0 * (PAD_Y + snap::border_width(1.0, ppp)) + BADGE + NAME_GAP + NAME_H
}

/// The grid's height for `tiles` tiles at `width`.
pub(super) fn height(tiles: usize, width: f32, ppp: f32) -> f32 {
    let rows = tiles.div_ceil(columns(width));
    rows as f32 * tile_h(ppp) + rows.saturating_sub(1) as f32 * GAP
}

/// Paints the grid into `r`.
pub(super) fn paint(ui: &mut Ui, r: Rect, c: &Ctx, tiles: &[Tile]) -> Vec<SettingsAction> {
    let ppp = ui.ctx().pixels_per_point();
    let cols = columns(r.width());
    let tracks = snap::fr_tracks(r.width(), cols, GAP, ppp);
    let mut out = Vec::new();
    for (i, tile) in tiles.iter().enumerate() {
        let (left, w) = tracks[i % cols];
        let top = (tile_h(ppp) + GAP) * (i / cols) as f32;
        let rect = Rect::from_min_size(r.min + vec2(left, top), vec2(w, tile_h(ppp)));
        let id = c.scope.with(("tile", tile.key.as_str()));
        if tile_button(ui, rect, id, c, tile) {
            out.push(SettingsAction::TogglePlatform(tile.key.clone()));
        }
    }
    out
}

/// One tile. True when it was activated.
fn tile_button(ui: &mut Ui, rect: Rect, id: Id, c: &Ctx, tile: &Tile) -> bool {
    let ctx = ui.ctx().clone();
    let ppp = ctx.pixels_per_point();
    let v = &c.view.vars;
    let active = !tile.locked;
    // A locked tile still takes the keyboard's focus: its tip says why.
    let sense = if active {
        Sense::click()
    } else {
        Sense::focusable_noninteractive()
    };
    let response = ui.interact(rect, id, sense);
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, active, tile.enabled, &tile.name));
    ctx.accesskit_node_builder(id, |node| {
        node.set_role(Role::Switch);
        node.set_toggled(if tile.enabled {
            Toggled::True
        } else {
            Toggled::False
        });
        if !tile.note.is_empty() {
            node.set_description(tile.note.as_str());
        }
    });
    let focused = take_focus(ui, &response);
    let hovered = active && response.hovered();

    let row = v.bg_card.mix(if hovered { 0.84 } else { 0.88 }, WHITE);
    let (bg, border, badge, logo, name) = if tile.enabled {
        (
            tile.accent.mix(if hovered { 0.24 } else { 0.18 }, row),
            tile.accent.mix(0.55, v.border),
            tile.accent,
            ink_on(tile.accent),
            v.fg,
        )
    } else {
        let border = if hovered {
            tile.accent.mix(0.55, v.border)
        } else {
            v.border
        };
        let quiet = if hovered { v.fg } else { v.fg_muted };
        (row, border, v.bg_elevated, quiet, quiet)
    };
    let ease = |part: &str, to: Rgba| anim::transition(&ctx, id.with(part), to, &T120);
    let bg = ease("bg", bg);
    let border = ease("border", border);
    let badge = ease("badge", badge);
    let logo = ease("logo", logo);
    let name = ease("name", name);

    let mut painter = ui.painter().clone();
    if tile.locked {
        painter.multiply_opacity(0.45);
    }
    let line_w = snap::border_width(1.0, ppp);
    let boxed = snap::rect(rect, ppp);
    BoxStyle {
        background: bg,
        radius: Corners::all(RADIUS),
        border: Border::all(line_w, border),
        ..BoxStyle::default()
    }
    .paint(&painter, boxed);

    let square = Rect::from_min_size(
        pos2(
            rect.left() + snap::centre(rect.width(), BADGE, ppp),
            rect.top() + line_w + PAD_Y,
        ),
        vec2(BADGE, BADGE),
    );
    let art = platform_icons::platform(&tile.key);
    // A picture is a badge of its own.
    if !matches!(art, Some(Logo::Picture(_))) {
        BoxStyle {
            background: badge,
            radius: Corners::all(BADGE_RADIUS),
            ..BoxStyle::default()
        }
        .paint(&painter, snap::rect(square, ppp));
    }
    let centred = |h: f32| {
        Rect::from_min_size(
            pos2(square.left(), square.top() + snap::centre(BADGE, h, ppp)),
            vec2(BADGE, h),
        )
    };
    match art {
        Some(picture @ Logo::Picture(_)) => {
            let lit = if tile.enabled { 1.0f32 } else { 0.0 };
            let lit = anim::transition(&ctx, id.with("lit"), lit, &T120);
            picture.paint(&painter, square, logo, lit, Vec2::ZERO);
        }
        Some(mark) => {
            let r = centred(LOGO);
            let left = r.left() + snap::centre(BADGE, LOGO, ppp);
            let r = Rect::from_min_size(pos2(left, r.top()), vec2(LOGO, LOGO));
            mark.paint(&painter, r, logo, 1.0, Vec2::ZERO);
        }
        // A user's descriptor has no logo: its first two letters, as in the title bar.
        None => {
            let short: String = tile.name.chars().take(2).collect();
            let style = TextStyle::new(16.0, 600)
                .line_height(LineHeight::Px(LOGO))
                .align(TextAlign::Center)
                .color(logo.to_color32());
            text::paint(&painter, centred(LOGO), &short, &style.nowrap(false));
        }
    }

    let label = short_name(&tile.name);
    let style = TextStyle::new(12.0, 600)
        .line_height(LineHeight::Px(NAME_H))
        .align(TextAlign::Center)
        .color(name.to_color32());
    let label_w = rect.width() - 2.0 * (PAD_X + line_w);
    let label_rect = Rect::from_min_size(
        pos2(rect.left() + line_w + PAD_X, square.bottom() + NAME_GAP),
        vec2(label_w, NAME_H),
    );
    // Laid out as one ellipsized line: the tip has the rest of a cut name.
    let cut = text::measure(&ctx, label, &style).unwrap_or(0.0) > label_w;
    text::paint(&painter, label_rect, label, &style.nowrap(true));

    focus_ring(ui, boxed, RADIUS, 1.0, v, c.focus, focused);

    let tip_text = match (cut, tile.note.is_empty()) {
        (_, false) => format!("{}: {}", tile.name, tile.note),
        (true, true) => tile.name.clone(),
        (false, true) => String::new(),
    };
    if !tip_text.is_empty() {
        // The tip is on a layer of its own: a tile scrolled away hides it.
        let seen = rect.intersect(ui.clip_rect());
        let shown = seen.is_positive() && (response.hovered() || (focused && c.focus.visible));
        let bounds = ctx.content_rect();
        tip(ui, id.with("tip"), &tip_text, shown, v, |size| {
            let x = rect.center().x - size.x / 2.0;
            pos2(
                x.clamp(
                    bounds.left() + GAP,
                    (bounds.right() - size.x - GAP).max(GAP),
                ),
                tip_top(seen, size.y, bounds),
            )
        });
    }

    let keyed = focused && ui.input(|i| i.key_pressed(Key::Space) || i.key_pressed(Key::Enter));
    active && (response.clicked() || keyed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::platforms::shipped;

    #[test]
    fn a_tile_drops_launcher_from_the_name() {
        assert_eq!(short_name("Epic Games Launcher"), "Epic Games");
        assert_eq!(short_name("Steam"), "Steam");
        assert_eq!(short_name("Launcher"), "Launcher");
    }

    #[test]
    fn the_grid_fills_the_width_and_never_drops_a_tile() {
        // 124 px tiles, 8 px apart.
        assert_eq!(columns(652.0), 5);
        assert_eq!(columns(651.0), 4);
        assert_eq!(columns(651.9999), 5);
        assert_eq!(columns(40.0), 1);
        let row = tile_h(1.0);
        assert_eq!(height(0, 652.0, 1.0), 0.0);
        assert_eq!(height(5, 652.0, 1.0), row);
        assert_eq!(height(6, 652.0, 1.0), 2.0 * row + GAP);
    }

    #[test]
    fn a_tip_stays_in_the_window() {
        let bounds = Rect::from_min_max(pos2(0.0, 0.0), pos2(860.0, 440.0));
        let row = |top: f32, bottom: f32| Rect::from_min_max(pos2(0.0, top), pos2(140.0, bottom));
        assert_eq!(tip_top(row(160.0, 256.0), 28.0, bounds), 260.0);
        // Cut by the end of the scrolled area: over the tile.
        assert_eq!(tip_top(row(369.0, 424.0), 28.0, bounds), 337.0);
        // Taller than the room on either side.
        assert_eq!(tip_top(row(160.0, 256.0), 200.0, bounds), 8.0);
    }

    /// Every shipped platform has a logo, and it reads on its accent.
    #[test]
    fn every_logo_reads_on_its_accent() {
        use accshift_theme::contrast::{contrast_ratio, Rgb};
        let rgb = |c: Rgba| Rgb::new(f64::from(c.r), f64::from(c.g), f64::from(c.b));
        for p in shipped() {
            assert!(platform_icons::platform(&p.id).is_some(), "{}", p.id);
            let ratio = contrast_ratio(rgb(ink_on(p.accent)), rgb(p.accent));
            assert!(ratio >= 3.0, "{} {ratio:.2}", p.id);
        }
    }
}
