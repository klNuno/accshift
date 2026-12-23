//! Global shortcuts in the app: a delivered id runs the same path as the
//! click or the key it stands for, on the mock with its fake registrar.

use super::*;
use accshift_app::shortcuts::{Combo, ShortcutTarget};
use egui::{pos2, vec2, Event, Modifiers, RawInput, Rect, ViewportId};
use serde_json::json;

use crate::app::settings_panel::SettingsAction;
use crate::app::shortcuts::{
    read_press, toggle_plan, Press, Shortcuts, Stroke, TogglePlan, WindowOp, MOCK_COMMAND,
};
use accshift_app::shortcuts::Key as ComboKey;

const PIN_HASH: &str =
    "000102030405060708090a0b0c0d0e0f:e19d9507e40b77fbb7503faedce7cb4ebf8c6820a8b746d9dfa9fcab899ec65d";
const STEAM_OTHER: &str = "76561198100000002";
/// Marked expired by the dev scenario's session marks.
const STEAM_EXPIRED: &str = "76561198100000007";

/// The dev scenario with `settings` merged over its `client.settings`, the
/// personas seeded, and the fake registrar refusing `taken`.
fn app_with(ctx: &Context, settings: Value, taken: &str) -> (AppModel, Arc<MockBackend>) {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/dev.json")).unwrap();
    fixture["spec"]["switchDelayMs"] = json!(0);
    let personas = json!([{
        "id": "persona-main",
        "name": "Main",
        "color": "",
        "assignments": [{"platformId": "steam", "accountId": STEAM_OTHER}],
    }]);
    let commands = &mut fixture["commands"];
    for (command, path) in [
        (
            "get_boot_payload",
            &["result", "storageSnapshot", "stores"][..],
        ),
        ("load_client_storage_snapshot", &["result", "stores"][..]),
    ] {
        let mut stores = &mut commands[command][0];
        for part in path {
            stores = &mut stores[*part];
        }
        let store = &mut stores["client.settings"];
        store["animations"] = json!("off");
        store["personasEnabled"] = json!(true);
        for (key, value) in settings.as_object().unwrap() {
            store[key] = value.clone();
        }
        stores["client.personas"] = personas.clone();
    }
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock.clone()), Clock::wall());
    app.wait_boot(ctx).unwrap();
    let failures = if taken.is_empty() {
        Vec::new()
    } else {
        vec![(MOCK_COMMAND.to_string(), taken.to_string())]
    };
    app.shortcuts = Shortcuts::mock(&failures);
    (app, mock)
}

fn bound(settings: Value) -> Value {
    json!({ "globalShortcuts": settings })
}

fn raw(events: Vec<Event>) -> RawInput {
    let mut input = RawInput {
        focused: true,
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 680.0))),
        events,
        ..Default::default()
    };
    let vp = input.viewports.get_mut(&ViewportId::ROOT).unwrap();
    vp.focused = Some(true);
    vp.minimized = Some(false);
    input
}

fn frame_with(app: &mut AppModel, ctx: &Context, events: Vec<Event>) {
    let mut output = ctx.run_ui(raw(events), |ui| app.frame(ui));
    output.textures_delta.clear();
}

fn frame(app: &mut AppModel, ctx: &Context) {
    frame_with(app, ctx, Vec::new());
}

/// Ten seconds: the macOS runner boots these mocks slowly under the parallel
/// test load, and the deadline only bounds a failure.
fn pump_until(app: &mut AppModel, ctx: &Context, condition: impl Fn(&AppModel) -> bool) -> bool {
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    while !condition(app) && Instant::now() < deadline {
        frame(app, ctx);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    condition(app)
}

/// Boot frames until the accounts and the service settled.
fn settle(app: &mut AppModel, ctx: &Context) {
    assert!(pump_until(app, ctx, |a| a
        .booted()
        .unwrap()
        .accounts
        .settled()));
    frame(app, ctx);
    frame(app, ctx);
}

/// The fake registrar's id for `combo`, as the OS would deliver it.
fn id_of(app: &AppModel, combo: &str) -> u32 {
    app.fake_registrar()
        .unwrap()
        .id_of(&Combo::parse(combo).unwrap())
        .unwrap_or_else(|| panic!("{combo} is not registered"))
}

fn key(key: egui::Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn has_toast(app: &AppModel, text_key: &str) -> bool {
    app.toasts()
        .toasts()
        .iter()
        .any(|t| t.text == accshift_app::text::Text::key(text_key))
}

#[test]
fn no_binding_registers_nothing_and_builds_no_service() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    assert!(app.shortcuts.service.is_none());
    assert!(app.fake_registrar().unwrap().registered().is_empty());
}

#[test]
fn the_palette_shortcut_opens_the_palette_like_its_key() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "openPalette": "Ctrl+Alt+K" })), "");
    settle(&mut app, &ctx);
    assert!(app.palette.is_none());
    let id = id_of(&app, "Ctrl+Alt+K");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Reveal);
    frame(&mut app, &ctx);
    assert!(app.palette.is_some());
}

#[test]
fn the_toggle_shortcut_hands_the_window_a_toggle() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "toggleWindow": "Ctrl+Alt+H" })), "");
    settle(&mut app, &ctx);
    let id = id_of(&app, "Ctrl+Alt+H");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Toggle);
    assert_eq!(app.hotkey(&ctx, id + 1000), WindowOp::None);
}

#[test]
fn switch_result_shortcut_survives_a_tab_change() {
    for (failure, key) in [
        (None, "toast.deepLinkSwitched"),
        (Some("Steam is still running"), "toast.switchSteamRunning"),
    ] {
        let ctx = Context::default();
        let (mut app, mock) = app_with(
            &ctx,
            bound(
                json!({ "accounts": [{"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"}] }),
            ),
            "",
        );
        settle(&mut app, &ctx);
        let mut held = super::held::HeldCommands::new(&mock);
        const COMMAND: &str = "platform_switch_account";
        held.hold(COMMAND);
        mock.fail(COMMAND, failure);
        let id = id_of(&app, "Ctrl+Alt+1");
        app.hotkey(&ctx, id);
        // Start the shortcut without polling the result, even for an instant refusal.
        app.tick_shortcuts(&ctx);
        app.tick_deep_links(&ctx);
        assert!(app.booted().unwrap().accounts.loading.loader.switching());
        app.apply_one(&ctx, Action::TabChange("riot".into()));
        assert_eq!(app.booted().unwrap().nav.active_tab, "riot");
        held.release(COMMAND);
        settle(&mut app, &ctx);
        assert!(!app.deep_links.controller.is_busy());
        let loader = &app.booted().unwrap().accounts.loading.loader;
        assert_ne!(loader.current_account(), STEAM_OTHER);
        assert!(loader.error().is_none());
        let report = app
            .booted()
            .unwrap()
            .accounts
            .loading
            .last_switch()
            .unwrap();
        assert_eq!(report.platform_id, "steam");
        assert_eq!(report.account_id, STEAM_OTHER);
        assert!(!report.applied);
        let results: Vec<_> = app
            .toasts()
            .toasts()
            .iter()
            .filter(|t| t.text.key_str() == Some(key))
            .collect();
        assert_eq!(results.len(), 1, "{key}");
        assert!(results[0].duration_ms.is_none());
        assert!(results[0].text.param("account").is_some());
        if failure.is_some() {
            let toast = results[0];
            assert_eq!(
                toast.action.as_ref().and_then(|a| a.label.key_str()),
                Some("common.retry")
            );
            let id = toast.id;
            mock.fail(COMMAND, None);
            app.apply_one(
                &ctx,
                Action::Toast(crate::ui::components::toast::ToastEvent::Action(id)),
            );
            assert!(pump_until(&mut app, &ctx, |a| !a
                .deep_links
                .controller
                .is_busy()));
            settle(&mut app, &ctx);
            let b = app.booted().unwrap();
            assert_eq!(b.nav.active_tab, "steam");
            assert_eq!(b.accounts.loading.loader.current_account(), STEAM_OTHER);
            assert_eq!(mock.seen(COMMAND), 2);
        }
    }
}

