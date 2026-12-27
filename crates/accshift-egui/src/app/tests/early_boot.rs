//! The boot job `main` starts before the window exists
//! ([`super::super::early_boot`]): the model polls it as its own.

use super::super::early_boot;
use super::*;

fn mock() -> Arc<MockBackend> {
    let fixture = include_str!("../../../parity/data/empty.json");
    Arc::new(MockBackend::from_json(fixture, None).unwrap())
}

fn frame(app: &mut AppModel, ctx: &Context) {
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        ..egui::RawInput::default()
    };
    let mut output = ctx.run_ui(raw, |ui| app.frame(ui));
    output.textures_delta.clear();
    if let Some((_, mut overlay)) = app.take_overlay() {
        overlay.textures_delta.clear();
    }
}

#[test]
fn a_boot_read_before_the_model_lands_on_its_first_frame() {
    let ctx = Context::default();
    let mock = mock();
    let (early, task) = early_boot();
    task.run(mock.as_ref());
    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    frame(&mut app, &ctx);
    assert!(app.booted().is_some());
    assert!(app.boot_error().is_none());
}

#[test]
fn a_boot_read_after_the_model_exists_asks_for_a_frame() {
    let ctx = Context::default();
    let repaints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = Arc::clone(&repaints);
    ctx.set_request_repaint_callback(move |_| {
        seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let mock = mock();
    let (early, task) = early_boot();
    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    // The fonts ask for the first frames themselves, and egui tells the
    // window of one request at a time: draw them, then let the boot land.
    while ctx.has_requested_repaint() {
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
    }
    let before = repaints.load(std::sync::atomic::Ordering::Relaxed);
    std::thread::spawn(move || task.run(mock.as_ref()))
        .join()
        .unwrap();
    assert!(repaints.load(std::sync::atomic::Ordering::Relaxed) > before);
    app.wait_boot(&ctx).unwrap();
    assert!(app.booted().is_some());
}

#[test]
fn a_boot_thread_that_dies_reports_the_boot_as_failed() {
    let ctx = Context::default();
    let mock = mock();
    let (early, task) = early_boot();
    drop(task);
    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    assert!(app.wait_boot(&ctx).is_err());
    assert_eq!(app.boot_error(), Some("boot job panicked"));
}

// ------------------------------------------------------------- the first run

/// The stores of a folder without any file, as the real backend serves them:
/// every store listed, each `null`.
fn stores_of_an_empty_folder() -> serde_json::Value {
    let root = std::env::temp_dir().join(format!("accshift-egui-first-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let backend = RealBackend::with_context(Arc::new(Scratch { root }));
    let snapshot = backend.load_client_storage_snapshot().unwrap();
    serde_json::to_value(snapshot.stores).unwrap()
}

#[test]
fn a_first_run_turns_on_the_installed_launchers() {
    let ctx = Context::default();
    let mut fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../parity/data/empty.json")).unwrap();
    let commands = &mut fixture["commands"];
    commands["get_boot_payload"][0]["result"]["storageSnapshot"]["stores"] =
        stores_of_an_empty_folder();
    commands["platform_detect_installed"][0]["result"] = serde_json::json!(["steam", "epic"]);
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());

    let mut app = AppModel::from_backend(&ctx, mock, Clock::wall(), None);
    app.wait_boot(&ctx).unwrap();
    let booted = app.booted().unwrap();
    assert_eq!(booted.detected_platforms, ["steam", "epic"]);
    let settings = booted.stores.settings();
    assert_eq!(settings.enabled_platforms, ["steam", "epic"]);
    assert_eq!(settings.default_platform_id, "steam");
}

// ------------------------------------------------- a release's folder, migrated

const LEGACY_CONFIG: &str =
    include_str!("../../../../accshift-app/tests/data/real/legacy-config.json");
const THEME: &str = include_str!("../../../../accshift-app/tests/data/real/theme.json");

/// A scratch app folder as a 1.0.5 or 2.0.0 install leaves it (settings,
/// view mode and a custom theme in their stores), plus the pre-1.0 config
/// file the boot payload migrates.
fn release_folder(tag: &str) -> Arc<Scratch> {
    use accshift_core::storage::{legacy_config_path, save_client_store, STORE_SETTINGS};
    let root =
        std::env::temp_dir().join(format!("accshift-egui-early-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let scratch = Arc::new(Scratch { root });
    let settings = serde_json::json!({
        "enabledPlatforms": [],
        "animations": "off",
        "themeId": "egui-fixture-theme",
    });
    save_client_store(scratch.as_ref(), STORE_SETTINGS, &settings).unwrap();
    let backend = RealBackend::with_context(scratch.clone());
    let theme: accshift_app::types::CustomTheme = serde_json::from_str(THEME).unwrap();
    backend.save_custom_theme(&theme).unwrap();
    backend
        .save_client_storage_store(
            accshift_core::storage::STORE_VIEW_MODE,
            &serde_json::json!("grid"),
        )
        .unwrap();
    let legacy = legacy_config_path(scratch.as_ref()).unwrap();
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, LEGACY_CONFIG).unwrap();
    scratch
}

/// Every app-state file under `root`, by relative path, with its bytes.
fn contents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    fingerprint(root, &mut found);
    found
        .into_keys()
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path.strip_prefix(root).unwrap().to_path_buf(), bytes)
        })
        .collect()
}

