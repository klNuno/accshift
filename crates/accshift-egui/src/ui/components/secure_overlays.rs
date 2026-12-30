//! The secure screen: the frost over an idle window, the AFK cover, the PIN
//! lock and the streamer mode overlay.
//!
//! ```text
//! frost            over the app shell: the background colour at 48% to
//!                  62%, top to bottom; comes and goes with the shell's blur
//! AFK cover        over the stage, fades over 900 ms
//!   wordmark       centred, clamp(28, min(13% of the width, 20% of the
//!                  height), 170) px, line height 1; 0.92 opaque after the
//!                  reveal delay
//!     wave text    the pixel font at 1.18 times that, weight 700, line
//!                  height 0.9, letter spacing 0.03em, the AFK text colour
//!                  at 35% with two glows; one box per letter, clipped to it;
//!                  the letters ease to a rest while the window has no focus
//! version strip    18 px from the bottom: 11 px, weight 600, letter
//!                  spacing 0.08em; 0.25 opaque and 8 px up over 1200 ms
//!                  after the same delay, gone at once
//! PIN lock         over the stage, black at 35%, the card centred both
//!                  ways; fades over 240 ms ease-in-out while it unlocks
//!   caption        top right, two 36 px buttons
//!   card           min(320 px, 86% of the width), padding 18, radius 12,
//!                  a 1 px theme border, the card background, rows 10 px
//!                  apart, a shadow 20 px down, 40 px blur, black at 45%;
//!                  after three wrong codes a link swaps its rows for the
//!                  help of a forgotten PIN
//! streamer mode    over the stage, the background colour at 72%, fades
//!                  over 320 ms ease-in-out
//!   caption        as on the PIN lock
//!   panel          a centred column, gap 18, 24 px side padding
//!     title        clamp(26, min(11% of the width, 16% of the height), 120)
//!                  px, line height 1, a wave text
//!     actions      two buttons 10 px apart: 12 px, weight 600, padding
//!                  9 16, 1 px border, radius 8
//! ```

use accshift_app::i18n::{translate, Locale};
use egui::emath::TSTransform;
use egui::{
    pos2, vec2, Context, Id, Key, PointerButton, Pos2, Rect, Role, Sense, Ui, UiBuilder, Vec2,
    WidgetInfo,
};

use super::controls::button::{self, ButtonProps, ButtonStyle, Transitions};
use super::controls::text_input::{self, FieldStyle, InputKind, TextInputProps};
use super::controls::FocusCtx;
use super::dialog::text_height;
use super::icon;
use super::shared::{ceil_unit, linear_gradient};
use crate::app::vars::Vars;
use crate::icons;
use crate::theme::Rgba;
use crate::ui::a11y;
use crate::ui::anim::{self, Timing, Transition};
use crate::ui::backdrop_filter::Mark;
use crate::ui::paint::{Border, BoxShadow, BoxStyle, Corners};
use crate::ui::snap;
use crate::ui::text::{self, LineHeight, TextAlign, TextStyle, TextTransform, PIXEL_STACK};
use crate::ui::text_shadow::{self, TextShadow};

/// The PIN lock fading out as it unlocks, its card sliding and shrinking.
const T_UNLOCK: Transition = Transition::new(0.24, Timing::EASE_IN_OUT);
/// A caption button's background on hover.
const T_BUTTON: Transition = Transition::new(0.12, Timing::EASE);
/// The PIN field's border while it has focus.
const FOCUS: Rgba = Rgba::new(234.0, 179.0, 8.0, 1.0);

/// The AFK cover and its wordmark fading.
const T_AFK: Transition = Transition::new(0.9, Timing::EASE_IN_OUT).at_most(30.0);
/// The version strip fading in and rising.
const T_STRIP: Transition = Transition::new(1.2, Timing::EASE_IN_OUT).at_most(30.0);
/// The wave: 22 px high, 0.3 turns a second, 0.7 rad from one letter to
/// the next.
const WAVE_AMPLITUDE: f32 = 22.0;
const WAVE_SPEED: f64 = 0.3;
const WAVE_PHASE_STEP: f64 = 0.7;
/// The wave coming to a rest, and starting again.
const T_WAVE: Transition = Transition::new(0.9, Timing::EASE_IN_OUT).at_most(30.0);
/// The AFK wordmark.
const WORDMARK: &str = "ACCSHIFT";

/// The streamer overlay fading.
const T_STREAMER: Transition = Transition::new(0.32, Timing::EASE_IN_OUT).at_most(60.0);
/// The streamer panel's row gap and side padding, and the gap between its
/// buttons.
const PANEL_GAP: f32 = 18.0;
const PANEL_PAD: f32 = 24.0;
const ACTIONS_GAP: f32 = 10.0;

/// The PIN card's padding and row gap.
const CARD_PAD: f32 = 18.0;
const CARD_GAP: f32 = 10.0;
/// A caption button's side.
const WIN_BUTTON: f32 = 36.0;

/// The frost over `rect`, in the obscured shell's filter alone: it comes and
/// goes with the blur.
pub fn frost(ui: &Ui, rect: Rect, v: &Vars) {
    let gradient = linear_gradient(
        "to bottom",
        v.bg.mix(0.48, Rgba::TRANSPARENT),
        v.bg.mix(0.62, Rgba::TRANSPARENT),
    );
    Mark::Veil.paint(ui.painter(), rect);
    BoxStyle {
        images: gradient.into_iter().collect(),
        ..BoxStyle::default()
    }
    .paint(ui.painter(), snap::rect(rect, ui.ctx().pixels_per_point()));
    Mark::VeilEnd.paint(ui.painter(), rect);
}

pub struct AfkProps<'a> {
    pub vars: &'a Vars,
    /// The AFK cover is up.
    pub visible: bool,
    /// The wordmark may wave.
    pub wave: bool,
    /// Seconds before the wordmark and the version strip show.
    pub reveal_delay: f64,
    /// The version strip's text, if any.
    pub version: Option<&'a str>,
}

/// A cover's wave this frame.
#[derive(Clone, Copy)]
struct Wave {
    /// Seconds since the cover came.
    t: f64,
    /// How much of its height the wave has: 1 as it waves, 0 at rest.
    level: f32,
}

impl Wave {
    /// How far letter `i` sits from its rest.
    fn offset(&self, i: usize) -> f32 {
        wave_offset(self.t, i) * self.level
    }
}