#[test]
fn an_account_shortcut_switches_through_the_card_path_with_its_session_notice() {
    let ctx = Context::default();
    let (mut app, mock) = app_with(
        &ctx,
        bound(
            json!({ "accounts": [{"platformId": "steam", "accountId": STEAM_EXPIRED, "keys": "Ctrl+Alt+1"}] }),
        ),
        "",
    );
    settle(&mut app, &ctx);
    let before = mock.seen("platform_switch_account");
    let id = id_of(&app, "Ctrl+Alt+1");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Reveal);
    // No confirm: the user pressed it, like a click.
    assert!(pump_until(&mut app, &ctx, |_| mock
        .seen("platform_switch_account")
        > before));
    assert!(app.dialogs.confirm_dialog().is_none());
    // The #127 notice of an expired session, as a click raises it.
    let notice = accshift_app::platforms::riot::SESSION_EXPIRED_NOTICE_KEY;
    assert!(pump_until(&mut app, &ctx, |a| has_toast(a, notice)));
    assert!(pump_until(&mut app, &ctx, |a| {
        a.booted()
            .unwrap()
            .accounts
            .loading
            .loader
            .current_account()
            == STEAM_EXPIRED
    }));
}

#[test]
fn the_pin_lock_refuses_every_shortcut_but_the_toggle() {
    let ctx = Context::default();
    let (mut app, mock) = app_with(
        &ctx,
        json!({
            "pinEnabled": true,
            "pinHash": PIN_HASH,
            "globalShortcuts": {
                "openPalette": "Ctrl+Alt+K",
                "toggleWindow": "Ctrl+Alt+H",
                "accounts": [{"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"}],
                "personas": [{"personaId": "persona-main", "keys": "Ctrl+Alt+2"}],
            },
        }),
        "",
    );
    // Locked from boot, the accounts may wait: only the service is needed.
    for _ in 0..5 {
        frame(&mut app, &ctx);
    }
    assert!(app.booted().unwrap().secure.is_pin_locked());
    let before = mock.seen("platform_switch_account");
    for combo in ["Ctrl+Alt+K", "Ctrl+Alt+1", "Ctrl+Alt+2"] {
        let id = id_of(&app, combo);
        app.hotkey(&ctx, id);
    }
    for _ in 0..30 {
        frame(&mut app, &ctx);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(app.palette.is_none());
    assert!(app.dialogs.confirm_dialog().is_none());
    assert_eq!(mock.seen("platform_switch_account"), before);
    assert!(app.booted().unwrap().secure.is_pin_locked());
    let toggle = id_of(&app, "Ctrl+Alt+H");
    assert_eq!(app.hotkey(&ctx, toggle), WindowOp::Toggle);
}

#[test]
fn persona_shortcut_rechecks_pin_and_platform_before_starting() {
    for lock in [false, true] {
        let ctx = Context::default();
        let (mut app, mock) = app_with(
            &ctx,
            bound(json!({
                "personas": [{"personaId": "persona-main", "keys": "Ctrl+Alt+2"}]
            })),
            "",
        );
        settle(&mut app, &ctx);
        let id = id_of(&app, "Ctrl+Alt+2");
        app.hotkey(&ctx, id);
        assert!(pump_until(&mut app, &ctx, |app| app
            .dialogs
            .pending_confirm()
            .is_some()));
        let b = app.booted.as_mut().unwrap();
        if lock {
            b.secure.handle_backend_locked();
            assert!(b.secure.is_pin_locked());
        } else {
            let mut s = b.stores.settings().clone();
            s.enabled_platforms = vec!["riot".into()];
            b.stores.save_settings(&s);
        }
        let ticket = app.dialogs.pending_confirm().unwrap();
        app.settle_persona_confirm(ticket, true);
        assert!(!app.booted().unwrap().personas.switching());
        assert_eq!(mock.seen("platform_switch_account"), 0);
        if !lock {
            assert_eq!(
                app.settings_panel.as_ref().unwrap().tab_bar.active_tab(),
                "platforms"
            );
            assert!(app
                .toasts()
                .toasts()
                .iter()
                .any(|t| t.text.key_str() == Some("personas.switchSkipped")));
        }
    }
}

#[test]
fn persona_retry_uses_the_picker_and_only_confirms_the_replacement() {
    use crate::app::personas::PersonasEvent;
    use crate::ui::components::dialog::DialogEvent;
    use accshift_app::actions::personas::PersonaStep;
    use accshift_app::personas::{PersonaAssignment, PersonaPatch};
    let ctx = Context::default();
    let (mut app, mock) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    let id = "persona-main";
    let b = app.booted.as_mut().unwrap();
    b.nav.show_personas = true;
    b.personas.update(
        &mut b.stores,
        id,
        &PersonaPatch {
            assignments: Some(vec![
                PersonaAssignment {
                    platform_id: "steam".into(),
                    account_id: "gone".into(),
                },
                PersonaAssignment {
                    platform_id: "riot".into(),
                    account_id: "riot-2".into(),
                },
            ]),
            ..Default::default()
        },
    );
    frame(&mut app, &ctx);
    app.apply_personas(&ctx, PersonasEvent::Switch(id.into()));
    assert!(pump_until(&mut app, &ctx, |a| a.confirm_mount.is_some()));
    app.apply_confirm_dialog(&ctx, app.confirm_mount.unwrap(), DialogEvent::Confirm);
    assert!(pump_until(&mut app, &ctx, |a| !a
        .booted()
        .unwrap()
        .personas
        .switching()
        && a.personas
            .panel
            .as_ref()
            .is_some_and(|p| !p.accounts_loading)));
    let status = |app: &AppModel, platform: &str| {
        let controller = &app.booted().unwrap().personas;
        let target = controller.personas().iter().find(|p| p.id == id).unwrap();
        controller.status(
            id,
            target
                .assignments
                .iter()
                .find(|a| a.platform_id == platform)
                .unwrap(),
        )
    };
    assert_eq!(status(&app, "steam"), Some(PersonaStep::Missing));
    assert_eq!(status(&app, "riot"), Some(PersonaStep::Done));
    app.booted.as_mut().unwrap().nav.show_personas = false;
    frame(&mut app, &ctx);
    app.booted.as_mut().unwrap().nav.show_personas = true;
    assert!(pump_until(&mut app, &ctx, |a| a
        .personas
        .panel
        .as_ref()
        .is_some_and(|p| !p.accounts_loading)));
    let resume = || PersonasEvent::Resume(id.into(), "steam".into());
    app.apply_personas(&ctx, resume());
    let wizard = app
        .personas
        .panel
        .as_mut()
        .unwrap()
        .editing
        .as_mut()
        .unwrap();
    assert_eq!(wizard.picking.as_deref(), Some("steam"));
    wizard.pick_account("steam", STEAM_OTHER);
    app.apply_personas(&ctx, PersonasEvent::Save);
    assert_eq!(status(&app, "steam"), Some(PersonaStep::Unattempted));
    app.apply_personas(&ctx, resume());
    assert!(pump_until(&mut app, &ctx, |a| a.confirm_mount.is_some()));
    assert_eq!(
        app.dialogs
            .confirm_dialog()
            .unwrap()
            .message
            .param("platforms"),
        Some(&"Steam".into())
    );
    app.apply_confirm_dialog(&ctx, app.confirm_mount.unwrap(), DialogEvent::Confirm);
    assert!(pump_until(&mut app, &ctx, |a| !a
        .booted()
        .unwrap()
        .personas
        .switching()));
    assert_eq!(status(&app, "steam"), Some(PersonaStep::Done));
    assert_eq!(status(&app, "riot"), Some(PersonaStep::Done));
    assert_eq!(mock.seen("platform_switch_account"), 2);

    // A previous switch can leave the last login name in Steam's snapshot
    // even after the client exits. It is not proof of a running session.
    app.apply_personas(&ctx, PersonasEvent::Switch(id.into()));
    assert!(pump_until(&mut app, &ctx, |a| a
        .dialogs
        .confirm_dialog()
        .is_some()));
    assert!(app.dialogs.confirm_dialog().is_some_and(|d| d.message.param("platforms")
        .is_some_and(|p| matches!(p, accshift_app::i18n::TranslationValue::Str(names) if names.contains("Steam")))), "Steam was skipped on last-login evidence alone");
    assert_eq!(mock.seen("platform_switch_account"), 2);
}

#[test]
fn retry_keeps_roblox_reconnect_target() {
    use crate::ui::components::toast::ToastEvent;
    let ctx = Context::default();
    let (mut app, mock) = app_with(&ctx, json!({"enabledPlatforms":["steam","roblox"]}), "");
    settle(&mut app, &ctx);
    app.apply_one(&ctx, Action::TabChange("roblox".into()));
    settle(&mut app, &ctx);
    mock.fail("platform_begin_setup", Some("Quick Login failed"));
    app.apply_effects(
        &ctx,
        vec![accshift_app::actions::AppEffect::RobloxReconnect(
            "11".into(),
        )],
    );
    settle(&mut app, &ctx);
    let id = app
        .toasts()
        .toasts()
        .iter()
        .find(|t| t.action.is_some())
        .unwrap()
        .id;
    app.apply_one(&ctx, Action::TabChange("steam".into()));
    mock.fail("platform_begin_setup", None);
    mock.set_setup(Some(vec![json!({"state":"waiting_for_login", "accountId":"", "accountDisplayName":"CODE", "setupId":"mock","errorMessage":""})]));
    app.apply_one(&ctx, Action::Toast(ToastEvent::Action(id)));
    assert!(pump_until(&mut app, &ctx, |a| a
        .booted()
        .unwrap()
        .accounts
        .add_flow
        .is_active()));
    let b = app.booted().unwrap();
    assert_eq!(b.nav.active_tab, "roblox");
    assert_eq!(
        b.accounts.add_flow.flow().unwrap().reconnect_id.as_deref(),
        Some("11")
    );
}

#[test]
fn setup_start_survives_early_tab_change() {
    let ctx = Context::default();
    let (mut app, mock) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    app.apply_one(&ctx, Action::TabChange("riot".into()));
    settle(&mut app, &ctx);
    mock.set_setup(Some(vec![json!({"state":"waiting_for_login", "accountId":"", "accountDisplayName":"", "setupId":"mock", "errorMessage":""})]));
    app.apply_one(&ctx, Action::AddAccount);
    app.apply_one(&ctx, Action::TabChange("steam".into()));
    app.apply_one(&ctx, Action::AddAccount);
    settle(&mut app, &ctx);
    let b = app.booted().unwrap();
    assert_eq!(b.nav.active_tab, "steam");
    assert_eq!(
        b.accounts.add_flow.flow().map(|f| f.platform_id.as_str()),
        Some("riot")
    );
    assert_eq!(mock.seen("platform_begin_setup"), 1);
}

#[test]
fn pending_switch_blocks_a_second_account_on_another_tab() {
    let ctx = Context::default();
    let (mut app, mock) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    let mut held = super::held::HeldCommands::new(&mock);
    held.hold("platform_switch_account");
    let start = app.switch_loaded_account(&ctx, STEAM_OTHER);
    assert_eq!(start, SwitchStart::Started);
    app.apply_one(&ctx, Action::TabChange("riot".into()));
    let account = accshift_app::platforms::PlatformAccount {
        id: "riot-2".into(),
        username: "other".into(),
        display_name: "Other".into(),
        last_login_at_sec: None,
        previous_session: false,
    };
    assert!(!app.switch_account(&account));
    held.release("platform_switch_account");
    settle(&mut app, &ctx);
    assert_eq!(mock.seen("platform_switch_account"), 1);
}

/// Marked expired by the dev scenario's Riot sessions.
const RIOT_EXPIRED: &str = "riot-5";

/// The dev scenario on the Riot tab, with a Steam account bound to a key.
fn app_on_riot(ctx: &Context) -> (AppModel, Arc<MockBackend>) {
    let (mut app, mock) = app_with(ctx, bound(json!({})), "");
    settle(&mut app, ctx);
    app.apply_one(ctx, Action::TabChange("riot".into()));
    settle(&mut app, ctx);
    (app, mock)
}

/// Clicks Reconnect in the menu of the expired Riot profile.
fn click_reconnect(app: &mut AppModel, ctx: &Context) {
    use accshift_app::actions::dialogs::{AppMenuCommand, DialogContext};
    use accshift_app::menu::MenuActionBody;
    use accshift_app::platforms::adapter::MenuContext;
    let b = app.booted.as_mut().unwrap();
    let adapter = b.accounts.registry.adapter("riot").unwrap();
    let accounts = b.accounts.loading.loader.accounts();
    let account = accounts.iter().find(|a| a.id == RIOT_EXPIRED).unwrap();
    let menu = adapter.context_menu_actions(
        account,
        &MenuContext {
            current_account_id: None,
            stores: &b.stores,
            input_dialog: true,
        },
    );
    assert_eq!(menu[0].id, format!("session.reconnect.{RIOT_EXPIRED}"));
    let MenuActionBody::Item {
        command: Some(command),
        ..
    } = &menu[0].body
    else {
        panic!("Reconnect has no command")
    };
    let effects = app.dialogs.activate(
        &AppMenuCommand::Platform(command.clone()),
        &mut DialogContext {
            stores: &mut b.stores,
            active_tab: "riot",
            current_folder_id: None,
        },
    );
    app.apply_effects(ctx, effects);
}

/// The ids of the cards that show a switch in progress.
fn busy_cards(app: &AppModel) -> Vec<String> {
    let items = app.booted().unwrap().accounts.view.items();
    items
        .iter()
        .filter_map(|item| match item {
            accshift_app::display::DisplayItem::Account(card) if card.switching => {
                Some(card.account.id.clone())
            }
            _ => None,
        })
        .collect()
}

fn toast_keys(app: &AppModel) -> Vec<String> {
    let toasts = app.toasts().toasts().iter();
    toasts
        .filter_map(|toast| toast.text.key_str().map(str::to_string))
        .collect()
}

#[test]
fn reconnecting_riot_asks_to_sign_in_once_the_client_is_open() {
    // It closes the client and changes the profile in place, like a switch.
    let ctx = Context::default();
    let (mut app, mock) = app_on_riot(&ctx);
    let mut held = super::held::HeldCommands::new(&mock);
    held.hold("riot_open_client");
    click_reconnect(&mut app, &ctx);
    frame(&mut app, &ctx);
    assert!(app.menu_switch.is_some(), "another switch could start");
    assert!(
        app.dialogs.confirm_dialog().is_none(),
        "the dialog asks to sign in before the client is open"
    );
    assert_eq!(busy_cards(&app), [RIOT_EXPIRED]);

    held.release("riot_open_client");
    assert!(pump_until(&mut app, &ctx, |a| a.menu_switch.is_none()));
    settle(&mut app, &ctx);
    assert_eq!(
        app.dialogs.confirm_dialog().map(|dialog| &dialog.title),
        Some(&Text::key("session.reconnectAction"))
    );
    assert!(busy_cards(&app).is_empty());
    assert!(toast_keys(&app).is_empty());
    let b = app.booted().unwrap();
    assert_eq!(
        b.accounts.loading.loader.current_account_id(),
        Some(RIOT_EXPIRED)
    );
}

#[test]
fn an_update_waits_for_a_riot_reconnect() {
    let ctx = Context::default();
    let (mut app, mock) = app_on_riot(&ctx);
    app.updates = crate::app::updates::Updates::on_for_test("the updater is offline");
    app.updates.ready_for_test();
    let mut held = super::held::HeldCommands::new(&mock);
    held.hold("riot_open_client");
    click_reconnect(&mut app, &ctx);
    app.apply(&ctx, vec![Action::ApplyUpdate]);
    assert!(
        app.updates.ready(),
        "the update started in the middle of the reconnect"
    );

    held.release("riot_open_client");
    assert!(pump_until(&mut app, &ctx, |a| a.menu_switch.is_none()));
    settle(&mut app, &ctx);
    app.dialogs.close_confirm_dialog();
    app.apply(&ctx, vec![Action::ApplyUpdate]);
    assert!(!app.updates.ready(), "the update never started");
}

#[test]
fn a_refused_riot_reconnect_shows_its_toast_and_no_dialog() {
    let ctx = Context::default();
    for (error, toast) in [
        (
            "League of Legends is in champion select: finish or leave champion select before reconnecting a Riot account.",
            Some("riot.leagueInChampSelect"),
        ),
        ("Could not close Riot Client", None),
    ] {
        let (mut app, mock) = app_on_riot(&ctx);
        mock.fail("riot_open_client", Some(error));
        click_reconnect(&mut app, &ctx);
        assert!(pump_until(&mut app, &ctx, |a| a.menu_switch.is_none()));
        settle(&mut app, &ctx);
        assert!(app.dialogs.confirm_dialog().is_none(), "{error}");
        match toast {
            Some(key) => assert_eq!(toast_keys(&app), [key]),
            None => assert_eq!(app.toasts().toasts().len(), 1, "{error}"),
        }
    }
}

#[test]
fn a_riot_reconnect_during_another_switch_says_who_is_busy() {
    let ctx = Context::default();
    for owner in ["card", "menu", "persona"] {
        let personas = json!({
            "personas": [{"personaId": "persona-main", "keys": "Ctrl+Alt+2"}]
        });
        let (mut app, mock) = app_with(&ctx, bound(personas), "");
        settle(&mut app, &ctx);
        let mut held = super::held::HeldCommands::new(&mock);
        held.hold("platform_switch_account");
        if owner == "persona" {
            let id = id_of(&app, "Ctrl+Alt+2");
            app.hotkey(&ctx, id);
            assert!(pump_until(&mut app, &ctx, |a| a
                .dialogs
                .pending_confirm()
                .is_some()));
            let ticket = app.dialogs.pending_confirm().unwrap();
            app.settle_persona_confirm(ticket, true);
            app.dialogs.close_confirm_dialog();
            assert!(app.booted().unwrap().personas.switching());
        } else if owner == "menu" {
            use accshift_app::{actions::AppEffect, menu::PlatformTask};
            let task = PlatformTask::SteamOpenClient {
                username: "other".into(),
                steam_id: STEAM_OTHER.into(),
                force_restart: true,
            };
            app.apply_effects(&ctx, vec![AppEffect::RunPlatformTask(task)]);
        } else {
            let start = app.switch_loaded_account(&ctx, STEAM_OTHER);
            assert_eq!(start, SwitchStart::Started);
        }
        app.apply_one(&ctx, Action::TabChange("riot".into()));
        assert!(pump_until(&mut app, &ctx, |a| {
            let loader = &a.booted().unwrap().accounts.loading.loader;
            loader.accounts().iter().any(|a| a.id == RIOT_EXPIRED)
        }));
        click_reconnect(&mut app, &ctx);
        frame(&mut app, &ctx);

        let busy = Text::with("personas.switchBusy", [("platform", "Steam")]);
        let toasts: Vec<_> = app.toasts().toasts().iter().map(|t| &t.text).collect();
        assert_eq!(toasts, [&busy], "{owner}");
        assert!(app.dialogs.confirm_dialog().is_none(), "{owner}");
        assert_eq!(mock.seen("riot_open_client"), 0, "{owner}");
        assert!(busy_cards(&app).is_empty(), "{owner}");
    }
}

#[test]
fn persona_shortcut_refuses_a_busy_menu_switch() {
    check_busy_persona_shortcut(false, true);
    check_busy_persona_shortcut(true, true);
}

#[test]
fn restoring_a_session_counts_as_a_switch() {
    use accshift_app::{actions::AppEffect, menu::PlatformTask};
    let ctx = Context::default();
    let (mut app, mock) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    app.apply_one(&ctx, Action::TabChange("riot".into()));
    let command = "platform_restore_previous_session";
    let mut held = super::held::HeldCommands::new(&mock);
    held.hold(command);
    let restore = |signed_in| {
        vec![AppEffect::RunPlatformTask(
            PlatformTask::RestorePreviousSession {
                account_id: "riot-1".into(),
                display_name: "main".into(),
                signed_in,
            },
        )]
    };
    // Signed in or not: the account may be the next one switched to.
    for (runs, signed_in) in [(1, true), (2, false)] {
        app.apply_effects(&ctx, restore(signed_in));
        assert_eq!(
            app.menu_switch.as_ref().map(|s| s.platform.as_str()),
            Some("riot")
        );
        // A second one waits for nothing: it is refused while the first runs.
        app.apply_effects(&ctx, restore(signed_in));
        app.apply_effects(&ctx, restore(!signed_in));
        held.release(command);
        assert!(pump_until(&mut app, &ctx, |a| a.menu_switch.is_none()));
        settle(&mut app, &ctx);
        assert_eq!(mock.seen(command), runs);
        held.hold(command);
    }
}

#[test]
fn persona_shortcut_refuses_a_busy_account_at_request() {
    check_busy_persona_shortcut(false, false);
}

#[test]
fn persona_shortcut_refuses_a_busy_account_at_confirmation() {
    check_busy_persona_shortcut(true, false);
}

fn check_busy_persona_shortcut(confirm_first: bool, menu: bool) {
    let ctx = Context::default();
    let (mut app, mock) = app_with(
        &ctx,
        bound(json!({
            "accounts": [{"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"}],
            "personas": [{"personaId": "persona-main", "keys": "Ctrl+Alt+2"}]
        })),
        "",
    );
    settle(&mut app, &ctx);
    let persona = id_of(&app, "Ctrl+Alt+2");
    let account = id_of(&app, "Ctrl+Alt+1");
    if confirm_first {
        app.hotkey(&ctx, persona);
        assert!(pump_until(&mut app, &ctx, |app| app
            .dialogs
            .pending_confirm()
            .is_some()));
    }
    let mut held = super::held::HeldCommands::new(&mock);
    let command = "platform_switch_account";
    let before = mock.seen(command);
    held.hold(command);
    if menu {
        use accshift_app::{actions::AppEffect, menu::PlatformTask};
        app.apply_effects(
            &ctx,
            vec![AppEffect::RunPlatformTask(PlatformTask::SteamOpenClient {
                username: "other".into(),
                steam_id: STEAM_OTHER.into(),
                force_restart: true,
            })],
        );
        assert!(app.menu_switch.is_some());
    } else {
        app.hotkey(&ctx, account);
        app.tick_shortcuts(&ctx);
        app.tick_deep_links(&ctx);
        assert!(app.booted().unwrap().accounts.loading.loader.switching());
    }
    if confirm_first {
        let ticket = app.dialogs.pending_confirm().unwrap();
        app.settle_persona_confirm(ticket, true);
        assert!(!app.booted().unwrap().personas.switching());
        app.dialogs.close_confirm_dialog();
    } else {
        app.apply_one(&ctx, Action::TabChange("riot".into()));
        app.hotkey(&ctx, persona);
        app.tick_shortcuts(&ctx);
        assert!(app.dialogs.pending_confirm().is_none());
    }
    assert!(app
        .toasts()
        .toasts()
        .iter()
        .any(|t| t.text.key_str() == Some("personas.switchBusy")
            && t.text.param("platform") == Some(&"Steam".into())));
    held.release(command);
    assert!(pump_until(&mut app, &ctx, |a| a.menu_switch.is_none()));
    settle(&mut app, &ctx);
    assert_eq!(mock.seen(command), before + 1);
    assert!(!app.booted().unwrap().personas.switching());
    assert!(app.dialogs.pending_confirm().is_none());
}

#[test]
fn a_persona_shortcut_takes_the_persona_click_path() {
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(json!({ "personas": [{"personaId": "persona-main", "keys": "Ctrl+Alt+2"}] })),
        "",
    );
    settle(&mut app, &ctx);
    let id = id_of(&app, "Ctrl+Alt+2");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Reveal);
    assert!(pump_until(&mut app, &ctx, |app| app
        .dialogs
        .confirm_dialog()
        .is_some()));
    assert!(!app.booted().unwrap().personas.switching());
}

