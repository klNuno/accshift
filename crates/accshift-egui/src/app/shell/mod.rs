//! The app's layers, drawn back to front:
//!
//! ```text
//! frame
//!   title bar           macOS only, above the stage
//!   stage
//!     shell background  the theme's background colour and image; Liquid
//!                       Glass adds its inset highlights and the rim lens
//!     title bar         Windows and Linux
//!     panel             the workspace, settings or personas
//!     sheen             the Liquid Glass sheen
//!     frost             over the panel while the secure screen obscures it
//!     bulk edit bar, toasts, dialogs, command palette, context menu
//!   obscured filter     blur and scale over the stage
//!   onboarding
//!   screen overlays     the AFK cover and its version strip, the streamer
//!                       overlay, then the PIN lock
//! ```
//!
//! The obscured shell (the secure screen or streamer mode: a 10 px blur,
//! 82% saturation, a 1.01 scale, 320 ms ease-out) is a [`Mark::Filter`]
//! after the shell's shapes: the software renderer filters them as one
//! layer, once. While it shows, nothing loops in the shell
//! ([`anim::hold_loops`]).
//!
//! No entrance fade: the first frame after the boot payload is the final
//! one. Before the boot payload lands nothing but the stand-in desktop of a
//! scene run is drawn. A boot that failed draws [`boot_error`] instead of
//! the shell.

use accshift_app::actions::keyboard::KeyScope;
use accshift_app::bulk_edit::BarStep;
use accshift_app::i18n::Locale;
use accshift_theme::ColorScheme;
use egui::{pos2, Color32, Context, Rect, Ui, UiBuilder};

use super::platforms::{PlatformDef, RuntimeOs};
use super::vars::Vars;
use super::{Action, AppModel, Booted, Navigation};
use crate::screens::settings;
use crate::theme::Rgba;
use crate::ui::anim::{self, Motion, Timing, Transition};
use crate::ui::backdrop_filter::Mark;
use crate::ui::components::boot_error::{self, BootErrorEvent};
use crate::ui::components::context_menu;
use crate::ui::components::dialog::DialogProps;
use crate::ui::components::onboarding;
use crate::ui::components::title_bar::{self, TitleBarProps, UpdateCta};

mod overlays;
mod stage;

use overlays::{run_overlay_pass, tour_platforms, SecureView};
use stage::Stage;

/// The obscured shell's filter and scale: 320 ms ease-out.
const OBSCURE: Transition = Transition::new(0.32, Timing::EASE_OUT).at_most(60.0);
/// The cover of a reopened window: easing in would show the names first,
/// easing out would blur every reopening.
const AT_ONCE: Transition = Transition::new(0.0, Timing::EASE_OUT);

/// What every layer reads, taken from the model before anything draws.
struct FrameView {
    /// The window in the stage's points.
    screen: Rect,
    /// The stage ([`crate::zoom::stage_rect`]): the same rect at 100%.
    window: Rect,
    vars: Vars,
    locale: Locale,
    motion: Motion,
    os: RuntimeOs,
    /// The theme's colour scheme is dark.
    dark: bool,
    /// The theme's `--accent-fg`, the text colour over the accent.
    accent_fg: Rgba,
    nav: Navigation,
    /// The active tab's platform runs on this OS.
    active_usable: bool,
    focus_visible: bool,
    title_bar_h: f32,
    now: f64,
}

impl FrameView {
    fn read(app: &AppModel, b: &Booted, screen: Rect, window: Rect, now: f64) -> FrameView {
        let os = b.runtime_os;
        let nav = b.nav.clone();
        let vars = b.theme.vars.clone();
        let accent_fg = b.theme.accent_fg;
        let active_usable = b
            .platforms
            .iter()
            .find(|p| p.id == nav.active_tab)
            .is_some_and(|p| p.supports(os));
        FrameView {
            screen,
            window,
            vars,
            locale: b.locale,
            motion: b.theme.motion,
            os,
            dark: b.theme.theme.color_scheme == ColorScheme::Dark,
            accent_fg,
            nav,
            active_usable,
            focus_visible: app.focus_visible,
            title_bar_h: title_bar::height(os),
            now,
        }
    }

    fn dialog_props(&self, mount: u64) -> DialogProps<'_> {
        DialogProps {
            vars: &self.vars,
            locale: self.locale,
            viewport: self.window,
            focus_visible: self.focus_visible,
            dark: self.dark,
            mount,
        }
    }
}

/// What the title bar shows, owned so its props can borrow it while the
/// model is drawn.
struct TitleBarView {
    enabled: Vec<PlatformDef>,
    unavailable: Vec<String>,
    update_cta: Option<(String, String, bool)>,
    hide_actions: bool,
    personas_visible: bool,
    can_refresh: bool,
    can_add_account: bool,
    show_bulk_edit: bool,
    bulk_edit_active: bool,
    maximized: bool,
    snap_hover: bool,
}