#[test]
fn a_release_folder_migrates_and_boots_the_same_on_the_session_thread() {
    let ctx = Context::default();
    // As `main` runs it: the boot job on its own thread, started before
    // the model exists.
    let early_dir = release_folder("session");
    let early_backend = Arc::new(RealBackend::with_context(early_dir.clone()));
    let (early, task) = early_boot();
    let on_thread = Arc::clone(&early_backend);
    std::thread::spawn(move || task.run(on_thread.as_ref()))
        .join()
        .unwrap();
    let mut early_app = AppModel::from_backend(&ctx, early_backend, Clock::wall(), Some(early));
    early_app.wait_boot(&ctx).expect("early boot");

    // As before: the model's own boot job.
    let job_dir = release_folder("job");
    let job_backend: Arc<dyn Backend> = Arc::new(RealBackend::with_context(job_dir.clone()));
    let mut job_app = AppModel::with_backend(&ctx, job_backend, None, Clock::wall());
    job_app.wait_boot(&ctx).expect("job boot");

    // The legacy config was migrated and kept aside.
    for dir in [&early_dir, &job_dir] {
        let legacy = accshift_core::storage::legacy_config_path(dir.as_ref()).unwrap();
        assert!(!legacy.exists());
        let config = accshift_core::config::load_config(dir.as_ref());
        let labels: Vec<&str> = config
            .riot
            .profiles
            .iter()
            .map(|p| p.label.as_str())
            .collect();
        assert_eq!(labels, ["Main", "Smurf"]);
    }
    // Both boots read the same state and left the same files.
    let (early, job) = (early_app.booted().unwrap(), job_app.booted().unwrap());
    assert_eq!(early.stores.settings(), job.stores.settings());
    assert_eq!(early.stores.settings().theme_id, "egui-fixture-theme");
    assert!(early.registry.document("egui-fixture-theme").is_some());
    assert_eq!(early.nav.active_tab, job.nav.active_tab);
    assert_eq!(early.locale, job.locale);
    assert!(early.init_error.is_none() && job.init_error.is_none());
    let files = contents(&early_dir.root);
    assert!(files.len() >= 4, "{:?}", files.keys());
    assert_eq!(files, contents(&job_dir.root));
}

#[test]
fn a_release_folder_keeps_its_window_geometry_through_the_session_thread() {
    let ctx = Context::default();
    let dir = release_folder("geometry");
    let backend = Arc::new(RealBackend::with_context(dir.clone()));
    let session = super::super::session::start(&backend, |_| None);
    // The pre-1.0 file's size, not the default one.
    assert_eq!(session.saved.size, Some((1180.0, 760.0)));
    assert_eq!(session.legacy.recv().unwrap().map(|read| read.notes), None);
    session.thread.join().unwrap();

    let mut app = AppModel::from_backend(&ctx, backend, Clock::wall(), Some(session.early));
    app.wait_boot(&ctx).expect("early boot");
    // Migrated into the split files, which hold the same geometry.
    let legacy = accshift_core::storage::legacy_config_path(dir.as_ref()).unwrap();
    assert!(!legacy.exists());
    let after = accshift_core::config::load_window(dir.as_ref());
    assert_eq!(after, session.saved);
}