/// A missing persona is dropped. A missing account keeps its saved binding
/// and its portal ID, and is absent from the UI.
#[test]
fn stale_bindings_are_set_aside_once_their_lists_load() {
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(json!({
            "accounts": [
                {"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"},
                {"platformId": "steam", "accountId": "gone", "keys": "Ctrl+Alt+3"},
            ],
            "personas": [
                {"personaId": "persona-main", "keys": "Ctrl+Alt+2"},
                {"personaId": "persona-gone", "keys": "Ctrl+Alt+4"},
            ],
        })),
        "",
    );
    app.fake_registrar()
        .unwrap()
        .set_retains_held_shortcuts(true);
    settle(&mut app, &ctx);
    let saved = &app.booted().unwrap().stores.settings().global_shortcuts;
    assert_eq!(saved.accounts.len(), 2, "a loaded list never unsaves one");
    assert_eq!(saved.personas.len(), 1);
    assert_eq!(saved.personas[0].persona_id, "persona-main");
    let registered: Vec<Combo> = app
        .fake_registrar()
        .unwrap()
        .registered()
        .into_iter()
        .map(|(_, combo)| combo)
        .collect();
    assert!(registered.contains(&Combo::parse("Ctrl+Alt+1").unwrap()));
    // Still in the table the OS holds (KDE drops the custom trigger of a
    // shortcut a new batch leaves out), but it never fires.
    assert!(registered.contains(&Combo::parse("Ctrl+Alt+3").unwrap()));
    let held = id_of(&app, "Ctrl+Alt+3");
    assert_eq!(app.hotkey(&ctx, held), WindowOp::None);
    let view = app.shortcuts_view();
    assert!(!view.rows.iter().any(|row| matches!(
        &row.target,
        ShortcutTarget::Account { account_id, .. } if account_id == "gone"
    )));
}