/// How far letter `i` sits from its rest, `t` seconds into the wave.
fn wave_offset(t: f64, i: usize) -> f32 {
    let omega = WAVE_SPEED * std::f64::consts::TAU;
    ((t * omega + i as f64 * WAVE_PHASE_STEP).sin() as f32) * WAVE_AMPLITUDE
}

/// Where an inline-block of line box `inner` sits in a line whose strut is
/// `strut`, both on the baseline: the line's height and the block's top.
fn on_baseline(strut: text::LineBox, inner: text::LineBox) -> (f32, f32) {
    let above = strut.baseline.max(inner.baseline);
    let below = (strut.height - strut.baseline).max(inner.height - inner.baseline);
    (above + below, above - inner.baseline)
}

/// A waving text in a parent of font size `size` and line height 1: one
/// inline-block per letter, all on the parent's baseline.
struct WaveText {
    letters: Vec<String>,
    /// Each letter's box width.
    widths: Vec<f32>,
    style: TextStyle,
    /// A letter's line box.
    letter_h: f32,
    /// The parent's line: its height and the letters' top in it.
    height: f32,
    inner_top: f32,
}

impl WaveText {
    fn new(ctx: &Context, text: &str, size: f32) -> Option<WaveText> {
        let ppp = ctx.pixels_per_point();
        let wave_size = 1.18 * size;
        let strut = TextStyle::new(size, 400).line_height(LineHeight::Px(size));
        let style = TextStyle::new(wave_size, 700)
            .family(PIXEL_STACK)
            .line_height(LineHeight::Px(0.9 * wave_size))
            .letter_spacing_px(0.03 * wave_size)
            .transform(TextTransform::Uppercase)
            .nowrap(false);
        // A space becomes a no-break space, so it keeps its width.
        let letters: Vec<String> = text
            .chars()
            .map(|c| if c == ' ' { '\u{a0}' } else { c }.to_string())
            .collect();
        let widths = letters
            .iter()
            .map(|c| text::measure(ctx, c, &style).map(|w| ceil_unit(w, ppp)))
            .collect::<Option<Vec<f32>>>()?;
        let letter = style.line_box(ctx)?;
        let (height, inner_top) = on_baseline(strut.line_box(ctx)?, letter);
        Some(WaveText {
            letters,
            widths,
            style,
            letter_h: letter.height,
            height,
            inner_top,
        })
    }

    fn width(&self) -> f32 {
        self.widths.iter().sum()
    }

    /// The letters from `at` (the parent line's top left), the AFK text
    /// colour at 35% with two glows, each clipped to its letter box.
    /// `space` is the origin of the nearest transformed ancestor.
    fn paint(&self, ui: &Ui, space: Pos2, at: Pos2, wave: Option<Wave>, afk: Rgba, opacity: f32) {
        let style = self
            .style
            .clone()
            .color(afk.alpha(afk.a * 0.35 * opacity).to_color32());
        let shadows = [
            TextShadow {
                offset: Vec2::ZERO,
                blur: 3.0,
                color: afk.alpha(afk.a * 0.55),
            },
            TextShadow {
                offset: Vec2::ZERO,
                blur: 14.0,
                color: afk.alpha(afk.a * 0.5),
            },
        ];
        let ppp = ui.ctx().pixels_per_point();
        let mut x = at.x;
        for (i, (letter, w)) in self.letters.iter().zip(&self.widths).enumerate() {
            let dy = wave.map_or(0.0, |w| w.offset(i));
            // Each letter is a composited layer of its own, and Blink
            // rounds such a layer's paint offset to the device grid of its
            // transform space (measured on the streamer title: -0.5 to +0.5
            // device px against the bare position).
            let offset = pos2(x, at.y + self.inner_top) - space;
            let min = space + (offset * ppp).round() / ppp;
            let r = Rect::from_min_size(min + vec2(0.0, dy), vec2(*w, self.letter_h));
            if let Some(layout) = text::layout(ui.ctx(), letter, &style, r) {
                text_shadow::paint(ui.painter(), &layout, &shadows, Some(r), opacity);
                layout.paint(ui.painter());
            }
            x += w;
        }
    }
}

/// The wave of a cover on screen (`shown`), `None` while the letters rest:
/// no cover, or reduced motion. The clock starts with the cover and `delay`
/// counts on it, so the letters show mid-swing. When `on` changes, the wave
/// eases to a rest or starts again; at rest it asks for no frame.
fn wave(ctx: &Context, id: Id, shown: bool, on: bool, delay: f64) -> Option<Wave> {
    let level_id = id.with("level");
    if !shown || anim::motion(ctx) == anim::Motion::Reduced {
        ctx.data_mut(|d| {
            d.remove::<f64>(id);
            d.remove::<anim::TransitionState<f32>>(level_id);
        });
        return None;
    }
    let now = ctx.input(|i| i.time);
    let start = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || now));
    // The cover's first frame takes the level as it is.
    let level = anim::transition_bool(ctx, level_id, on, &T_WAVE);
    let t = now - start;
    if level > 0.0 {
        if t >= delay {
            anim::request_slow_frame(ctx);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(delay - t));
        }
    }
    Some(Wave { t, level })
}

/// Seeds the hidden-state transitions for AFK and streamer overlays when the
/// overlay pass is skipped while idle, so their first appearance fades in
/// instead of snapping to full opacity.
pub fn seed_hidden(ctx: &Context) {
    let afk = Id::unique("afk");
    let streamer = Id::unique("streamer");
    let ids = [
        afk.with("overlay"),
        afk.with("text"),
        afk.with("strip"),
        streamer.with("visible"),
    ];
    ctx.data_mut(|d| {
        for id in ids {
            if d.get_temp::<anim::TransitionState<f32>>(id).is_none() {
                d.insert_temp(id, anim::TransitionState::settled(0.0f32));
            }
        }
    });
}

