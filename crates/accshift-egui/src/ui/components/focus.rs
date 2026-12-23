//! Keyboard focus rings, drawn only while focus is showing
//! (`:focus-visible`: the last focus move came from the keyboard).

use egui::{CornerRadius, Rect, Stroke, StrokeKind, Ui};

use crate::app::vars::Vars;
use crate::theme::Rgba;

/// The focus ring of an account, folder or back card: a 2 px outline of
/// `--fg` at 65 %, 2 px outside the card, following its radius.
pub fn card_ring(ui: &Ui, rect: Rect, radius: f32, vars: &Vars) {
    ui.painter().rect_stroke(
        rect.expand(2.0),
        CornerRadius::same((radius + 2.0).round() as u8),
        Stroke::new(2.0, vars.fg.mix(0.65, Rgba::TRANSPARENT).to_color32()),
        StrokeKind::Outside,
    );
}

/// The UA ring of a focused button or input, as the title bar draws it.
pub fn ua_ring(ui: &Ui, rect: Rect, radius: f32, vars: &Vars) {
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(radius.round() as u8),
        Stroke::new(2.0, vars.fg.to_color32()),
        StrokeKind::Outside,
    );
}

/// Where the focused text field's id is kept between frames.
fn text_field_key() -> egui::Id {
    egui::Id::unique("focused-text-field")
}

/// A text field calls this while it holds focus, so the keyboard
/// dispatcher knows an editable field has focus. The field also
/// keeps the arrows and Escape: a text input moves its caret on the first
/// and keeps focus on the second, where egui would move or drop focus
/// before anything reads the key. Tab still leaves it.
pub fn mark_text_field(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|d| d.insert_temp(text_field_key(), id));
    ctx.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            egui::EventFilter {
                tab: false,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        )
    });
}

/// Where the focused text area's id is kept between frames.
fn text_area_key() -> egui::Id {
    egui::Id::unique("focused-text-area")
}

/// A multiline field calls this while it holds focus: a held Enter adds
/// lines there.
pub fn mark_text_area(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|d| d.insert_temp(text_area_key(), id));
}

/// Focus is in a multiline field.
pub fn text_area_focused(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<egui::Id>(text_area_key()))
        .is_some_and(|id| ctx.memory(|m| m.has_focus(id)))
}

/// `isEditableTarget(document.activeElement)`: focus is in a text field.
pub fn text_field_focused(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<egui::Id>(text_field_key()))
        .is_some_and(|id| ctx.memory(|m| m.has_focus(id)))
}