/// From the moment a row listens, a delivered shortcut is the combination
/// being typed: refused, and one delivered just before is dropped.
#[test]
fn a_listening_row_refuses_delivered_shortcuts() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "openPalette": "Ctrl+Alt+K" })), "");
    settle(&mut app, &ctx);
    let id = id_of(&app, "Ctrl+Alt+K");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Reveal);
    app.open_shortcut_capture(ShortcutTarget::ToggleWindow);
    assert_eq!(app.hotkey(&ctx, id), WindowOp::None);
    frame(&mut app, &ctx);
    frame(&mut app, &ctx);
    assert!(app.palette.is_none());
    assert!(app.shortcuts.capture.is_some());
}

/// The PIN lock engaging while a row listens ends the capture before the
/// row reads a key: the digits go to the PIN field.
#[test]
fn a_pin_lock_ends_the_capture_before_it_reads_a_key() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    frame(&mut app, &ctx);
    assert!(app.shortcuts.capture.is_some());
    app.booted.as_mut().unwrap().secure.handle_backend_locked();
    frame_with(
        &mut app,
        &ctx,
        vec![
            key(egui::Key::Num1, Modifiers::NONE),
            Event::Text("1".into()),
        ],
    );
    assert!(app.shortcuts.capture.is_none());
    assert!(app.booted().unwrap().secure.is_pin_locked());
}