/// The AFK cover and the version strip over `stage`.
pub fn afk_overlay(ui: &Ui, stage: Rect, props: &AfkProps) {
    let ctx = ui.ctx();
    let ppp = ctx.pixels_per_point();
    let v = props.vars;
    let id = Id::unique("afk");
    let reveal = if props.visible {
        T_AFK.with_delay(props.reveal_delay)
    } else {
        T_AFK.every_frame()
    };
    let target = if props.visible { 0.92 } else { 0.0 };
    let text_opacity = anim::transition(ctx, id.with("text"), target, &reveal);
    // The cover is there before its letters show: no frame for its fade.
    // Only the letters read it, and they come once it would be over.
    let overlay_id = id.with("overlay");
    if props.visible && text_opacity == 0.0 && props.reveal_delay >= T_AFK.duration {
        ctx.data_mut(|d| d.insert_temp(overlay_id, anim::TransitionState::settled(1.0f32)));
    }
    let fade = Transition {
        delay: 0.0,
        ..reveal
    };
    let overlay = anim::transition_bool(ctx, overlay_id, props.visible, &fade);
    let opacity = overlay * text_opacity;
    let shown = props.visible || opacity > 0.0;
    let wave = wave(ctx, id.with("wave"), shown, props.wave, props.reveal_delay);
    if opacity > 0.0 {
        let viewport = ctx.content_rect();
        let size = (0.13 * viewport.width())
            .min(0.2 * viewport.height())
            .clamp(28.0, 170.0);
        if let Some(word) = WaveText::new(ctx, WORDMARK, size) {
            // Centred on the stage by a transform: a transform space of its
            // own.
            let at = stage.center() - vec2(word.width(), word.height) / 2.0;
            word.paint(ui, at, at, wave, v.afk_text, opacity);
        }
    }

    // The version strip fades in, but its fade only runs while it is
    // visible: it vanishes at once.
    let strip_id = id.with("strip");
    let Some(version) = props.version else {
        ctx.data_mut(|d| d.insert_temp(strip_id, anim::TransitionState::settled(0.0f32)));
        return;
    };
    let shown = anim::transition_bool(ctx, strip_id, true, &T_STRIP.with_delay(props.reveal_delay));
    let strut = TextStyle::new(16.0, 400).line_height(LineHeight::Px(24.0));
    let style = TextStyle::new(11.0, 600)
        .line_height(LineHeight::Px(11.0))
        .letter_spacing_em(0.08);
    let (Some(strut_box), Some(span_box), Some(w)) = (
        strut.line_box(ctx),
        style.line_box(ctx),
        text::measure(ctx, version, &style),
    ) else {
        return;
    };
    let w = ceil_unit(w, ppp);
    let (height, inner_top) = on_baseline(strut_box, span_box);
    let top = stage.bottom() - 18.0 - height + inner_top + 8.0 * (1.0 - shown);
    let r = Rect::from_min_size(
        pos2(stage.center().x - w / 2.0, top),
        vec2(w, span_box.height),
    );
    let opacity = 0.25 * shown;
    let afk = v.afk_text;
    let style = style.color(afk.alpha(afk.a * opacity).to_color32());
    if let Some(layout) = text::layout(ctx, version, &style, r) {
        let shadows = [
            TextShadow {
                offset: Vec2::ZERO,
                blur: 10.0,
                color: afk.alpha(afk.a * 0.4),
            },
            TextShadow {
                offset: Vec2::ZERO,
                blur: 24.0,
                color: afk.alpha(afk.a * 0.34),
            },
        ];
        text_shadow::paint(ui.painter(), &layout, &shadows, None, opacity);
        layout.paint(ui.painter());
    }
}

/// A caption button of the overlays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Caption {
    Minimize,
    Close,
}

/// The caption buttons' box: the overlay covers the title bar, so it brings
/// its own minimize and close, 36 px each, top right.
fn win_buttons_rect(window: Rect) -> Rect {
    Rect::from_min_max(
        pos2(window.right() - 2.0 * WIN_BUTTON, window.top()),
        pos2(window.right(), window.top() + WIN_BUTTON),
    )
}

/// Whether a primary drag started on the overlay's backdrop, away from the
/// controls `on_control` names: the overlay covers the title bar, so its
/// backdrop moves the window.
fn backdrop_drag_started(
    layer: &Ui,
    rect: Rect,
    id: Id,
    on_control: impl Fn(Pos2) -> bool,
) -> bool {
    let back = layer.interact(rect, id, Sense::click_and_drag());
    let on_backdrop = layer
        .ctx()
        .pointer_interact_pos()
        .is_some_and(|p| !on_control(p));
    back.drag_started_by(PointerButton::Primary) && on_backdrop
}

/// Draws the caption buttons; the one clicked, if any. `live` is false
/// while the overlay takes no pointer input.
fn win_buttons(
    layer: &mut Ui,
    window: Rect,
    id: Id,
    locale: Locale,
    live: bool,
    v: &Vars,
) -> Option<Caption> {
    let ctx = layer.ctx().clone();
    let ppp = ctx.pixels_per_point();
    let buttons = win_buttons_rect(window);
    let caption = [
        (icons::MINIMIZE, "titlebar.minimize", Caption::Minimize),
        (icons::CLOSE, "titlebar.close", Caption::Close),
    ];
    let mut clicked = None;
    for (index, (svg, key, which)) in caption.into_iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(buttons.left() + index as f32 * WIN_BUTTON, buttons.top()),
            vec2(WIN_BUTTON, WIN_BUTTON),
        );
        let bid = id.with(("button", index));
        let label = translate(locale, key);
        let hovered = live && {
            let response = layer.interact(r, bid, Sense::click());
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
            if response.clicked() {
                clicked = Some(which);
            }
            response.hovered()
        };
        let bg = match (hovered, which) {
            (true, Caption::Close) => v.danger,
            (true, Caption::Minimize) => v.bg_muted,
            (false, _) => Rgba::TRANSPARENT,
        };
        let bg = anim::transition(&ctx, bid.with("bg"), bg, &T_BUTTON);
        layer
            .painter()
            .rect_filled(snap::rect(r, ppp), 0.0, bg.to_color32());
        // The muted foreground at 70%, the full foreground on hover.
        let fg = if hovered {
            v.fg
        } else {
            v.fg_muted.alpha(v.fg_muted.a * 0.7)
        };
        let glyph = Rect::from_min_size(
            r.min
                + vec2(
                    snap::centre(WIN_BUTTON, 12.0, ppp),
                    snap::centre(WIN_BUTTON, 12.0, ppp),
                ),
            vec2(12.0, 12.0),
        );
        icon::paint(layer.painter(), svg, glyph, fg, 1.0);
    }
    clicked
}