impl TitleBarView {
    fn read(ctx: &Context, app: &AppModel, b: &Booted, fv: &FrameView) -> TitleBarView {
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let enabled: Vec<PlatformDef> = b
            .platforms
            .iter()
            .filter(|p| b.stores.settings().enabled_platforms.contains(&p.id))
            .cloned()
            .collect();
        let unavailable = enabled
            .iter()
            .filter(|p| !p.supports(fv.os))
            .map(|p| p.id.clone())
            .collect();
        let nav = &fv.nav;
        let active_def = b.platforms.iter().find(|p| p.id == nav.active_tab);
        let loader = &b.accounts.loading.loader;
        let idle = fv.active_usable && !b.accounts.loading.adapter_loading();
        let update_cta = app.updates.cta().map(|(label, title, disabled)| {
            (
                label.resolve(b.locale),
                title.resolve(b.locale),
                disabled || app.update_waits(),
            )
        });
        TitleBarView {
            enabled,
            unavailable,
            update_cta,
            hide_actions: app.onboarding.hide_actions(),
            personas_visible: b.stores.settings().personas_enabled,
            can_refresh: idle && !nav.show_personas,
            can_add_account: idle
                && !loader.adding()
                && !b.accounts.add_flow.is_active()
                && !nav.show_personas,
            show_bulk_edit: active_def.is_some_and(|p| p.bulk_edit)
                && !nav.show_settings
                && !nav.show_personas
                && fv.active_usable,
            bulk_edit_active: b.bulk.is_open(),
            maximized,
            snap_hover: crate::window::maximize_hover(),
        }
    }

    fn props<'a>(&'a self, fv: &'a FrameView) -> TitleBarProps<'a> {
        TitleBarProps {
            vars: &fv.vars,
            locale: fv.locale,
            runtime_os: fv.os,
            hide_actions: self.hide_actions,
            personas_visible: self.personas_visible,
            personas_active: fv.nav.show_personas,
            active_tab: &fv.nav.active_tab,
            enabled_platforms: &self.enabled,
            unavailable: &self.unavailable,
            can_refresh: self.can_refresh,
            can_add_account: self.can_add_account,
            show_bulk_edit: self.show_bulk_edit,
            bulk_edit_active: self.bulk_edit_active,
            show_settings: fv.nav.show_settings,
            update_cta: self
                .update_cta
                .as_ref()
                .map(|(label, title, disabled)| UpdateCta {
                    label,
                    title,
                    disabled: *disabled,
                }),
            maximized: self.maximized,
            snap_hover: self.snap_hover,
            focus_visible: fv.focus_visible,
        }
    }
}

/// A child of `ui` over `rect`, clipped to it.
fn layer<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    add(&mut child)
}