/// Windows, X11 and the portal bind the symbol the layout types, so the
/// capture keeps it: on AZERTY the key at the US Q position is A. macOS
/// binds positions and keeps the physical key.
#[test]
fn the_capture_keeps_the_typed_key_where_the_os_binds_symbols() {
    let ctrl_alt = Modifiers {
        ctrl: true,
        alt: true,
        command: true,
        ..Modifiers::NONE
    };
    let events = [Event::Key {
        key: egui::Key::A,
        physical_key: Some(egui::Key::Q),
        pressed: true,
        repeat: false,
        modifiers: ctrl_alt,
    }];
    let expected = if cfg!(target_os = "macos") {
        "Ctrl+Alt+Q"
    } else {
        "Ctrl+Alt+A"
    };
    assert_eq!(
        read_press(&events),
        Some(Press::Set(Combo::parse(expected).unwrap()))
    );
}

fn stroke(key: ComboKey, ctrl: bool, alt: bool, shift: bool, super_key: bool) -> Option<Stroke> {
    Some(Stroke::Key {
        key,
        ctrl,
        alt,
        shift,
        super_key,
    })
}

fn saved(app: &AppModel, target: &ShortcutTarget) -> Option<Combo> {
    app.booted()
        .unwrap()
        .stores
        .settings()
        .global_shortcuts
        .get(target)
}