pub struct StreamerProps<'a> {
    pub vars: &'a Vars,
    pub locale: Locale,
    /// Streamer mode is on.
    pub active: bool,
    /// The title may wave.
    pub wave: bool,
    /// The buttons show their keyboard focus ring.
    pub focus_visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamerEvent {
    /// "Disable": hidden until the stream ends.
    Dismiss,
    /// "Disable permanently": streamer mode turns off in the settings.
    DisablePermanently,
    Minimize,
    Close,
    /// Mousedown outside the buttons: the overlay covers the title bar.
    StartDrag,
}

/// A streamer overlay button, or its subtle variant: transparent, in the
/// muted foreground until hovered (its background stays transparent on
/// hover too).
fn streamer_button_style(v: &Vars, subtle: bool) -> ButtonStyle {
    ButtonStyle {
        font: TextStyle::new(12.0, 600).line_height(LineHeight::Px(18.0)),
        padding: vec2(16.0, 9.0),
        border: 1.0,
        radius: 8.0,
        background: if subtle {
            Rgba::TRANSPARENT
        } else {
            v.bg_card.mix(0.88, v.fg)
        },
        background_hover: if subtle {
            Rgba::TRANSPARENT
        } else {
            v.bg_card.mix(0.82, v.fg)
        },
        border_color: v.border,
        border_hover: v.fg.mix(0.35, v.border),
        color: if subtle { v.fg_muted } else { v.fg },
        color_hover: v.fg,
        underline_hover: false,
        disabled_opacity: 1.0,
        // Border and background fade; the subtle text colour switches at once.
        transitions: Transitions {
            background: true,
            border: true,
            color: false,
        },
    }
}

/// The streamer overlay over `stage`. Always called: it fades out.
pub fn streamer_overlay(ui: &mut Ui, stage: Rect, props: &StreamerProps) -> Vec<StreamerEvent> {
    let ctx = ui.ctx().clone();
    let ppp = ctx.pixels_per_point();
    let v = props.vars;
    let id = Id::unique("streamer");
    let mut events = Vec::new();
    let fade = if props.active {
        T_STREAMER
    } else {
        T_STREAMER.every_frame()
    };
    let opacity = anim::transition_bool(&ctx, id.with("visible"), props.active, &fade);
    let wave = wave(&ctx, id.with("wave"), opacity > 0.0, props.wave, 0.0);
    if opacity <= 0.0 {
        return events;
    }
    let viewport = ctx.content_rect();
    let size = (0.11 * viewport.width())
        .min(0.16 * viewport.height())
        .clamp(26.0, 120.0);
    let Some(title) = WaveText::new(&ctx, &translate(props.locale, "streamer.title"), size) else {
        return events;
    };
    let actions = [
        (
            translate(props.locale, "streamer.disable"),
            streamer_button_style(v, false),
            StreamerEvent::Dismiss,
        ),
        (
            translate(props.locale, "streamer.disablePermanently"),
            streamer_button_style(v, true),
            StreamerEvent::DisablePermanently,
        ),
    ];
    let sizes = actions
        .each_ref()
        .map(|(label, style, _)| button::size(&ctx, label, style));
    // The panel: a centred column, each child centred in it.
    let actions_w = sizes[0].x + ACTIONS_GAP + sizes[1].x;
    let actions_h = sizes[0].y.max(sizes[1].y);
    let content_w = title.width().max(actions_w);
    let panel = vec2(
        content_w + 2.0 * PANEL_PAD,
        title.height + PANEL_GAP + actions_h,
    );
    let top = stage.top() + snap::centre(stage.height(), panel.y, ppp);
    let content_left = stage.left() + snap::centre(stage.width(), panel.x, ppp) + PANEL_PAD;
    let title_left = content_left + snap::centre(content_w, title.width(), ppp);
    let actions_top = top + title.height + PANEL_GAP;
    let mut x = content_left + snap::centre(content_w, actions_w, ppp);
    let rects = sizes.map(|size| {
        let r = Rect::from_min_size(pos2(x, actions_top), vec2(size.x, actions_h));
        x += size.x + ACTIONS_GAP;
        r
    });

    let mut layer = ui.new_child(UiBuilder::new().max_rect(stage));
    layer.multiply_opacity(opacity);
    // No pointer or keyboard input while hidden.
    let live = props.active;
    if live {
        let buttons = win_buttons_rect(stage);
        let on_control = |p: Pos2| buttons.contains(p) || rects.iter().any(|r| r.contains(p));
        if backdrop_drag_started(&layer, stage, id, on_control) {
            events.push(StreamerEvent::StartDrag);
        }
    }
    layer
        .painter()
        .rect_filled(stage, 0.0, v.bg.alpha(v.bg.a * 0.72).to_color32());
    match win_buttons(&mut layer, stage, id, props.locale, live, v) {
        Some(Caption::Minimize) => events.push(StreamerEvent::Minimize),
        Some(Caption::Close) => events.push(StreamerEvent::Close),
        None => {}
    }
    // No transformed ancestor: the letters round on the window's grid.
    title.paint(
        &layer,
        stage.min,
        pos2(title_left, top),
        wave,
        v.afk_text,
        1.0,
    );
    for (index, ((label, style, event), r)) in actions.into_iter().zip(rects).enumerate() {
        let clicked = button::button(
            &mut layer,
            r,
            id.with(("action", index)),
            &ButtonProps {
                label: &label,
                aria_label: None,
                style: &style,
                enabled: live,
                vars: v,
                focus: FocusCtx {
                    visible: props.focus_visible,
                },
            },
        );
        if clicked {
            events.push(event);
        }
    }
    events
}

pub struct PinProps<'a> {
    pub vars: &'a Vars,
    pub locale: Locale,
    pub attempt: &'a str,
    /// The last attempt's error, translated.
    pub error: Option<&'a str>,
    /// The field takes input (not unlocking, not waiting out a retry).
    pub input_enabled: bool,
    /// A matching code: the overlay fades away.
    pub unlocking: bool,
    /// Put keyboard focus in the field this frame.
    pub focus: bool,
    pub code_len: usize,
    /// Enough wrong codes: the "Forgot PIN?" link shows under the field.
    pub help_offered: bool,
    /// The help, in the place of the field.
    pub help: Option<PinHelp<'a>>,
    /// The link and the buttons show their keyboard focus ring.
    pub focus_visible: bool,
    pub dark: bool,
}

