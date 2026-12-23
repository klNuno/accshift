//! What a screen reader gets beyond the controls. The app paints its texts
//! itself, so a text reaches AccessKit only through [`label`] or [`alert`].

use egui::accesskit::{Live, Role, Toggled};
use egui::{Context, Id, Rect, Response, Sense, Ui, UiBuilder, WidgetInfo};

use accshift_app::display::AccountCardItem;
use accshift_app::i18n::{translate, Locale};
use accshift_app::platforms::warnings::WarningTone;

use super::text::{self, TextLayout, TextStyle};

/// Paints `text` in `rect` and gives it a `Label` node.
pub fn label(ui: &Ui, rect: Rect, id: Id, text: &str, style: &TextStyle) -> Option<TextLayout> {
    node(ui, rect, id, Role::Label, text);
    text::paint(ui.painter(), rect, text, style)
}

/// As [`label`], for an error: read out as soon as it shows.
pub fn alert(ui: &Ui, rect: Rect, id: Id, text: &str, style: &TextStyle) -> Option<TextLayout> {
    live(ui, rect, id, text, true);
    text::paint(ui.painter(), rect, text, style)
}

/// The node of a text that shows up on its own, read out when it does: at
/// once for an error, else after what is being read.
pub fn live(ui: &Ui, rect: Rect, id: Id, text: &str, error: bool) {
    let (role, live) = if error {
        (Role::Alert, Live::Assertive)
    } else {
        (Role::Status, Live::Polite)
    };
    node(ui, rect, id, role, text);
    ui.ctx()
        .accesskit_node_builder(id, |node| node.set_live(live));
}

fn node(ui: &Ui, rect: Rect, id: Id, role: Role, text: &str) -> Response {
    let response = ui.interact(rect, id, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(role, true, text));
    response
}

/// The `Ui` of a modal dialog over `rect`, named `title` and described by
/// its message.
pub fn dialog(ui: &mut Ui, rect: Rect, title: &str, message: Option<&str>) -> Ui {
    let child = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .accessibility_role(Role::Dialog)
            .accessibility_label(title),
    );
    ui.ctx().accesskit_node_builder(child.unique_id(), |node| {
        node.set_modal();
        if let Some(message) = message {
            node.set_description(message);
        }
    });
    child
}

/// The states an account's card or row shows by its look: selected, ticked
/// in bulk edit, and in words the active account, its bans and a session to
/// renew.
pub fn account(ctx: &Context, id: Id, a: &AccountCardItem, selected: bool, locale: Locale) {
    ctx.accesskit_node_builder(id, |node| {
        node.set_selected(selected);
        if a.single_click_switch {
            node.set_role(Role::CheckBox);
            node.set_toggled(Toggled::from(a.bulk_selected));
        }
        let mut words = Vec::new();
        if a.active {
            words.push(translate(locale, "common.active"));
        }
        if let Some(warning) = &a.warning {
            // The session chip says where to click: its label says what is
            // wrong.
            let session = warning.session_label();
            let bans = warning
                .chips
                .iter()
                .filter(|chip| session.is_none() || chip.tone != WarningTone::Blue)
                .map(|chip| chip.text.resolve(locale));
            words.extend(bans);
            words.extend(session.map(|key| translate(locale, key)));
            if words.is_empty() {
                words.push(warning.tooltip.resolve(locale));
            }
        }
        if !words.is_empty() {
            node.set_description(words.join(", "));
        }
    });
}