/// In the window, each press keeps the modifiers held at that press: Super
/// released before the frame does not leave Super+K without its Super, and
/// the frame's egui keys (which lack Super) are not read.
#[test]
fn the_capture_takes_super_from_each_press() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    frame(&mut app, &ctx);
    app.shortcut_stroke(
        &ctx,
        stroke(ComboKey::Letter('K'), false, false, false, true),
    );
    frame_with(&mut app, &ctx, vec![key(egui::Key::K, Modifiers::NONE)]);
    assert!(app.shortcuts.capture.is_none());
    assert_eq!(
        saved(&app, &ShortcutTarget::OpenPalette),
        Combo::parse("Super+K")
    );
    app.open_shortcut_capture(ShortcutTarget::ToggleWindow);
    frame(&mut app, &ctx);
    app.shortcut_stroke(
        &ctx,
        stroke(ComboKey::Letter('K'), true, false, false, true),
    );
    frame(&mut app, &ctx);
    assert_eq!(
        saved(&app, &ShortcutTarget::ToggleWindow),
        Combo::parse("Ctrl+Super+K")
    );
}

/// egui-winit turns Ctrl+C into a copy and Shift+/ into a question mark:
/// the window's presses keep both keys, and the frame's rewritten events
/// reach neither the capture nor the app.
#[test]
fn the_capture_keeps_the_keys_egui_rewrites() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    let ctrl_shift = Modifiers {
        ctrl: true,
        shift: true,
        command: true,
        ..Modifiers::NONE
    };
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    frame(&mut app, &ctx);
    app.shortcut_stroke(&ctx, stroke(ComboKey::Slash, true, false, true, false));
    frame_with(
        &mut app,
        &ctx,
        vec![key(egui::Key::Questionmark, ctrl_shift)],
    );
    assert_eq!(
        saved(&app, &ShortcutTarget::OpenPalette),
        Combo::new(true, false, true, false, ComboKey::Slash)
    );
    app.open_shortcut_capture(ShortcutTarget::ToggleWindow);
    frame(&mut app, &ctx);
    app.shortcut_stroke(
        &ctx,
        stroke(ComboKey::Letter('C'), true, false, false, false),
    );
    frame_with(&mut app, &ctx, vec![Event::Copy]);
    assert_eq!(
        saved(&app, &ShortcutTarget::ToggleWindow),
        Combo::parse("Ctrl+C")
    );
}

/// A refused press then a usable one before the frame: the usable one is
/// saved, Escape among them cancels, a key no shortcut uses is skipped.
#[test]
fn the_capture_reads_every_press_of_a_frame_in_order() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    frame(&mut app, &ctx);
    app.shortcut_stroke(&ctx, None);
    app.shortcut_stroke(
        &ctx,
        stroke(ComboKey::Letter('K'), false, false, false, false),
    );
    app.shortcut_stroke(
        &ctx,
        stroke(ComboKey::Letter('K'), true, true, false, false),
    );
    frame(&mut app, &ctx);
    assert_eq!(
        saved(&app, &ShortcutTarget::OpenPalette),
        Combo::parse("Ctrl+Alt+K")
    );
    app.open_shortcut_capture(ShortcutTarget::ToggleWindow);
    frame(&mut app, &ctx);
    app.shortcut_stroke(&ctx, Some(Stroke::Escape));
    app.shortcut_stroke(
        &ctx,
        stroke(ComboKey::Letter('J'), true, true, false, false),
    );
    frame(&mut app, &ctx);
    assert!(app.shortcuts.capture.is_none());
    assert_eq!(saved(&app, &ShortcutTarget::ToggleWindow), None);
}