/// The help of a forgotten PIN: what to delete with the app closed, what is
/// lost and what stays.
pub struct PinHelp<'a> {
    /// The folder of `settings.json`.
    pub folder: &'a str,
    /// Why the folder did not open, translated.
    pub error: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinEvent {
    /// The field's new value.
    Attempt(String),
    /// Open the help, or go back to the field.
    Help(bool),
    /// The help's button: open the settings folder.
    OpenFolder,
    Minimize,
    Close,
    /// Mousedown on the backdrop: the overlay covers the title bar.
    StartDrag,
}

/// The field's id: the screen focuses it.
pub fn pin_input_id() -> Id {
    Id::unique("pin-lock").with("input")
}

/// The PIN field: 16 px centred, letter spacing 0.22em, padding 9 10, a
/// 1 px theme border turning yellow on focus, on the background, radius 8.
fn input_style(v: &Vars) -> FieldStyle {
    FieldStyle {
        font: TextStyle::new(16.0, 400)
            .line_height(LineHeight::Px(24.0))
            .letter_spacing_em(0.22)
            .align(TextAlign::Center),
        line: 24.0,
        padding: vec2(10.0, 9.0),
        border: 1.0,
        radius: 8.0,
        background: v.bg,
        border_color: v.border,
        border_focus: FOCUS,
        placeholder: v.fg_subtle,
        // Segoe UI's ascent plus descent at 16 px.
        caret_height: 21.28,
        caret_scaled: true,
        border_transition: false,
    }
}

/// The PIN lock over `window`.
pub fn pin_overlay(ui: &mut Ui, window: Rect, props: &PinProps) -> Vec<PinEvent> {
    let ctx = ui.ctx().clone();
    let ppp = ctx.pixels_per_point();
    let v = props.vars;
    let id = Id::unique("pin-lock");
    let mut events = Vec::new();
    let leaving = anim::transition_bool(&ctx, id.with("unlocking"), props.unlocking, &T_UNLOCK);
    let opacity = 1.0 - leaving;

    let title_style = TextStyle::new(15.0, 400)
        .line_height(LineHeight::Px(22.5))
        .color(v.fg.to_color32());
    let prompt_style = TextStyle::new(12.0, 400)
        .line_height(LineHeight::Px(18.0))
        .color(v.fg_muted.to_color32());
    let error_style = TextStyle::new(11.0, 400)
        .line_height(LineHeight::Px(16.5))
        .color(v.danger.to_color32());
    let field = input_style(v);
    let field_h = field.height(ppp);
    let link = button::link_style(v);
    let forgot = translate(props.locale, "pin.forgot");

    // The card: its content stacks 10 px apart.
    let border = snap::border_width(1.0, ppp);
    let card_w = 320f32.min(window.width() * 0.86);
    let help = props
        .help
        .as_ref()
        .map(|h| HelpRows::new(&ctx, h, props, card_w - 2.0 * (CARD_PAD + border)));
    let content_h = match &help {
        Some(help) => 22.5 + help.height(),
        None => {
            let error = props.error.map_or(0.0, |_| CARD_GAP + 16.5);
            let link = if props.help_offered {
                CARD_GAP + 18.0
            } else {
                0.0
            };
            22.5 + CARD_GAP + 18.0 + CARD_GAP + field_h + error + link
        }
    };
    let card_h = content_h + 2.0 * (CARD_PAD + border);
    let card = Rect::from_min_size(
        window.min
            + vec2(
                (window.width() - card_w) / 2.0,
                (window.height() - card_h) / 2.0,
            ),
        vec2(card_w, card_h),
    );
    let buttons = win_buttons_rect(window);

    let mut layer = ui.new_child(UiBuilder::new().max_rect(window));
    layer.multiply_opacity(opacity);
    // No pointer input once it unlocks.
    let live = !props.unlocking;
    if live {
        let on_control = |p: Pos2| card.contains(p) || buttons.contains(p);
        if backdrop_drag_started(&layer, window, id, on_control) {
            events.push(PinEvent::StartDrag);
        }
    }
    layer
        .painter()
        .rect_filled(window, 0.0, Rgba::new(0.0, 0.0, 0.0, 0.35).to_color32());

    match win_buttons(&mut layer, window, id, props.locale, live, v) {
        Some(Caption::Minimize) => events.push(PinEvent::Minimize),
        Some(Caption::Close) => events.push(PinEvent::Close),
        None => {}
    }

    // The card slides 8 px down and shrinks to 0.98 as it fades.
    let transform =
        TSTransform::from_translation(card.center().to_vec2() + vec2(0.0, 8.0 * leaving))
            * TSTransform::from_scaling(1.0 - 0.02 * leaving)
            * TSTransform::from_translation(-card.center().to_vec2());
    let title_text = match help {
        Some(_) => forgot.clone(),
        None => translate(props.locale, "pin.lockedTitle"),
    };
    let prompt_text = translate(props.locale, "pin.lockedPrompt");
    // The help takes the focus as it opens.
    let opened = help.is_some();
    let was_open = ctx.data_mut(|d| {
        std::mem::replace(d.get_temp_mut_or_default::<bool>(id.with("help")), opened)
    });
    layer.with_visual_transform(transform, |ui| {
        let mut card_ui = a11y::dialog(ui, card, &title_text, None);
        card_ui.multiply_opacity(1.0 - leaving);
        BoxStyle {
            background: v.bg_card,
            radius: Corners::all(12.0),
            border: Border::all(border, v.border),
            shadows: vec![BoxShadow {
                offset: vec2(0.0, 20.0),
                blur: 40.0,
                spread: 0.0,
                color: Rgba::new(0.0, 0.0, 0.0, 0.45),
                inset: false,
            }],
            ..BoxStyle::default()
        }
        .paint(card_ui.painter(), snap::rect(card, ppp));
        let left = card.left() + border + CARD_PAD;
        let width = card.width() - 2.0 * (border + CARD_PAD);
        let mut y = card.top() + border + CARD_PAD;
        let mut line = |h: f32| {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h + CARD_GAP;
            r
        };
        let title_id = id.with("title");
        a11y::label(&card_ui, line(22.5), title_id, &title_text, &title_style);
        if let Some(help) = &help {
            let top = pos2(left, card.top() + border + CARD_PAD + 22.5);
            help.draw(&mut card_ui, top, id, !was_open, props, &mut events);
            return;
        }
        let prompt_id = id.with("prompt");
        let at = line(18.0);
        a11y::label(&card_ui, at, prompt_id, &prompt_text, &prompt_style);
        let input = line(field_h);
        if props.focus && props.input_enabled {
            ctx.memory_mut(|m| m.request_focus(pin_input_id()));
        }
        let mut value = props.attempt.to_string();
        let changed = text_input::text_input(
            &mut card_ui,
            input,
            pin_input_id(),
            &mut value,
            &TextInputProps {
                style: &field,
                kind: InputKind::Password,
                placeholder: &translate(props.locale, "pin.placeholder"),
                label: &prompt_text,
                max_len: Some(props.code_len),
                enabled: props.input_enabled && live,
                vars: v,
                dark: props.dark,
            },
        )
        .changed;
        if changed {
            events.push(PinEvent::Attempt(value));
        }
        if let Some(error) = props.error {
            a11y::alert(&card_ui, line(16.5), id.with("error"), error, &error_style);
        }
        if props.help_offered {
            let size = button::size(&ctx, &forgot, &link);
            let at = Rect::from_min_size(line(18.0).min, vec2(size.x.min(width), 18.0));
            let link = help_button(&forgot, &link, live, props);
            if button::button(&mut card_ui, at, id.with("forgot"), &link) {
                events.push(PinEvent::Help(true));
            }
        }
    });
    events
}

