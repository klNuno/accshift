use super::*;
use accshift_app::actions::palette::{CommandPalette, PaletteAction, PaletteCommand, PaletteRow};
use accshift_app::display::AccountField;
use serde_json::json;

pub(super) fn fixture(ctx: &Context) -> AppModel {
    let mut data: Value =
        serde_json::from_str(include_str!("../../../parity/data/dev.json")).unwrap();
    data["spec"]["switchDelayMs"] = json!(0);
    let commands = &mut data["commands"];
    let snapshot = &mut commands["get_boot_payload"][0]["result"]["storageSnapshot"];
    let stores = &mut snapshot["stores"];
    stores["client.settings"]["enabledPlatforms"] = json!(["steam", "roblox"]);
    stores["client.settings"]["personasEnabled"] = json!(true);
    stores["client.settings"]["animations"] = json!("off");
    stores["client.personas"] = json!([{
        "id": "duo", "name": "Duo nights", "color": "",
        "assignments": [{"platformId": "steam", "accountId": "76561198100000002"}]
    }]);
    let snapshot = snapshot.clone();
    commands["load_client_storage_snapshot"][0]["result"] = snapshot;
    commands["platform_get_accounts"][2]["result"] = json!([
        {"userId":"12345", "username":"hiddenstar", "displayName":"main"}
    ]);
    commands["platform_get_startup_snapshot"][2]["result"]["accounts"] =
        commands["platform_get_accounts"][2]["result"].clone();
    let mock = Arc::new(MockBackend::from_json(&data.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock), Clock::wall());
    app.wait_boot(ctx).unwrap();
    settle(&mut app, ctx);
    app
}

pub(super) fn frame(app: &mut AppModel, ctx: &Context) {
    frame_with(app, ctx, vec![]);
}

pub(super) fn frame_with(app: &mut AppModel, ctx: &Context, events: Vec<egui::Event>) {
    let input = egui::RawInput {
        events,
        focused: true,
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(860.0, 480.0),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.frame(ui));
    output.textures_delta.clear();
}

pub(super) fn settle(app: &mut AppModel, ctx: &Context) {
    pump::until(app, ctx, frame, |app| {
        app.booted().unwrap().accounts.settled()
    });
}

pub(super) fn results(app: &AppModel, query: &str) -> Vec<PaletteCommand> {
    let commands = app.palette_commands().commands;
    let mut palette = CommandPalette::new();
    palette.set_query(query);
    palette
        .flat_commands(&commands, Locale::En)
        .into_iter()
        .map(|index| commands[index].clone())
        .filter(|command| !matches!(command.action, PaletteAction::SearchPlatform(_)))
        .collect()
}

#[test]
fn palette_matches_an_accented_card_note_like_the_grid() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let b = app.booted.as_mut().unwrap();
    let account = &b.accounts.loading.loader.accounts()[0];
    let note = "Préparation du tournoi";
    b.stores.set_account_card_note(&account.id, note);
    assert!(accshift_app::display::matches_search(
        account,
        "preparation",
        note
    ));
    let matches = results(&app, "preparation");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].title.resolve(Locale::En), "main");
    let mut model = CommandPalette::new();
    model.set_query("preparation");
    let rows = model.rows(&matches, Locale::Fr);
    let PaletteRow::Command { reason, .. } = rows[1] else {
        panic!("missing account")
    };
    assert_eq!(reason, Some(AccountField::Note));
    assert_eq!(
        matches[0].detail(Locale::Fr, reason).as_deref(),
        Some("Steam · Note · Changer")
    );
    assert!(!matches[0].keywords.iter().any(|s| s.contains(note)));
    app.apply_one(&ctx, Action::SearchChanged("preparation".into()));
    settle(&mut app, &ctx);
    assert_eq!(app.booted().unwrap().accounts.lists.account_items.len(), 1);
    let b = app.booted.as_mut().unwrap();
    b.secure.handle_backend_locked();
    assert!(app.palette_commands().commands.is_empty());
    app.run_palette(&ctx, matches[0].action.clone(), "preparation");
    assert!(!app.booted().unwrap().accounts.loading.loader.switching());
}

