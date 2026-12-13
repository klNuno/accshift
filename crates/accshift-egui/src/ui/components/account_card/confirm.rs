//! The second press confirms the named account. Keep the portrait visible.

use egui::{pos2, vec2, Context, Id, Painter, Rect};

use accshift_app::i18n::translate;

use super::Card;
use crate::ui::anim::{self, Animation, Keyframes, Timing};
use crate::ui::components::folder_card::map_rect;
use crate::ui::paint::{Border, BoxStyle, Corners};
use crate::ui::text::{self, LineHeight, TextAlign, TextStyle};

const FADE_IN: Animation = Animation::new(0.15, Timing::EASE_OUT);

/// The overlays' fade in, 0 to 1: it starts over each time the card arms.
pub(super) fn fade_in(ctx: &Context, id: Id, armed: bool) -> f32 {
    if !armed {
        anim::restart(ctx, id.with("confirm-in"));
        return 0.0;
    }
    anim::animate(
        ctx,
        id.with("confirm-in"),
        &Keyframes::from_to(0.0f32, 1.0),
        &FADE_IN,
        1.0,
    )
}

/// Use the space below the portrait, including the old meta rows. Both
/// lines stay inside the card even with a long name or a compact theme.
pub(super) fn paint_hint(painter: &Painter, card: &Card, shown: f32) {
    let v = card.v();
    let layout = card.layout();
    let pad = card.pad();
    let hint = Rect::from_min_max(
        pos2(
            layout.left() + pad,
            layout.top() + pad * 2.0 + v.grid_card_avatar_size() * 0.82,
        ),
        layout.right_bottom() - vec2(pad, pad),
    );
    let rect = map_rect(layout, card.transform(), hint);
    let mut layer = painter.clone();
    layer.multiply_opacity(shown);
    BoxStyle {
        background: v.bg_elevated.alpha(0.45),
        border: Border::all(v.border_px(), v.fg.alpha(0.20)),
        radius: Corners::all(v.radius_sm),
        ..BoxStyle::default()
    }
    .paint(&layer, rect);
    let label = translate(card.props.locale, "card.switchTo");
    for (value, size, weight, offset) in [
        (&label, 10.5_f32, 500, -0.5),
        (&card.item().name, 12.5, 700, 0.5),
    ] {
        let line = (rect.height() * 0.43).min(18.0);
        let style = TextStyle::new(size.min(line * 0.83), weight)
            .line_height(LineHeight::Px(line))
            .align(TextAlign::Center)
            .nowrap(true)
            .color(v.fg.to_color32());
        let row = Rect::from_center_size(
            rect.center() + vec2(0.0, line * offset),
            vec2(rect.width() - 6.0, line),
        );
        text::paint(&layer, row, value, &style);
    }
}