fn help_button<'a>(
    label: &'a str,
    style: &'a ButtonStyle,
    enabled: bool,
    props: &'a PinProps,
) -> ButtonProps<'a> {
    ButtonProps {
        label,
        aria_label: None,
        style,
        enabled,
        vars: props.vars,
        focus: FocusCtx {
            visible: props.focus_visible,
        },
    }
}

/// The help under its title: its texts wrapped to the card, then its two
/// buttons, [`CARD_GAP`] apart.
struct HelpRows {
    /// Each text with its height and the gap above it.
    texts: Vec<(String, TextStyle, f32, f32)>,
    /// The last text is an error.
    error: bool,
    buttons: [(String, PinEvent, Vec2); 2],
    style: ButtonStyle,
    width: f32,
}

impl HelpRows {
    fn new(ctx: &Context, help: &PinHelp, props: &PinProps, width: f32) -> HelpRows {
        let v = props.vars;
        let text = |color: Rgba| {
            TextStyle::new(12.0, 400)
                .line_height(LineHeight::Px(18.0))
                .color(color.to_color32())
        };
        let say = |key: &str| translate(props.locale, key);
        let mut texts = vec![
            (say("pin.helpSteps"), text(v.fg_muted)),
            (help.folder.to_string(), text(v.fg).overflow_anywhere()),
            (say("pin.helpLost"), text(v.fg_muted)),
            (say("pin.helpKept"), text(v.fg_muted)),
        ];
        texts.extend(help.error.map(|e| (e.to_string(), text(v.danger))));
        let style = button::export_style(v);
        let button = |key: &str, event: PinEvent| {
            let label = say(key);
            let size = button::size(ctx, &label, &style);
            (label, event, size)
        };
        let mut rows = HelpRows {
            texts: texts
                .into_iter()
                .map(|(t, s)| {
                    let h = text_height(ctx, &t, &s, width);
                    (t, s, h, CARD_GAP)
                })
                .collect(),
            error: help.error.is_some(),
            buttons: [
                button("descriptor.openFolder", PinEvent::OpenFolder),
                button("common.back", PinEvent::Help(false)),
            ],
            style,
            width,
        };
        // Lost and kept read as one text.
        rows.texts[3].3 = 0.0;
        rows
    }

    fn height(&self) -> f32 {
        let texts: f32 = self.texts.iter().map(|t| t.3 + t.2).sum();
        texts + CARD_GAP + self.buttons[0].2.y
    }

    /// Draws the rows from `top`, the title's bottom left; `focus` puts the
    /// keyboard on the first button.
    fn draw(
        &self,
        ui: &mut Ui,
        top: Pos2,
        id: Id,
        focus: bool,
        props: &PinProps,
        events: &mut Vec<PinEvent>,
    ) {
        let mut at = top;
        for (index, (text, style, h, gap)) in self.texts.iter().enumerate() {
            at.y += gap;
            let rect = Rect::from_min_size(at, vec2(self.width, *h));
            let tid = id.with(("help", index));
            if self.error && index + 1 == self.texts.len() {
                a11y::alert(ui, rect, tid, text, style);
            } else {
                a11y::label(ui, rect, tid, text, style);
            }
            at.y += h;
        }
        at.y += CARD_GAP;
        for (index, (label, event, size)) in self.buttons.iter().enumerate() {
            let bid = id.with(("help-button", index));
            if focus && index == 0 {
                ui.memory_mut(|m| m.request_focus(bid));
            }
            let rect = Rect::from_min_size(at, *size);
            let button = help_button(label, &self.style, !props.unlocking, props);
            if button::button(ui, rect, bid, &button) {
                events.push(event.clone());
            }
            at.x += size.x + CARD_GAP;
        }
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            events.push(PinEvent::Help(false));
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Context, Event, Modifiers, Pos2, RawInput};

    use super::*;

    const WINDOW: Rect = Rect::from_min_max(Pos2::ZERO, pos2(860.0, 440.0));

    struct Bench {
        ctx: Context,
        vars: Vars,
        time: f64,
        attempt: String,
        unlocking: bool,
        error: Option<String>,
        help_offered: bool,
        help: bool,
        /// The last frame's AccessKit nodes.
        nodes: Vec<egui::accesskit::Node>,
    }

    impl Bench {
        fn new() -> Bench {
            let vars = Vars::new(&accshift_theme::ResolvedTheme::new(
                &accshift_theme::theme_application(
                    &accshift_theme::ThemeRegistry::new().theme(Some("glass-dark")),
                    100.0,
                    true,
                ),
            ));
            Bench {
                ctx: Context::default(),
                vars,
                time: 0.0,
                attempt: String::new(),
                unlocking: false,
                error: None,
                help_offered: false,
                help: false,
                nodes: Vec::new(),
            }
        }

