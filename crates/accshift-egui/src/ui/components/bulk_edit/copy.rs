//! Pick a Steam account and a game, then check exactly who will receive its settings.

use super::button::{button, hovered, primary_look, secondary_look, Btn};
use super::{settings::modal, t, BulkEvent, BulkProps, BULK_ID, DIALOG_PAD, GAP};
use crate::ui::components::controls::scroll;
use crate::ui::paint::{Border, BoxStyle, Corners};
use crate::ui::snap;
use crate::ui::text::{self, LineHeight, TextStyle};
use accshift_app::platforms::PlatformAccount;
use accshift_app::text::Text;
use egui::{pos2, vec2, Id, Rect, Sense, Ui, UiBuilder};

fn name(account: &PlatformAccount) -> String {
    if account.username.is_empty() {
        return account.display_name.clone();
    }
    if account.display_name.is_empty()
        || account.display_name.eq_ignore_ascii_case(&account.username)
    {
        return account.username.clone();
    }
    format!("{} · {}", account.username, account.display_name)
}

const ROW: f32 = 26.0;

fn list(
    ui: &mut Ui,
    props: &BulkProps,
    rect: Rect,
    id: Id,
    rows: &[(String, String)],
    selected: Option<&str>,
    hint: &str,
) -> Option<String> {
    let v = props.vars;
    BoxStyle {
        background: v.bg_solid,
        border: Border::all(v.border_px(), v.border),
        radius: Corners::all(v.radius_sm),
        ..BoxStyle::default()
    }
    .paint(ui.painter(), rect);
    let view = rect.shrink(4.0);
    let mut child = ui.new_child(UiBuilder::new().max_rect(view));
    child.set_clip_rect(view.intersect(ui.clip_rect()));
    let style = TextStyle::new(12.0, 400)
        .line_height(LineHeight::Px(18.0))
        .color(v.fg_muted.to_color32());
    if rows.is_empty() {
        text::paint(child.painter(), view.shrink(5.0), hint, &style);
        return None;
    }
    let content = rows.len() as f32 * ROW;
    let mut offset = ui.data_mut(|d| d.get_temp::<f32>(id).unwrap_or_default());
    scroll::scroll(&mut child, view, id, &mut offset, content, v);
    ui.data_mut(|d| d.insert_temp(id, offset));
    let width = view.width()
        - if scroll::overflows(view.height(), content) {
            scroll::WIDTH
        } else {
            0.0
        };
    let mut picked = None;
    for (index, (key, label)) in rows.iter().enumerate() {
        let row = Rect::from_min_size(
            pos2(view.left(), view.top() + index as f32 * ROW - offset),
            vec2(width, ROW),
        );
        let active = selected == Some(key.as_str());
        let mut hover = false;
        if selected.is_some() && !props.bar.applying() {
            let response = child.interact(row, id.with(key), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, active, label)
            });
            hover = response.hovered() || response.has_focus();
            if response.clicked() {
                picked = Some(key.clone());
            }
            if response.gained_focus() {
                let top = index as f32 * ROW;
                let next = scroll::nearest(offset, view.height(), top, top + ROW);
                ui.data_mut(|d| d.insert_temp(id, next));
            }
        }
        if !view.intersects(row) {
            continue;
        }
        if active || hover {
            let fill = if active { v.bg_elevated } else { v.bg_muted };
            child
                .painter()
                .rect_filled(row, v.radius_sm, fill.to_color32());
        }
        let color = if active { v.accent_text } else { v.fg };
        text::paint(
            child.painter(),
            row.shrink2(vec2(7.0, 4.0)),
            label,
            &style.clone().nowrap(true).color(color.to_color32()),
        );
    }
    picked
}