#[test]
fn palette_finds_accounts_from_previously_visited_tabs() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    app.apply_one(&ctx, Action::TabChange("roblox".into()));
    settle(&mut app, &ctx);
    assert_eq!(results(&app, "hiddenstar").len(), 1);
    app.apply_one(&ctx, Action::TabChange("steam".into()));
    settle(&mut app, &ctx);
    assert_eq!(results(&app, "hiddenstar").len(), 1);
    let names = results(&app, "main");
    assert_eq!(names[0].title.resolve(Locale::En), "main");
    assert_eq!(names[1].title.resolve(Locale::En), "main");
    assert_ne!(names[0].id, names[1].id);
    assert!(names[0].detail(Locale::En, None).unwrap().contains("Steam"));
    assert!(names[1]
        .detail(Locale::En, None)
        .unwrap()
        .contains("Roblox"));
    let target = results(&app, "hdnstr")[0].action.clone();
    app.run_palette(&ctx, target, "hdnstr");
    settle(&mut app, &ctx);
    let b = app.booted().unwrap();
    assert_eq!(b.nav.active_tab, "roblox");
    assert_eq!(b.accounts.loading.loader.current_account(), "12345");
}

#[test]
fn palette_finds_personas_and_nested_folders_from_the_grid() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let b = app.booted.as_mut().unwrap();
    let parent = b.stores.create_folder("Friends", None, "steam");
    let folder = b.stores.create_folder("Classés", Some(&parent.id), "steam");
    assert_eq!(
        (
            results(&app, "duo nights").len(),
            results(&app, "classes").len()
        ),
        (1, 1)
    );
    app.run_palette(&ctx, results(&app, "classes")[0].action.clone(), "classes");
    assert_eq!(
        app.booted()
            .unwrap()
            .accounts
            .navigation
            .current_folder_id(),
        Some(folder.id.as_str())
    );
    app.run_palette(
        &ctx,
        results(&app, "duo nights")[0].action.clone(),
        "duo nights",
    );
    pump::until(&mut app, &ctx, frame, |app| {
        app.dialogs.pending_confirm().is_some()
    });
    assert_eq!(
        app.mock.as_ref().unwrap().seen("platform_switch_account"),
        0
    );
}

#[test]
fn palette_opens_only_the_chosen_unloaded_platform_and_keeps_the_query() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    let before = mock.seen("platform_get_startup_snapshot");
    let commands = app.palette_commands().commands;
    let mut palette = CommandPalette::new();
    palette.set_query("hiddenstar");
    let target = palette.enter(&commands, Locale::En).unwrap();
    assert_eq!(target, PaletteAction::SearchPlatform("roblox".into()));
    assert_eq!(mock.seen("platform_get_startup_snapshot"), before);
    assert_eq!(mock.seen("platform_get_accounts"), 0);
    app.run_palette(&ctx, target, palette.query());
    settle(&mut app, &ctx);
    let b = app.booted().unwrap();
    assert_eq!(b.nav.active_tab, "roblox");
    assert_eq!(b.accounts.navigation.search_query(), "hiddenstar");
    assert_eq!(b.accounts.lists.visible_account_ids, ["12345"]);
    assert_eq!(mock.seen("platform_get_startup_snapshot"), before + 1);
    assert_eq!(mock.seen("platform_switch_account"), 0);
}

#[test]
fn palette_never_substitutes_a_namesake_for_a_removed_account() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mut stale = app.booted().unwrap().accounts.loading.loader.accounts()[0].clone();
    stale.id = "removed".into();
    stale.username = "removedlogin".into();
    // Both the stale entry and the live Roblox account are named "main".
    app.booted
        .as_mut()
        .unwrap()
        .accounts
        .palette_lists
        .remember("roblox", &[stale]);
    let target = results(&app, "removedlogin")[0].action.clone();
    app.run_palette(&ctx, target, "");
    settle(&mut app, &ctx);
    assert_eq!(
        app.mock.as_ref().unwrap().seen("platform_switch_account"),
        0
    );
    assert!(app
        .toasts()
        .toasts()
        .iter()
        .any(|t| t.text.key_str() == Some("toast.deepLinkAccountNotFound")));
}