#[test]
fn the_telemetry_consent_is_read_once_the_release_folder_is_migrated() {
    let ctx = Context::default();
    let dir = release_folder("telemetry");
    // A pre-1.0 file that consented: the queue sets an anonymous id.
    let legacy = accshift_core::storage::legacy_config_path(dir.as_ref()).unwrap();
    let mut config: serde_json::Value = serde_json::from_str(LEGACY_CONFIG).unwrap();
    config["telemetry"] = serde_json::json!({
        "onboarding_completed": true,
        "mode_a_enabled": true,
    });
    std::fs::write(&legacy, config.to_string()).unwrap();
    // A closed port: the queue starts, nothing is ever sent.
    let backend = Arc::new(RealBackend::with_telemetry_endpoint(
        dir.clone(),
        "http://127.0.0.1:9",
    ));
    let session = super::super::session::start(&backend, |_| None);
    // As `main` does: the telemetry starts once the legacy read is in,
    // before the maintenance and while the boot runs.
    let _ = session.legacy.recv().unwrap();
    assert!(!legacy.exists(), "read before the migration");
    assert!(backend.start_telemetry());
    session.thread.join().unwrap();
    let mut app = AppModel::from_backend(&ctx, backend.clone(), Clock::wall(), Some(session.early));
    app.wait_boot(&ctx).expect("early boot");
    let config = accshift_core::config::load_config(dir.as_ref());
    assert!(config.telemetry.onboarding_completed);
    assert!(accshift_core::telemetry::install_id::is_valid(
        &config.telemetry.anonymous_id
    ));
}

#[test]
fn a_panic_after_the_migration_does_not_stop_the_boot() {
    let ctx = Context::default();
    let dir = release_folder("panic");
    let backend = Arc::new(RealBackend::with_context(dir.clone()));
    let session = super::super::session::start_with(&backend, |_| None, |_| panic!("maintenance"));
    assert!(session.legacy.recv().unwrap().is_none());
    session.thread.join().unwrap();
    let mut app = AppModel::from_backend(&ctx, backend, Clock::wall(), Some(session.early));
    app.wait_boot(&ctx).expect("early boot");
}

#[test]
fn the_legacy_read_is_handed_over_once_the_config_is_migrated() {
    let ctx = Context::default();
    let dir = release_folder("order");
    let legacy = accshift_core::storage::legacy_config_path(dir.as_ref()).unwrap();
    let backend = Arc::new(RealBackend::with_context(dir.clone()));
    let session = super::super::session::start(&backend, |_| None);
    // What `main` waits for before the telemetry and the maintenance.
    assert_eq!(session.legacy.recv().unwrap().map(|read| read.notes), None);
    assert!(!legacy.exists(), "the migration was still to come");
    session.thread.join().unwrap();
    let mut app = AppModel::from_backend(&ctx, backend, Clock::wall(), Some(session.early));
    app.wait_boot(&ctx).expect("early boot");
    // The boot still reports the migration it no longer runs itself.
    let toasts = format!("{:?}", app.toasts().toasts());
    assert!(toasts.contains("legacyConfigMigrated"), "{toasts}");
}

#[test]
fn an_in_flight_early_boot_finishing_shortly_after_frame_zero_starts_lands_on_frame_zero() {
    let ctx = Context::default();
    let mock = mock();
    let (early, task) = early_boot();
    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    // The production wait is short and a loaded runner may wake the worker
    // late: the test widens it, so it passes whatever the scheduling and
    // fails without the wait (frame 0 starts well before the 20 ms sleep).
    app.early_boot_wait = Some(std::time::Duration::from_secs(30));
    let worker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        task.run(mock.as_ref());
    });
    frame(&mut app, &ctx);
    worker.join().unwrap();
    assert!(app.booted().is_some());
    assert!(app.boot_error().is_none());
}

#[test]
fn real_model_marks_boot_state_ready_synchronously_on_first_frame() {
    let ctx = Context::default();
    let dir = release_folder("sync-ready");
    let backend = Arc::new(RealBackend::with_context(dir));
    let (early, task) = early_boot();
    task.run(backend.as_ref());
    let mut app = AppModel::real(&ctx, Arc::clone(&backend), None, Some(early));
    assert!(!backend.boot_state().is_completed());
    frame(&mut app, &ctx);
    assert!(app.booted().is_some());
    assert!(backend.boot_state().is_completed());
}

#[test]
fn session_start_with_runs_hooks_in_order_around_config_migration() {
    use std::sync::Mutex;

    let ctx = Context::default();
    let dir = release_folder("start-with");
    let legacy_path = accshift_core::storage::legacy_config_path(dir.as_ref()).unwrap();
    let backend = Arc::new(RealBackend::with_context(dir));
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let e1 = Arc::clone(&events);
    let e2 = Arc::clone(&events);
    let legacy_in_after = legacy_path.clone();

    let session = super::super::session::start_with(
        &backend,
        move |_| {
            e1.lock().unwrap().push("read_legacy");
            None
        },
        move |_| {
            assert!(
                !legacy_in_after.exists(),
                "after_migrate must see the migrated config"
            );
            e2.lock().unwrap().push("after_migrate");
        },
    );

    assert_eq!(session.legacy.recv().unwrap().map(|read| read.notes), None);
    assert_eq!(
        *events.lock().unwrap(),
        vec!["read_legacy", "after_migrate"]
    );
    session.thread.join().unwrap();

    let mut app = AppModel::real(&ctx, backend, None, Some(session.early));
    frame(&mut app, &ctx);
    assert!(app.booted().is_some());
}