pub(super) fn draw(app: &mut AppModel, ui: &mut Ui, now: f64) -> Vec<Action> {
    if let Some(mut old) = app.overlay_output.take() {
        old.textures_delta.clear();
    }
    let screen = ui.max_rect();
    let window = crate::zoom::stage_rect(ui.ctx(), screen);
    paint_desktop(app, ui, screen);
    let Some(booted) = app.booted.as_ref() else {
        app.overlay_active = false;
        return boot_error_screen(app, ui, screen);
    };
    let ctx = ui.ctx().clone();
    // The title bar and the grid record the tour's targets as they draw.
    onboarding::reset_targets(&ctx);
    let fv = FrameView::read(app, booted, screen, window, now);
    let title_bar_view = TitleBarView::read(&ctx, app, booted, &fv);
    let title_bar_props = title_bar_view.props(&fv);
    let compatible_platforms = title_bar_view
        .enabled
        .iter()
        .filter(|p| p.supports(fv.os))
        .count();
    let (mac_bar, stage) = if fv.os == RuntimeOs::Macos {
        let (bar, rest) = window.split_top_bottom_at_y(window.top() + fv.title_bar_h);
        (Some(bar), rest)
    } else {
        (None, window)
    };
    // Media query widths are the window's, outside the stage's zoom.
    let settings_view = fv.nav.show_settings.then(|| {
        let mut view = settings::View::new(booted, crate::zoom::viewport(&ctx).x);
        view.shortcuts = app.shortcuts_view();
        view
    });
    let palette_commands = app.palette.is_some().then(|| app.palette_commands());
    let bulk_step = booted.bulk.bar().map(|bar| bar.step());
    // The bar's Escape while it owns the keyboard.
    let bulk_escape = bulk_step.is_some() && app.key_scope() == KeyScope::BulkEdit;
    if app.dialogs.context_menu().is_none() {
        // Nothing open: the next menu mounts fresh.
        context_menu::reset(&ctx);
    }
    // The telemetry onboarding, unless the secure screen suspended
    // rendering.
    let suspended = booted.secure.render_suspended();
    // The restart modal stays on top of the stage; the tour waits.
    let restart = restart_modal(app, fv.locale);
    let tour_open = app.onboarding.view.is_some() && !suspended && restart.is_none();
    let modal = covers_panel(app, tour_open, bulk_step);
    let secure = SecureView::read(booted, app.backend.as_ref());
    let pin_focus = std::mem::take(&mut app.pin_focus);
    let streaming = secure.streamer.active;
    let cover = Cover::read(&ctx, &secure);
    anim::hold_loops(&ctx, cover.up);
    let tour_names =
        tour_open.then(|| tour_platforms(&booted.platforms, &booted.detected_platforms, fv.os));
    let tour_detected = !booted.detected_platforms.is_empty();
    let Some(Booted {
        accounts,
        workspace: ws,
        theme,
        stores,
        platforms,
        personas: persona_ctl,
        registry: theme_registry,
        bulk,
        bulk_mount,
        ..
    }) = app.booted.as_mut()
    else {
        return Vec::new();
    };
    // The shell takes no input under the lock or streamer mode, and no
    // keyboard under the tour: it runs on its own context, with its own
    // focus, and the stage's focus would see the same keys. The pointer
    // still reaches the title bar the tour leaves live.
    let held = if secure.pin.is_some() || streaming {
        Some(ctx.input_mut(|i| std::mem::take(&mut i.events)))
    } else if tour_open {
        Some(ctx.input_mut(|i| {
            let all = i.events.clone();
            i.events.retain(|e| !is_keyboard(e));
            all
        }))
    } else {
        None
    };
    if held.is_some() {
        // egui read Tab and the arrows as the pass began: cancel the move.
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }
    let mut stage_layers = Stage {
        fv: &fv,
        title_bar: &title_bar_props,
        jobs: &app.jobs,
        liquid: &app.liquid,
        theme,
        modal,
        frost: cover.frost,
        stores,
        accounts,
        ws,
        platform: platforms.iter().find(|p| p.id == fv.nav.active_tab),
        compatible_platforms,
        settings_view,
        settings_panel: &mut app.settings_panel,
        personas_panel: &mut app.personas.panel,
        persona_ctl,
        bulk,
        bulk_step,
        bulk_mount: *bulk_mount,
        bulk_escape,
        toasts: app.toasts.toasts(),
        theme_registry,
        dialogs: &app.dialogs,
        input_mount: app.input_mount,
        confirm_mount: app.confirm_mount,
        palette: &mut app.palette,
        palette_commands,
        submenus: &app.submenus,
        open_id: app.menu_open_id,
        restart,
        actions: Vec::new(),
    };
    {
        let mut frame_ui = ui.new_child(UiBuilder::new().max_rect(window));
        if let Some(bar) = mac_bar {
            stage_layers.actions.extend(layer(&mut frame_ui, bar, |ui| {
                title_bar::title_bar(ui, bar, &title_bar_props)
            }));
        }
        layer(&mut frame_ui, stage, |ui| {
            stage_layers.draw(ui, stage, mac_bar.is_none())
        });
    }
    let mut actions = stage_layers.actions;
    if let Some(events) = held {
        ctx.input_mut(|i| i.events = events);
    }
    let shield_rect = if secure.pin.is_some() || streaming {
        Some(Rect::from_min_max(
            pos2(screen.left(), stage.top()),
            screen.max,
        ))
    } else if tour_open {
        Some(Rect::from_min_max(
            pos2(screen.left(), screen.top() + fv.title_bar_h),
            screen.max,
        ))
    } else {
        None
    };
    if let Some(shield) = shield_rect {
        // Keep stage hits blocked while an overlay draws on its own unscaled
        // context; onboarding leaves the title bar live.
        egui::Area::new(egui::Id::unique("overlay-stage-shield"))
            .order(egui::Order::Foreground)
            .fixed_pos(shield.min)
            .show(&ctx, |ui| {
                ui.allocate_rect(shield, egui::Sense::click_and_drag());
            });
    }
    // Under the lock and streamer mode the stage gets no input at all.
    app.overlay_captures = secure.pin.is_some() || streaming;
    cover.paint(ui, window);
    let want_overlay = tour_open
        || secure.pin.is_some()
        || streaming
        || secure
            .afk
            .as_ref()
            .is_some_and(|a| a.visible || a.version.is_some())
        || app.overlay_active;
    if want_overlay {
        let tour = app
            .onboarding
            .view
            .as_ref()
            .filter(|_| tour_open)
            .zip(tour_names.as_deref())
            .map(|(view, names)| (view, names, tour_detected));
        actions.extend(run_overlay_pass(
            &app.overlay_ctx,
            &mut app.overlay_fonts_cjk,
            &mut app.overlay_output,
            &mut app.overlay_active,
            &ctx,
            &fv,
            stage.top(),
            tour,
            secure,
            pin_focus,
            &mut app.overlay_a11y,
        ));
    } else {
        app.overlay_a11y.clear();
        crate::ui::components::secure_overlays::seed_hidden(&app.overlay_ctx);
    }
    actions
}