#[test]
fn palette_rechecks_the_current_account_list_before_switching() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    let target = results(&app, "76561198100000002")[0].action.clone();
    assert!(mock.fail("platform_get_startup_snapshot", Some("list unavailable")));
    app.run_palette(&ctx, target, "");
    settle(&mut app, &ctx);
    assert_eq!(mock.seen("platform_switch_account"), 0);
}

#[test]
fn palette_and_grid_ignore_notes_during_streaming() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let b = app.booted.as_mut().unwrap();
    b.stores
        .set_account_card_note("76561198100000002", "tournoi");
    b.accounts.set_search("tournoi", Instant::now());
    settle(&mut app, &ctx);
    assert_eq!(
        app.booted().unwrap().accounts.lists.visible_account_ids,
        ["76561198100000002"]
    );
    assert_eq!(results(&app, "tournoi").len(), 1);
    app.mock.as_ref().unwrap().set_streaming(true);
    let b = app.booted.as_mut().unwrap();
    let mut settings = b.stores.settings().clone();
    settings.streamer_mode = accshift_app::settings::StreamerMode::Auto;
    b.stores.save_settings(&settings);
    b.streamer.stop();
    pump::until(&mut app, &ctx, frame, |app| {
        app.booted().unwrap().streamer.active()
    });
    assert!(app.palette_commands().commands.is_empty());
    assert!(app
        .booted()
        .unwrap()
        .accounts
        .lists
        .visible_account_ids
        .is_empty());
}

#[test]
fn palette_ctrl_k_and_enter_switch_by_note_without_losing_the_grid_filter() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let b = app.booted.as_mut().unwrap();
    b.stores
        .set_account_card_note("76561198100000002", "Finale régionale");
    b.accounts.set_search("mainacct", Instant::now());
    settle(&mut app, &ctx);
    let key = |key, modifiers| egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    };
    frame_with(
        &mut app,
        &ctx,
        vec![key(egui::Key::K, egui::Modifiers::CTRL)],
    );
    assert!(app.palette.is_some());
    frame_with(&mut app, &ctx, vec![egui::Event::Text("regionale".into())]);
    assert_eq!(app.palette().unwrap().1, "regionale");
    frame_with(
        &mut app,
        &ctx,
        vec![key(egui::Key::Enter, egui::Modifiers::NONE)],
    );
    settle(&mut app, &ctx);
    assert!(app.palette.is_none());
    let b = app.booted().unwrap();
    assert_eq!(
        b.accounts.loading.loader.current_account(),
        "76561198100000002"
    );
    assert_eq!(b.accounts.navigation.search_query(), "mainacct");
    assert_eq!(b.accounts.lists.visible_account_ids, ["76561198100000001"]);
}

#[test]
fn palette_uses_persona_lists_and_rejects_disabled_or_locked_targets() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    app.apply_one(&ctx, Action::OpenPersonas);
    pump::until(&mut app, &ctx, frame, |app| {
        app.personas
            .panel
            .as_ref()
            .is_some_and(|p| !p.accounts_loading)
    });
    let target = results(&app, "hiddenstar")[0].action.clone();
    assert!(matches!(target, PaletteAction::SwitchToAccount { .. }));
    let b = app.booted.as_mut().unwrap();
    let mut settings = b.stores.settings().clone();
    settings.enabled_platforms.retain(|p| p != "roblox");
    b.stores.save_settings(&settings);
    assert!(results(&app, "hiddenstar").is_empty());
    app.run_palette(&ctx, target.clone(), "");
    assert_eq!(app.booted().unwrap().nav.active_tab, "steam");
    settings.enabled_platforms.push("roblox".into());
    app.booted.as_mut().unwrap().stores.save_settings(&settings);
    app.run_palette(&ctx, target, "");
    let b = app.booted.as_mut().unwrap();
    assert_eq!(b.nav.active_tab, "roblox");
    assert!(b.accounts.loading.loader.loading());
    b.secure.handle_backend_locked();
    app.finish_palette_switch(&ctx);
    settle(&mut app, &ctx);
    assert_eq!(
        app.mock.as_ref().unwrap().seen("platform_switch_account"),
        0
    );
}