pub fn copy_settings(ui: &mut Ui, props: &BulkProps) -> Vec<BulkEvent> {
    let id = Id::unique(BULK_ID).with(("copy", props.mount));
    let v = props.vars;
    let lang = props.locale;
    let copy = props.bar.copy();
    let ctx = ui.ctx().clone();
    let bw = snap::border_width(v.border_px(), ctx.pixels_per_point());
    let compact = props.viewport.height() < 280.0;
    let width = 548.0_f32.min(props.viewport.width() - if compact { 8.0 } else { 24.0 });
    let height = 362.0_f32.min(props.viewport.height() - if compact { 4.0 } else { 16.0 });
    let boxed = Rect::from_center_size(props.viewport.center(), vec2(width, height));
    let sources: Vec<_> = props
        .accounts
        .iter()
        .map(|a| (a.id.clone(), name(a)))
        .collect();
    let games: Vec<_> = copy
        .games
        .iter()
        .map(|g| (g.app_id.clone(), g.name.clone()))
        .collect();
    let targets: Vec<_> = props
        .selected_ids
        .iter()
        .filter(|key| **key != copy.source)
        .map(|key| {
            let label = sources
                .iter()
                .find(|(k, _)| k == key)
                .map_or_else(|| key.clone(), |(_, name)| name.clone());
            (key.clone(), label)
        })
        .collect();
    let hint = if copy.source.is_empty() {
        "bulkEdit.pickSource"
    } else if copy.loading() {
        "bulkEdit.loadingGames"
    } else if copy.load_failed {
        "bulkEdit.copyLoadFailed"
    } else {
        "bulkEdit.noConfigs"
    };
    let title = TextStyle::new(14.0, 650)
        .line_height(LineHeight::Px(20.0))
        .color(v.fg.to_color32());
    let label = TextStyle::new(12.0, 600)
        .line_height(LineHeight::Px(18.0))
        .color(v.fg.to_color32());
    let warning = TextStyle::new(11.0, 400)
        .line_height(LineHeight::Px(16.0))
        .color(v.fg_muted.to_color32());
    modal(ui, props, id, boxed, |ui, events| {
        let body = boxed.shrink(if compact { 7.0 } else { DIALOG_PAD });
        let x = body.left();
        let top = body.top();
        let w = body.width();
        let area = |y, h| Rect::from_min_size(pos2(x, y), vec2(w, h));
        if !compact {
            text::paint(
                ui.painter(),
                area(top, 20.0),
                &t(lang, "bulkEdit.copySettings"),
                &title,
            );
        }
        let col_w = (w - 12.0) / 2.0;
        let right = x + col_w + 12.0;
        let row_y = if compact { top } else { top + 31.0 };
        for (start, key) in [(x, "bulkEdit.source"), (right, "bulkEdit.game")] {
            text::paint(
                ui.painter(),
                Rect::from_min_size(pos2(start, row_y), vec2(col_w, 18.0)),
                &t(lang, key),
                &label,
            );
        }
        let primary = Btn::action(600);
        let secondary = Btn::action(400);
        let h = primary.height(&ctx, bw);
        let actions = body.bottom() - h;
        let label_h = if compact { 20.0 } else { 22.0 };
        let gap = if compact { 4.0 } else { 10.0 };
        let list_y = row_y + label_h;
        let space = actions - list_y - gap - label_h - if compact { 40.0 } else { 46.0 };
        let target_h = (space * 0.34).clamp(34.0, 60.0);
        let col_h = (space - target_h).max(34.0);
        let column = |left| Rect::from_min_size(pos2(left, list_y), vec2(col_w, col_h));
        if let Some(key) = list(
            ui,
            props,
            column(x),
            id.with("source"),
            &sources,
            Some(&copy.source),
            "",
        ) {
            events.push(BulkEvent::Source(key));
        }
        if let Some(key) = list(
            ui,
            props,
            column(right),
            id.with(("games", &copy.source)),
            &games,
            Some(&copy.game),
            &t(lang, hint),
        ) {
            events.push(BulkEvent::CopyGame(key));
        }
        let target_y = list_y + col_h + gap;
        let count =
            Text::with("bulkEdit.recipients", [("count", targets.len() as u64)]).resolve(lang);
        text::paint(ui.painter(), area(target_y, 18.0), &count, &label);
        list(
            ui,
            props,
            area(target_y + label_h, target_h),
            id.with("targets"),
            &targets,
            None,
            &t(lang, "bulkEdit.sourceOnly"),
        );
        text::paint(
            ui.painter(),
            area(actions - if compact { 36.0 } else { 40.0 }, 34.0),
            &t(lang, "bulkEdit.replaceConfigs"),
            &warning,
        );
        let apply = if props.bar.applying() {
            props.bar.apply_label().resolve(lang)
        } else {
            t(lang, "bulkEdit.copy")
        };
        let back = t(lang, "common.back");
        let apply_w = primary.width(&ctx, &apply, bw);
        let back_w = secondary.width(&ctx, &back, bw);
        let apply_rect =
            Rect::from_min_size(pos2(body.right() - apply_w, actions), vec2(apply_w, h));
        let back_rect = Rect::from_min_size(
            pos2(apply_rect.left() - GAP - back_w, actions),
            vec2(back_w, h),
        );
        let bid = id.with("back");
        let aid = id.with("apply");
        let enabled = !props.bar.applying()
            && copy.ready()
            && !targets.is_empty()
            && sources.iter().any(|(key, _)| key == &copy.source);
        if button(
            ui,
            back_rect,
            bid,
            &secondary,
            &back,
            !props.bar.applying(),
            secondary_look(v, hovered(ui, bid)),
            true,
            props,
        )
        .clicked
        {
            events.push(BulkEvent::Back);
        }
        if button(
            ui,
            apply_rect,
            aid,
            &primary,
            &apply,
            enabled,
            primary_look(v, props.accent_fg, enabled && hovered(ui, aid)),
            true,
            props,
        )
        .clicked
        {
            events.push(BulkEvent::Apply);
        }
    })
}