// --------------------------------------------------- early account snapshot

fn dev_mock(patch: impl FnOnce(&mut Value)) -> Arc<MockBackend> {
    let mut data: Value =
        serde_json::from_str(include_str!("../../../parity/data/dev.json")).unwrap();
    let commands = &mut data["commands"];
    let snapshot = &mut commands["get_boot_payload"][0]["result"]["storageSnapshot"];
    let stores = &mut snapshot["stores"];
    stores["client.settings"]["enabledPlatforms"] = serde_json::json!(["steam", "roblox"]);
    stores["client.settings"]["defaultPlatformId"] = serde_json::json!("steam");
    stores["client.settings"]["animations"] = serde_json::json!("off");
    commands["platform_get_accounts"][2]["result"] =
        serde_json::json!([{"userId": "12345", "username": "hiddenstar", "displayName": "main"}]);
    commands["platform_get_startup_snapshot"][2]["result"]["accounts"] =
        commands["platform_get_accounts"][2]["result"].clone();
    patch(&mut data);
    let snapshot = data["commands"]["get_boot_payload"][0]["result"]["storageSnapshot"].clone();
    data["commands"]["load_client_storage_snapshot"][0]["result"] = snapshot;
    Arc::new(MockBackend::from_json(&data.to_string(), None).unwrap())
}

#[test]
fn early_snapshot_lands_on_frame_zero_and_is_asked_once() {
    use accshift_app::display::DisplayBody;

    let ctx = Context::default();
    let mock = dev_mock(|_| {});
    let (early, task) = early_boot();
    task.run(mock.as_ref());

    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    frame(&mut app, &ctx);

    let booted = app.booted().unwrap();
    assert_eq!(booted.nav.active_tab, "steam");
    assert!(
        matches!(booted.accounts.view.body, DisplayBody::Items { ref items, .. } if !items.is_empty()),
        "expected cards on frame 0",
    );
    assert!(!booted.accounts.loading.loader.loading());
    assert!(booted.accounts.view.error.is_none());

    // A second frame never asks for the startup snapshot again.
    frame(&mut app, &ctx);
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
}

#[test]
fn early_snapshot_arriving_late_does_not_stall_frame_zero_and_lands_next() {
    use super::held::HeldCommands;
    use accshift_app::display::DisplayBody;

    let ctx = Context::default();
    let mock = dev_mock(|_| {});
    let (early, task) = early_boot();
    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    // Short bounded wait so the test finishes quickly while proving frame 0
    // falls back instead of stalling on a slow launcher.
    app.early_boot_wait = Some(std::time::Duration::from_millis(20));

    let mut held = HeldCommands::new(&mock);
    held.hold("platform_get_startup_snapshot");
    let worker_mock = Arc::clone(&mock);
    let worker = std::thread::spawn(move || task.run(worker_mock.as_ref()));

    // Wait until boot payload has been handed off and the snapshot is blocked.
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while mock.seen("platform_get_startup_snapshot") == 0 {
        assert!(Instant::now() < deadline, "early snapshot never started");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    frame(&mut app, &ctx);
    let booted = app.booted().unwrap();
    assert!(
        matches!(booted.accounts.view.body, DisplayBody::Loading),
        "expected Loading fallback on frame 0",
    );
    assert!(booted.accounts.loading.loader.loading());

    held.release("platform_get_startup_snapshot");
    worker.join().unwrap();

    frame(&mut app, &ctx);
    let booted = app.booted().unwrap();
    assert!(
        matches!(booted.accounts.view.body, DisplayBody::Items { ref items, .. } if !items.is_empty()),
        "expected cards after late snapshot landed",
    );
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
}

#[test]
fn early_snapshot_failure_surfaces_on_frame_zero_like_a_normal_load() {
    let ctx = Context::default();
    let mock = dev_mock(|_| {});
    assert!(mock.fail("platform_get_startup_snapshot", Some("steam unreadable")));
    let (early, task) = early_boot();
    task.run(mock.as_ref());

    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    frame(&mut app, &ctx);

    let booted = app.booted().unwrap();
    assert!(!booted.accounts.loading.loader.loading());
    assert!(
        booted.accounts.view.error.is_some(),
        "expected load error banner on frame 0"
    );
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
}

#[test]
fn early_snapshot_for_another_tab_is_dropped_and_opening_tab_loads() {
    use accshift_app::display::DisplayBody;

    let ctx = Context::default();
    let mock = dev_mock(|_| {});
    let (early, task) = early_boot();
    // Prefetch roblox while the opening tab is steam.
    task.run_for_tab(mock.as_ref(), "roblox");

    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    frame(&mut app, &ctx);
    pump::until(&mut app, &ctx, frame, |app| {
        app.booted().unwrap().accounts.settled()
    });

    let booted = app.booted().unwrap();
    assert_eq!(booted.nav.active_tab, "steam");
    assert!(matches!(
        booted.accounts.view.body,
        DisplayBody::Items { ref items, .. } if !items.is_empty()
    ));
    // None of Roblox's accounts leaked into Steam's loader.
    let ids: Vec<&str> = booted
        .accounts
        .loading
        .loader
        .accounts()
        .iter()
        .map(|a| a.id.as_str())
        .collect();
    assert!(!ids.contains(&"12345"), "wrong tab accounts landed");
    // One for the mismatched early snapshot + one for Steam's actual load.
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 2);
}