#[test]
fn palette_commands_on_the_grid_leave_settings_and_personas() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let switch = results(&app, "76561198100000002")[0].action.clone();
    for action in [
        switch,
        PaletteAction::AddAccount,
        PaletteAction::RefreshAccounts,
        PaletteAction::NewFolder,
        PaletteAction::ToggleViewMode,
        PaletteAction::ToggleBulkEdit,
    ] {
        for personas in [false, true] {
            let b = app.booted.as_mut().unwrap();
            b.nav.show_settings = !personas;
            b.nav.show_personas = personas;
            assert!(results(&app, "bulk edit")
                .iter()
                .any(|c| c.action == PaletteAction::ToggleBulkEdit));
            app.run_palette(&ctx, action.clone(), "");
            let nav = &app.booted().unwrap().nav;
            assert!(!nav.show_settings && !nav.show_personas, "{action:?}");
            assert_eq!(nav.active_tab, "steam");
            settle(&mut app, &ctx);
        }
    }
}

#[test]
fn palette_reads_the_lists_it_lacks_when_it_opens() {
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    assert!(results(&app, "hiddenstar").is_empty());
    assert_eq!(app.palette_commands().missing, ["Roblox"]);
    app.set_palette_open(&ctx, true);
    pump::until(&mut app, &ctx, frame, |app| {
        !results(app, "hiddenstar").is_empty()
    });
    assert!(app.palette_commands().missing.is_empty());
    app.set_palette_open(&ctx, false);
    app.set_palette_open(&ctx, true);
    frame(&mut app, &ctx);
    assert_eq!(mock.seen("platform_get_accounts"), 1);
    assert_eq!(app.booted().unwrap().nav.active_tab, "steam");
}

#[test]
fn palette_keeps_a_list_newer_than_its_own_read() {
    // Regression: a list the open palette had asked for landed over the one
    // another screen read meanwhile.
    let ctx = Context::default();
    let mut app = fixture(&ctx);
    let mock = app.mock.clone().unwrap();
    let mut held = held::HeldCommands::new(&mock);
    held.hold("platform_get_accounts");
    app.set_palette_open(&ctx, true);
    pump::until(&mut app, &ctx, frame, |_| {
        mock.waiting("platform_get_accounts") == 1
    });
    let mut newer = app.booted().unwrap().accounts.loading.loader.accounts()[0].clone();
    newer.id = "67890".into();
    newer.username = "newerlogin".into();
    let b = app.booted.as_mut().unwrap();
    b.accounts.palette_lists.remember("roblox", &[newer]);
    held.release("platform_get_accounts");
    pump::until(&mut app, &ctx, frame, |app| {
        !app.booted().unwrap().accounts.palette_lists.reading()
    });
    assert_eq!(
        (
            results(&app, "newerlogin").len(),
            results(&app, "hiddenstar").len()
        ),
        (1, 0),
        "OLD_LIST: the older read replaced the newer list"
    );
}

#[test]
fn palette_says_no_result_before_every_list_is_read() {
    let ctx = Context::default();
    let app = fixture(&ctx);
    let commands = app.palette_commands().commands;
    let mut palette = CommandPalette::new();
    palette.set_query("zzz");
    let rows = palette.rows(&commands, Locale::En);
    assert_eq!(rows[0], PaletteRow::NoResults);
    // The list that is not read yet can still be searched on its tab.
    assert_eq!(
        palette.enter(&commands, Locale::En),
        Some(PaletteAction::SearchPlatform("roblox".into()))
    );
    palette.set_query("76561198100000002");
    assert!(!palette
        .rows(&commands, Locale::En)
        .contains(&PaletteRow::NoResults));
}