/// What a focused widget reads from the keyboard.
fn is_keyboard(event: &egui::Event) -> bool {
    matches!(
        event,
        egui::Event::Key { .. }
            | egui::Event::Text(_)
            | egui::Event::Copy
            | egui::Event::Cut
            | egui::Event::Paste(_)
            | egui::Event::Ime(_)
    )
}

/// The recorder's stand-in desktop of a scene run, under everything.
fn paint_desktop(app: &AppModel, ui: &Ui, screen: Rect) {
    let Some(desktop) = &app.desktop else {
        return;
    };
    ui.painter().image(
        desktop.id(),
        screen,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    // The backdrop root is the shell: the desktop stays sharp under the
    // dialogs' blur.
    Mark::Root.paint(ui.painter(), screen);
}

/// The boot error screen in place of the shell, nothing while boot runs.
fn boot_error_screen(app: &AppModel, ui: &mut Ui, screen: Rect) -> Vec<Action> {
    let Some(error) = app.boot_error.as_deref() else {
        return Vec::new();
    };
    let locale = accshift_app::i18n::detect_preferred_locale(&super::preferred_languages());
    boot_error::boot_error(ui, screen, locale, error)
        .into_iter()
        .map(|event| match event {
            BootErrorEvent::Close => Action::Close,
            BootErrorEvent::StartDrag => Action::StartDrag,
        })
        .collect()
}

/// The restart modal a restore left, its texts in `locale`; `None` when no
/// restart is needed.
pub(super) fn restart_modal(
    app: &AppModel,
    locale: accshift_app::i18n::Locale,
) -> Option<stage::RestartModal> {
    let message = app.backup.restart_message(locale)?;
    app.backup.restart_needed().then(|| {
        let text = |key| accshift_app::i18n::translate(locale, key);
        stage::RestartModal {
            title: text("settings.backupRestartTitle"),
            message,
            error: app.backup.restart_failure().map(str::to_owned),
            button: text("settings.backupRestartNow"),
        }
    })
}

/// A dialog, the palette or the onboarding's click shield covers the
/// panel: the wheel lands on its overlay, never on the content under it.
fn covers_panel(app: &AppModel, tour_open: bool, bulk_step: Option<BarStep>) -> bool {
    let dialogs = &app.dialogs;
    app.backup.restart_needed()
        || app.palette.is_some()
        || tour_open
        || matches!(bulk_step, Some(BarStep::Settings | BarStep::Copy))
        || (dialogs.input_dialog().is_some() && app.input_mount.is_some())
        || (dialogs.confirm_dialog().is_some() && app.confirm_mount.is_some())
        || app
            .settings_panel
            .as_ref()
            .is_some_and(|p| p.descriptor_preview.is_some() || p.theme_editor.is_some())
}

/// The obscured shell this frame.
struct Cover {
    /// The shell is obscured, or still fading back.
    up: bool,
    /// How much of the filter shows.
    amount: f32,
    /// The secure screen's frost is in the filter.
    frost: bool,
}

impl Cover {
    fn read(ctx: &Context, secure: &SecureView) -> Cover {
        let id = egui::Id::unique("app-shell/obscured");
        let (checked, frosted) = (id.with("checked"), id.with("frosted"));
        let checking = secure.checking;
        let was_checking = ctx.data_mut(|d| {
            let was: bool = d.get_temp(checked).unwrap_or_default();
            d.insert_temp(checked, checking);
            was
        });
        let obscured = secure.obscured || secure.streamer.active || checking;
        let ease = if checking || was_checking {
            AT_ONCE
        } else if obscured {
            OBSCURE
        } else {
            OBSCURE.every_frame()
        };
        let amount = anim::transition_bool(ctx, id, obscured, &ease);
        // The filter fades back with the frost it came with.
        let frost = ctx.data_mut(|d| {
            let frost = d.get_temp_mut_or_default::<bool>(frosted);
            if obscured || amount <= 0.0 {
                *frost = secure.obscured;
            }
            *frost
        });
        Cover {
            up: obscured || amount > 0.0,
            amount,
            frost,
        }
    }

    /// The blur, the saturation and the scale over the stage.
    fn paint(&self, ui: &Ui, window: Rect) {
        if self.amount > 0.0 {
            Mark::Filter {
                sigma: 10.0 * ui.ctx().pixels_per_point(),
                saturate: 0.82,
                scale: 1.01,
                amount: self.amount,
            }
            .paint(ui.painter(), window);
        }
    }
}