        fn frame(&mut self, events: Vec<Event>, focus: bool) -> Vec<PinEvent> {
            self.time += 0.02;
            let input = RawInput {
                screen_rect: Some(WINDOW),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let props = PinProps {
                vars: &self.vars,
                locale: Locale::En,
                attempt: &self.attempt,
                error: self.error.as_deref(),
                input_enabled: !self.unlocking,
                unlocking: self.unlocking,
                focus,
                code_len: 4,
                help_offered: self.help_offered,
                help: self.help.then_some(PinHelp {
                    folder: "C:/data/user",
                    error: None,
                }),
                focus_visible: true,
                dark: true,
            };
            let mut out = Vec::new();
            let mut output = self.ctx.run_ui(input, |ui| {
                out = pin_overlay(ui, WINDOW, &props);
            });
            output.textures_delta.clear();
            let tree = output.platform_output.accesskit_update;
            self.nodes = tree.map_or(Vec::new(), |t| t.nodes.into_iter().map(|n| n.1).collect());
            // The screen stores what the field reported.
            for event in &out {
                match event {
                    PinEvent::Attempt(value) => self.attempt = value.clone(),
                    PinEvent::Help(open) => self.help = *open,
                    _ => {}
                }
            }
            out
        }

        fn drag(&mut self, from: Pos2) -> Vec<PinEvent> {
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let to = from + vec2(20.0, 12.0);
            let mut out = self.frame(vec![Event::PointerMoved(from)], false);
            out.extend(self.frame(vec![button(from, true)], false));
            out.extend(self.frame(vec![Event::PointerMoved(to)], false));
            out.extend(self.frame(vec![button(to, false)], false));
            out
        }
    }

    fn text(t: &str) -> Vec<Event> {
        vec![Event::Text(t.into())]
    }

    #[test]
    fn typing_in_the_focused_field_reports_each_attempt() {
        let mut bench = Bench::new();
        assert!(bench.frame(Vec::new(), true).is_empty());
        assert_eq!(
            bench.frame(text("12"), false),
            [PinEvent::Attempt("12".into())]
        );
        assert_eq!(
            bench.frame(text("3"), false),
            [PinEvent::Attempt("123".into())]
        );
        assert_eq!(
            bench.frame(text("45"), false),
            [PinEvent::Attempt("1234".into())]
        );
        // A full code takes nothing more.
        assert!(bench.frame(text("6"), false).is_empty());
    }

    #[test]
    fn a_screen_reader_gets_the_lock_and_its_error() {
        use egui::accesskit::Live;
        let mut bench = Bench::new();
        bench.ctx.enable_accesskit();
        bench.error = Some("Wrong code".into());
        bench.frame(Vec::new(), true);
        let title = translate(Locale::En, "pin.lockedTitle");
        let prompt = translate(Locale::En, "pin.lockedPrompt");
        let has = |role, name: &str| {
            let named = |n: &&egui::accesskit::Node| {
                n.role() == role && (n.label() == Some(name) || n.value() == Some(name))
            };
            let node = bench.nodes.iter().find(named);
            node.unwrap_or_else(|| panic!("no {role:?} {name:?} in {:?}", bench.nodes))
        };
        assert!(has(Role::Dialog, &title).is_modal());
        has(Role::Label, &title);
        has(Role::Label, &prompt);
        has(Role::PasswordInput, &prompt);
        let error = has(Role::Alert, "Wrong code");
        assert_eq!(error.live(), Some(Live::Assertive));
    }

    /// Tab, Enter and Escape are enough: from the field to the link, into
    /// the help, to its folder button and back.
    #[test]
    fn the_keyboard_reaches_the_forgotten_pin_help() {
        let key = |key: Key| {
            [true, false]
                .map(|pressed| Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                })
                .to_vec()
        };
        let mut bench = Bench::new();
        bench.ctx.enable_accesskit();
        let says = |bench: &Bench, text: &str| {
            let is = |n: &egui::accesskit::Node| n.value() == Some(text);
            bench.nodes.iter().any(is)
        };
        let open = |bench: &mut Bench| {
            bench.frame(Vec::new(), true);
            bench.frame(key(Key::Tab), false);
            bench.frame(key(Key::Enter), false)
        };
        assert!(open(&mut bench).is_empty(), "no link before three codes");

        bench.help_offered = true;
        assert_eq!(open(&mut bench), [PinEvent::Help(true)]);
        bench.frame(Vec::new(), false);
        assert!(says(&bench, "C:/data/user"));
        assert!(says(&bench, &translate(Locale::En, "pin.helpKept")));
        assert_eq!(bench.frame(key(Key::Enter), false), [PinEvent::OpenFolder]);
        assert_eq!(
            bench.frame(key(Key::Escape), false),
            [PinEvent::Help(false)]
        );
        // The app gives the focus back to the field: typing works at once.
        bench.frame(Vec::new(), true);
        assert_eq!(
            bench.frame(text("1"), false),
            [PinEvent::Attempt("1".into())]
        );
    }