#[test]
fn early_snapshot_respects_pin_lock_at_launch() {
    let ctx = Context::default();
    let pin_hash = format!("{}:{}", "0".repeat(32), "a".repeat(64));
    let mock = dev_mock(|data| {
        let stores = &mut data["commands"]["get_boot_payload"][0]["result"]["storageSnapshot"]
            ["stores"]["client.settings"];
        stores["pinEnabled"] = serde_json::json!(true);
        stores["pinHash"] = serde_json::json!(pin_hash);
    });
    let (early, task) = early_boot();
    task.run(mock.as_ref());

    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    frame(&mut app, &ctx);

    let booted = app.booted().unwrap();
    assert!(
        booted.secure.is_pin_locked(),
        "PIN lock must hold on frame 0"
    );
    assert!(app.overlay_active, "PIN overlay must cover the grid");
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
}

#[test]
fn legacy_migration_skips_early_snapshot_and_loads_opening_tab_once() {
    use accshift_app::display::DisplayBody;

    let ctx = Context::default();
    let mock = dev_mock(|_| {});
    let (early, task) = early_boot();
    // `skip_snapshot = true` matches `session::start_with` when legacy web
    // storage is present and could change the default platform.
    task.run_with(mock.as_ref(), true);
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 0);

    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    frame(&mut app, &ctx);
    pump::until(&mut app, &ctx, frame, |app| {
        app.booted().unwrap().accounts.settled()
    });

    let booted = app.booted().unwrap();
    assert!(matches!(
        booted.accounts.view.body,
        DisplayBody::Items { ref items, .. } if !items.is_empty()
    ));
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
}

#[test]
fn launch_deep_link_to_another_tab_works_with_early_snapshot() {
    let ctx = Context::default();
    let mock = dev_mock(|_| {});
    let (early, task) = early_boot();
    task.run(mock.as_ref());

    let mut app = AppModel::from_backend(&ctx, mock.clone(), Clock::wall(), Some(early));
    app.open_urls(&ctx, &["accshift://switch/roblox/12345".into()]);
    frame(&mut app, &ctx);

    // Steam's early snapshot was asked once and did not block the deep link.
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
    assert!(app.booted().is_some());
    // Let the deep link fetch Roblox's accounts and open its confirmation dialog.
    pump::until(&mut app, &ctx, frame, |app| {
        app.dialogs().pending_confirm().is_some()
    });
    assert_eq!(mock.seen("platform_get_startup_snapshot"), 1);
}

#[test]
fn empty_legacy_read_does_not_skip_early_snapshot() {
    use accshift_app::legacy_web_storage::LegacyRead;

    assert!(!super::super::session::legacy_has_settings(None));
    let empty = LegacyRead::default();
    assert!(!super::super::session::legacy_has_settings(Some(&empty)));

    let mut with_settings = LegacyRead::default();
    with_settings.storage.insert(
        "accshift_settings".into(),
        r#"{"defaultPlatformId":"roblox"}"#.into(),
    );
    assert!(super::super::session::legacy_has_settings(Some(
        &with_settings
    )));
}