/// KDE hands no activation token: the toggle leaves a window in front where
/// it is, since minimized it could not come back.
#[test]
fn the_toggle_keeps_a_wayland_window_it_could_not_bring_back() {
    assert_eq!(toggle_plan(false, true, false), TogglePlan::Reveal);
    assert_eq!(toggle_plan(true, true, false), TogglePlan::Keep);
    assert_eq!(
        toggle_plan(true, true, true),
        TogglePlan::Away { can_hide: false }
    );
    assert_eq!(
        toggle_plan(true, false, false),
        TogglePlan::Away { can_hide: true }
    );
}

/// Once a press came without the means to bring the window, the two rows
/// that bring it say so; an account row, whose switch needs no window,
/// does not.
#[test]
fn the_rows_that_bring_the_window_say_when_the_system_forbids_it() {
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(json!({
            "openPalette": "Ctrl+Alt+K",
            "toggleWindow": "Ctrl+Alt+H",
            "accounts": [{"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"}],
        })),
        "",
    );
    settle(&mut app, &ctx);
    let no_raise = |app: &AppModel| -> Vec<bool> {
        app.shortcuts_view()
            .rows
            .iter()
            .map(|r| r.no_raise)
            .collect()
    };
    assert_eq!(no_raise(&app), vec![false, false, false]);
    app.hotkey_cannot_raise(&ctx);
    assert_eq!(no_raise(&app), vec![true, true, false]);
}

/// KDE keeps the trigger it holds for a shortcut id and ignores a new
/// preferred one: the row names that trigger and opens the system's
/// settings, where the user changes it.
#[test]
fn a_trigger_the_portal_keeps_opens_the_system_settings() {
    use accshift_app::shortcuts::Outcome;
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "openPalette": "Ctrl+Alt+K" })), "");
    settle(&mut app, &ctx);
    app.fake_registrar().unwrap().answer(
        Combo::parse("Ctrl+Alt+K").unwrap(),
        Outcome::Active(Some("Meta+K".into())),
    );
    app.hotkeys_changed(&ctx);
    let row = |app: &AppModel| {
        app.shortcuts_view()
            .rows
            .into_iter()
            .find(|r| r.target == ShortcutTarget::OpenPalette)
            .unwrap()
    };
    assert!(!row(&app).configurable, "a layer that cannot open them");
    app.fake_registrar().unwrap().set_configurable(true);
    assert!(row(&app).configurable);
    app.apply_settings(&ctx, SettingsAction::ShortcutConfigure);
    assert_eq!(app.fake_registrar().unwrap().configured(), 1);
}

#[test]
fn a_refused_portal_shortcut_can_open_the_system_settings() {
    use accshift_app::shortcuts::RowStatus;
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(json!({ "openPalette": "Ctrl+Alt+K" })),
        "Ctrl+Alt+K=",
    );
    settle(&mut app, &ctx);
    let row = app
        .shortcuts_view()
        .rows
        .into_iter()
        .find(|r| r.target == ShortcutTarget::OpenPalette)
        .unwrap();
    assert_eq!(row.status, Some(RowStatus::Failed));
    assert!(row.can_configure());
    app.apply_settings(&ctx, SettingsAction::ShortcutConfigure);
    assert_eq!(app.fake_registrar().unwrap().configured(), 1);
}

#[test]
fn a_listening_row_saves_the_pressed_combination_and_escape_cancels() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, json!({}), "");
    settle(&mut app, &ctx);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    frame(&mut app, &ctx);
    assert!(app.shortcuts.capture.is_some());
    // A plain letter is refused and keeps listening.
    frame_with(&mut app, &ctx, vec![key(egui::Key::K, Modifiers::NONE)]);
    assert!(app.shortcuts.capture.as_ref().is_some_and(|c| c.unusable));
    let mods = Modifiers {
        ctrl: true,
        alt: true,
        command: true,
        ..Modifiers::NONE
    };
    frame_with(&mut app, &ctx, vec![key(egui::Key::K, mods)]);
    assert!(app.shortcuts.capture.is_none());
    let saved = &app.booted().unwrap().stores.settings().global_shortcuts;
    assert_eq!(saved.open_palette, "Ctrl+Alt+K");
    frame(&mut app, &ctx);
    assert!(id_of(&app, "Ctrl+Alt+K") > 0);

    app.listen_shortcut(ShortcutTarget::ToggleWindow);
    frame_with(
        &mut app,
        &ctx,
        vec![key(egui::Key::Escape, Modifiers::NONE)],
    );
    assert!(app.shortcuts.capture.is_none());
    assert!(
        app.settings_panel.is_some(),
        "Escape stops the capture, not the settings"
    );
    let saved = &app.booted().unwrap().stores.settings().global_shortcuts;
    assert!(saved.toggle_window.is_empty());
}

#[test]
fn a_combination_another_app_holds_shows_taken() {
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(json!({ "openPalette": "Ctrl+Alt+K", "toggleWindow": "Ctrl+Alt+H" })),
        "Ctrl+Alt+K",
    );
    settle(&mut app, &ctx);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    app.shortcuts.capture = None;
    frame(&mut app, &ctx);
    let view = app.shortcuts_view();
    let status = |target: ShortcutTarget| {
        view.rows
            .iter()
            .find(|r| r.target == target)
            .and_then(|r| r.status.clone())
    };
    use accshift_app::shortcuts::RowStatus;
    assert_eq!(status(ShortcutTarget::OpenPalette), Some(RowStatus::Taken));
    assert_eq!(
        status(ShortcutTarget::ToggleWindow),
        Some(RowStatus::Active)
    );
}

/// A layer that confirms later (the Wayland portal): the row waits and the
/// press does nothing until it answers; once it binds another trigger, the
/// row names it and the press runs.
#[test]
fn a_binding_fires_and_shows_active_only_once_the_portal_bound_it() {
    use accshift_app::shortcuts::{Outcome, RowStatus};
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "openPalette": "Ctrl+Alt+K" })), "");
    let combo = Combo::parse("Ctrl+Alt+K").unwrap();
    app.fake_registrar()
        .unwrap()
        .answer(combo, Outcome::Pending);
    settle(&mut app, &ctx);
    app.open_shortcut_capture(ShortcutTarget::OpenPalette);
    app.shortcuts.capture = None;
    frame(&mut app, &ctx);
    let row = |app: &AppModel| {
        app.shortcuts_view()
            .rows
            .into_iter()
            .find(|r| r.target == ShortcutTarget::OpenPalette)
            .unwrap()
    };
    assert_eq!(row(&app).status, Some(RowStatus::Pending));
    let id = id_of(&app, "Ctrl+Alt+K");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::None);
    frame(&mut app, &ctx);
    assert!(app.palette.is_none());
    app.fake_registrar()
        .unwrap()
        .answer(combo, Outcome::Active(Some("Meta+K".into())));
    app.hotkeys_changed(&ctx);
    assert_eq!(row(&app).status, Some(RowStatus::Active));
    assert_eq!(row(&app).trigger.as_deref(), Some("Meta+K"));
    // The same combination in the portal's own words is no news.
    app.fake_registrar()
        .unwrap()
        .answer(combo, Outcome::Active(Some("CTRL+ALT+k".into())));
    assert_eq!(row(&app).trigger, None);
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Reveal);
    frame(&mut app, &ctx);
    assert!(app.palette.is_some());
}