    /// The help keeps both buttons on screen in the smallest window, with a
    /// usual Windows folder, in every language.
    #[test]
    fn the_help_fits_the_smallest_window() {
        let ctx = Context::default();
        text::install(&ctx, true);
        let vars = Bench::new().vars;
        let min = vec2(
            accshift_core::config::MIN_WINDOW_WIDTH as f32,
            accshift_core::config::MIN_WINDOW_HEIGHT as f32,
        );
        for locale in accshift_app::i18n::LOCALES {
            let props = PinProps {
                vars: &vars,
                locale,
                attempt: "",
                error: None,
                input_enabled: true,
                unlocking: false,
                focus: false,
                code_len: 4,
                help_offered: true,
                help: Some(PinHelp {
                    folder: r"C:\Users\firstname.name\AppData\Roaming\com.accshift.desktop\user",
                    error: Some("Could not open the folder"),
                }),
                focus_visible: false,
                dark: true,
            };
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, min)),
                ..Default::default()
            };
            let mut size = Vec2::ZERO;
            let mut out = ctx.run_ui(input, |ui| {
                let width = 320.0 - 2.0 * (CARD_PAD + 1.0);
                let rows = HelpRows::new(ui.ctx(), props.help.as_ref().unwrap(), &props, width);
                let buttons = rows.buttons[0].2.x + CARD_GAP + rows.buttons[1].2.x;
                size = vec2(buttons, 22.5 + rows.height() + 2.0 * (CARD_PAD + 1.0));
                assert!(buttons <= width, "{locale:?}: buttons {buttons} wide");
            });
            out.textures_delta.clear();
            assert!(size.y <= min.y, "{locale:?}: {} tall", size.y);
        }
    }

    #[test]
    fn the_backdrop_drags_the_window_and_the_card_does_not() {
        let mut bench = Bench::new();
        bench.frame(Vec::new(), false);
        assert_eq!(bench.drag(pos2(60.0, 300.0)), [PinEvent::StartDrag]);
        assert!(bench.drag(pos2(430.0, 220.0)).is_empty());
    }

    #[test]
    fn an_unlocking_overlay_takes_no_input() {
        let mut bench = Bench::new();
        bench.frame(Vec::new(), true);
        bench.unlocking = true;
        assert!(bench.frame(text("1"), true).is_empty());
        assert!(bench.drag(pos2(60.0, 300.0)).is_empty());
        let close = pos2(842.0, 18.0);
        let mut out = bench.frame(vec![Event::PointerMoved(close)], false);
        for pressed in [true, false] {
            out.extend(bench.frame(
                vec![Event::PointerButton {
                    pos: close,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                false,
            ));
        }
        assert!(out.is_empty());
    }

    #[test]
    fn the_wordmark_line_matches_the_measured_box() {
        // glass-dark at 1x: the wordmark's box 96.453 tall, its letters 3 px
        // below its top (strut: Segoe UI 88/88, baseline 80; letters: VT323
        // 103.84 on a 93.456 line, baseline 77).
        let strut = text::LineBox {
            height: 88.0,
            baseline: 80.0,
        };
        let letters = text::LineBox {
            height: 93.453125,
            baseline: 77.0,
        };
        assert_eq!(on_baseline(strut, letters), (96.453125, 3.0));
        // The version strip: a 24 px strut (baseline 18) around 11 px text
        // (baseline 10) puts the span 8 px down.
        let strut = text::LineBox {
            height: 24.0,
            baseline: 18.0,
        };
        let span = text::LineBox {
            height: 11.0,
            baseline: 10.0,
        };
        assert_eq!(on_baseline(strut, span), (24.0, 8.0));
        assert_eq!(ceil_unit(44.6512, 1.0), 44.65625);
    }

    #[test]
    fn the_wave_starts_mid_swing_and_steps_per_letter() {
        // The delay counts on the clock: after a 2.5 s delay, the reveal
        // reads 2.5 s.
        assert!((wave_offset(2.5, 0) + 22.0).abs() < 1e-3);
        let expected = ((2.5 * 0.3 * std::f64::consts::TAU + 0.7).sin() * 22.0) as f32;
        assert!((wave_offset(2.5, 1) - expected).abs() < 1e-4);
        // One period is 1 / 0.3 s.
        assert!((wave_offset(2.5 + 1.0 / 0.3, 3) - wave_offset(2.5, 3)).abs() < 1e-3);
    }

    /// The streamer overlay alone over the 860x440 window.
    struct StreamerBench {
        ctx: Context,
        vars: Vars,
        time: f64,
        active: bool,
    }

    impl StreamerBench {
        fn new() -> StreamerBench {
            // The app's faces: the layout follows the measured text.
            let ctx = Context::default();
            text::install(&ctx, false);
            StreamerBench {
                ctx,
                vars: Bench::new().vars,
                time: 0.0,
                active: true,
            }
        }

        fn frame(&mut self, events: Vec<Event>) -> Vec<StreamerEvent> {
            self.time += 0.02;
            let input = RawInput {
                screen_rect: Some(WINDOW),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let props = StreamerProps {
                vars: &self.vars,
                locale: Locale::En,
                active: self.active,
                wave: true,
                focus_visible: false,
            };
            let mut out = Vec::new();
            let mut output = self.ctx.run_ui(input, |ui| {
                out = streamer_overlay(ui, WINDOW, &props);
            });
            output.textures_delta.clear();
            out
        }

        fn press(&mut self, from: Pos2, to: Pos2) -> Vec<StreamerEvent> {
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let mut out = self.frame(vec![Event::PointerMoved(from)]);
            out.extend(self.frame(vec![button(from, true)]));
            out.extend(self.frame(vec![Event::PointerMoved(to)]));
            out.extend(self.frame(vec![button(to, false)]));
            out
        }
    }

    // Measured on glass-dark at 100%: "Disable" at 314.97..388.89, "Disable
    // permanently" at 398.89..545, both 248.88..286.88.
    const DISABLE: Pos2 = pos2(351.0, 268.0);
    const PERMANENTLY: Pos2 = pos2(472.0, 268.0);

    #[test]
    fn the_streamer_buttons_report_their_action() {
        let mut bench = StreamerBench::new();
        bench.frame(Vec::new());
        assert_eq!(bench.press(DISABLE, DISABLE), [StreamerEvent::Dismiss]);
        assert_eq!(
            bench.press(PERMANENTLY, PERMANENTLY),
            [StreamerEvent::DisablePermanently]
        );
        assert_eq!(
            bench.press(pos2(806.0, 18.0), pos2(806.0, 18.0)),
            [StreamerEvent::Minimize]
        );
    }

    #[test]
    fn the_streamer_backdrop_drags_and_its_buttons_do_not() {
        let mut bench = StreamerBench::new();
        bench.frame(Vec::new());
        // The title is not a button: it drags too.
        assert_eq!(
            bench.press(pos2(430.0, 190.0), pos2(450.0, 202.0)),
            [StreamerEvent::StartDrag]
        );
        assert_eq!(
            bench.press(pos2(60.0, 380.0), pos2(80.0, 392.0)),
            [StreamerEvent::StartDrag]
        );
        assert!(bench
            .press(DISABLE, DISABLE + vec2(20.0, 12.0))
            .iter()
            .all(|e| *e != StreamerEvent::StartDrag));
    }

    #[test]
    fn a_hidden_streamer_overlay_takes_no_input() {
        let mut bench = StreamerBench::new();
        bench.active = false;
        bench.frame(Vec::new());
        assert!(bench.press(DISABLE, DISABLE).is_empty());
        assert!(bench.press(pos2(60.0, 380.0), pos2(80.0, 392.0)).is_empty());
        // Fading out: still drawn, already deaf to the pointer.
        bench.active = true;
        bench.frame(Vec::new());
        bench.active = false;
        assert!(bench.press(DISABLE, DISABLE).is_empty());
    }
}