/// Regression: with no global shortcuts in the session (a Wayland session
/// without the portal) the combination boxes were disabled but the add
/// picker still offered every account and started listening.
#[test]
fn a_session_without_shortcuts_offers_nothing_to_add() {
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "openPalette": "Ctrl+Alt+K" })), "*");
    settle(&mut app, &ctx);
    let view = app.shortcuts_view();
    assert!(!view.available);
    assert!(view.picker.is_empty(), "picker offered {:?}", view.picker);
    // The card menu's entry asks the same thing: nothing listens.
    app.listen_shortcut(ShortcutTarget::Persona {
        persona_id: "persona-main".into(),
    });
    assert!(app.shortcuts.capture.is_none());
}

/// Regression: the card menu's "Set global shortcut" listened in a session
/// without global shortcuts, before the service was built or after.
#[test]
fn the_card_menu_does_not_listen_in_a_session_without_shortcuts() {
    use accshift_app::actions::AppEffect;
    use accshift_app::shortcuts::account_menu_id;
    for settings in [bound(json!({ "openPalette": "Ctrl+Alt+K" })), json!({})] {
        let ctx = Context::default();
        let (mut app, _) = app_with(&ctx, settings.clone(), "*");
        settle(&mut app, &ctx);
        let built = app.shortcuts.service.is_some();
        app.apply_effects(
            &ctx,
            vec![AppEffect::CustomMenu(account_menu_id("steam", STEAM_OTHER))],
        );
        frame(&mut app, &ctx);
        frame(&mut app, &ctx);
        assert!(
            app.shortcuts.capture.is_none(),
            "service built before the menu: {built}"
        );
    }
}

/// A platform's list that loads empty holds no bound account: its shortcut
/// no longer runs. A failed read never lands here.
#[test]
fn an_empty_loaded_list_sets_its_bound_accounts_aside() {
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(
            json!({ "accounts": [{"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"}] }),
        ),
        "",
    );
    settle(&mut app, &ctx);
    let id = id_of(&app, "Ctrl+Alt+1");
    app.booted.as_mut().unwrap().accounts.landed = Some(("steam".into(), Vec::new()));
    frame(&mut app, &ctx);
    assert_eq!(app.hotkey(&ctx, id), WindowOp::None);
    let saved = &app.booted().unwrap().stores.settings().global_shortcuts;
    assert_eq!(saved.accounts.len(), 1, "set aside, still saved");
}

/// A forget started on one tab lands after the user moved to another tab
/// holding an account with the same id: that account keeps its binding
/// and its card.
#[test]
fn a_forget_that_lands_on_another_tab_keeps_that_tabs_binding() {
    use accshift_app::menu::{TaskEffect, TaskOutcome};
    let ctx = Context::default();
    let (mut app, _) = app_with(
        &ctx,
        bound(json!({ "accounts": [
            {"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"},
            {"platformId": "riot", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+2"},
        ] })),
        "",
    );
    settle(&mut app, &ctx);
    assert_eq!(app.booted().unwrap().nav.active_tab, "steam");
    let effect = TaskEffect::RemoveAccount {
        platform_id: "riot".into(),
        account_id: STEAM_OTHER.into(),
    };
    let job = app.jobs.run(move |_| TaskOutcome {
        effects: vec![effect],
    });
    app.task_jobs.push(job);
    assert!(pump_until(&mut app, &ctx, |a| a.task_jobs.is_empty()));
    let b = app.booted().unwrap();
    let saved = &b.stores.settings().global_shortcuts;
    let platforms: Vec<&str> = saved
        .accounts
        .iter()
        .map(|a| a.platform_id.as_str())
        .collect();
    assert_eq!(platforms, ["steam"], "the forgotten one is riot's");
    assert!(b
        .accounts
        .loading
        .loader
        .accounts()
        .iter()
        .any(|a| a.id == STEAM_OTHER));
}

/// A press delivered just before a refresh found its account missing is
/// dropped with it, not walked to a switch.
#[test]
fn a_queued_press_whose_account_went_missing_does_not_run() {
    let ctx = Context::default();
    let (mut app, mock) = app_with(
        &ctx,
        bound(
            json!({ "accounts": [{"platformId": "steam", "accountId": STEAM_OTHER, "keys": "Ctrl+Alt+1"}] }),
        ),
        "",
    );
    settle(&mut app, &ctx);
    let before = mock.seen("platform_switch_account");
    let id = id_of(&app, "Ctrl+Alt+1");
    assert_eq!(app.hotkey(&ctx, id), WindowOp::Reveal);
    app.booted.as_mut().unwrap().accounts.landed =
        Some(("steam".into(), vec![STEAM_EXPIRED.to_string()]));
    for _ in 0..30 {
        frame(&mut app, &ctx);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(mock.seen("platform_switch_account"), before);
    assert!(!app.deep_links.controller.is_busy());
}

/// The card menu opens the tab at its top and the new row listens under
/// every saved one: the tab scrolls to it.
#[test]
fn the_capture_scrolls_the_tab_to_the_listening_row() {
    let accounts: Vec<Value> = ('A'..='T')
        .map(|letter| {
            json!({
                "platformId": "roblox",
                "accountId": format!("roblox-{letter}"),
                "keys": format!("Ctrl+Alt+{letter}"),
            })
        })
        .collect();
    let ctx = Context::default();
    let (mut app, _) = app_with(&ctx, bound(json!({ "accounts": accounts })), "");
    settle(&mut app, &ctx);
    let target = ShortcutTarget::Persona {
        persona_id: "persona-main".into(),
    };
    app.open_shortcut_capture(target.clone());
    for _ in 0..4 {
        frame(&mut app, &ctx);
    }
    let rows = app.shortcuts_view().rows;
    assert_eq!(rows.len(), 23, "the bound rows show");
    assert!(rows
        .last()
        .is_some_and(|r| r.target == target && r.listening));
    let scroll = app.settings_panel.as_ref().unwrap().scroll;
    assert!(scroll > 0.0, "the listening row stayed below the fold");
}
