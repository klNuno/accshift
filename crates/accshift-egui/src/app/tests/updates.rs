//! The settings' about card on the mock: the version, the hand check and
//! where the update flow stands. The mock run keeps the updater off; a test
//! turns the flow on over an updater that cannot be built, so a check fails
//! at once and nothing is fetched.

use super::super::settings_panel::{update_row, SettingsAction, UpdateStatus};
use super::super::updates::Updates;
use super::*;
use accshift_app::i18n::{translate, Locale};
use accshift_app::lifecycle::update_flow::CommandResult;
use serde_json::json;

fn about_app(ctx: &Context) -> AppModel {
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/empty.json")).unwrap();
    let boot = &mut fixture["commands"]["get_boot_payload"][0]["result"];
    boot["storageSnapshot"]["stores"]["client.settings"]["animations"] = json!("off");
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(ctx, mock.clone(), Some(mock), Clock::wall());
    app.wait_boot(ctx).unwrap();
    app
}

fn frame(app: &mut AppModel, ctx: &Context) {
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.frame(ui));
    output.textures_delta.clear();
}

/// The card as the open panel holds it after a frame.
fn card(app: &mut AppModel, ctx: &Context) -> UpdateStatus {
    frame(app, ctx);
    app.settings_panel.as_ref().unwrap().update.clone()
}

fn check(app: &mut AppModel, ctx: &Context) {
    app.apply_settings(ctx, SettingsAction::CheckUpdates);
}

#[test]
fn a_hand_check_starts_at_rest_waits_while_one_runs_and_shows_its_outcome() {
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.updates = Updates::on_for_test("the updater is offline");
    app.toggle_settings_panel();
    assert_eq!(card(&mut app, &ctx), UpdateStatus::Idle);

    // A check runs: the button does nothing more.
    let result = app.updates.hold_check_for_test();
    assert_eq!(card(&mut app, &ctx), UpdateStatus::Checking);
    check(&mut app, &ctx);
    assert!(app.updates.running_for_test());
    assert_eq!(card(&mut app, &ctx), UpdateStatus::Checking);

    // It finds nothing newer.
    result
        .send(Some(CommandResult::Checked(Box::new(Ok(None)))))
        .unwrap();
    let status = card(&mut app, &ctx);
    assert_eq!(status, UpdateStatus::UpToDate);
    let locale = app.booted().unwrap().locale;
    let row = update_row(&status, locale);
    assert_eq!(row.notice, translate(locale, "settings.updateUpToDate"));
    assert!(row.enabled && !row.error);

    // Idle again: a click checks, and the updater's error shows.
    check(&mut app, &ctx);
    let status = card(&mut app, &ctx);
    assert_eq!(
        status,
        UpdateStatus::Failed("the updater is offline".into())
    );
    let row = update_row(&status, locale);
    assert!(row.error && row.enabled);
    assert!(
        row.notice.contains("the updater is offline"),
        "{}",
        row.notice
    );
}

#[test]
fn the_mock_run_shows_the_updater_off_and_a_click_does_nothing() {
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.toggle_settings_panel();
    assert_eq!(card(&mut app, &ctx), UpdateStatus::Unavailable);
    check(&mut app, &ctx);
    assert!(!app.updates.running_for_test());
    assert_eq!(card(&mut app, &ctx), UpdateStatus::Unavailable);
    assert!(!update_row(&UpdateStatus::Unavailable, Locale::En).enabled);
}

/// A downloaded update: no second check, and the card's restart is the
/// title bar's install.
#[test]
fn a_ready_update_takes_no_check_and_restarts_through_the_title_bar_path() {
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.updates = Updates::on_for_test("the updater is offline");
    app.updates.ready_for_test();
    app.toggle_settings_panel();
    assert_eq!(card(&mut app, &ctx), UpdateStatus::Ready("2.0.0".into()));
    check(&mut app, &ctx);
    assert!(app.updates.ready());
    assert!(!app.updates.running_for_test());

    app.apply_settings(&ctx, SettingsAction::ApplyUpdate);
    assert!(!app.updates.ready(), "the install did not start");
}

#[test]
fn the_about_card_draws_in_every_state() {
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.toggle_settings_panel();
    for state in ["idle", "checking", "up-to-date", "failed", "ready"] {
        app.updates = Updates::scene(state).unwrap();
        let status = card(&mut app, &ctx);
        assert_ne!(status, UpdateStatus::Unavailable, "{state}");
        frame(&mut app, &ctx);
    }
    assert!(Updates::scene("soon").is_err());
}

fn minutes(due: Option<std::time::Duration>) -> u64 {
    // Rounded up: a few milliseconds pass between the result and the read.
    due.expect("a background check is scheduled")
        .as_secs()
        .div_ceil(60)
}

/// A failed check runs again by itself after 1 min, then 5 min, without a
/// repaint loop in between; a click starts the delays over. Scene runs
/// never schedule one.
#[test]
fn a_failed_check_runs_again_after_its_delay() {
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.updates = Updates::on_for_test("the updater is offline");
    check(&mut app, &ctx);
    assert_eq!(minutes(app.updates.due_in_for_test()), 1);
    frame(&mut app, &ctx);
    assert_eq!(
        minutes(app.updates.due_in_for_test()),
        1,
        "ran before its time"
    );

    app.updates.make_due_for_test();
    frame(&mut app, &ctx);
    assert_eq!(minutes(app.updates.due_in_for_test()), 5);

    check(&mut app, &ctx);
    assert_eq!(minutes(app.updates.due_in_for_test()), 1);

    app.updates = Updates::scene("idle").unwrap();
    check(&mut app, &ctx);
    assert_eq!(app.updates.due_in_for_test(), None);
}

/// A downloaded update installs by itself only once the window has sat in
/// the tray for a while; a visible window keeps the button.
#[test]
fn a_window_hidden_in_the_tray_installs_the_update_by_itself() {
    use super::super::updates::HIDDEN_INSTALL_DELAY;
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.updates.ready_for_test();
    app.updates.allow_unattended_for_test();
    let now = Instant::now();

    frame(&mut app, &ctx);
    assert!(app.updates.ready(), "a visible window installed by itself");

    // Hidden a moment ago: the window may be on its way back.
    app.set_window_hidden(true, now);
    frame(&mut app, &ctx);
    assert!(app.updates.ready(), "installed right after hiding");

    // Shown again, then hidden for long enough.
    app.set_window_hidden(false, now);
    let long_ago = now
        .checked_sub(HIDDEN_INSTALL_DELAY + std::time::Duration::from_secs(1))
        .expect("the machine has been up for a minute");
    app.set_window_hidden(true, long_ago);
    frame(&mut app, &ctx);
    assert!(!app.updates.ready(), "the hidden app did not install");
}

/// A package that asks for a password (deb, rpm) never installs by itself,
/// hidden or on quit.
#[test]
fn an_update_that_asks_for_a_password_waits_for_the_click() {
    use super::super::updates::HIDDEN_INSTALL_DELAY;
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.updates.ready_for_test();
    let long_ago = Instant::now()
        .checked_sub(HIDDEN_INSTALL_DELAY + std::time::Duration::from_secs(1))
        .expect("the machine has been up for a minute");
    app.set_window_hidden(true, long_ago);
    frame(&mut app, &ctx);
    assert!(app.updates.ready());
    app.install_update_on_quit();
    assert!(app.updates.ready());
}

/// Quitting with a downloaded update hands it to the installer on the way
/// out. The stand-in update holds no setup, so nothing is launched.
#[test]
fn quitting_installs_the_downloaded_update() {
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    // Nothing downloaded: nothing happens.
    app.updates.allow_unattended_for_test();
    app.install_update_on_quit();
    assert!(!app.updates.installing());

    app.updates.ready_for_test();
    app.install_update_on_quit();
    assert!(app.updates.installing());
}

/// A version an earlier launch failed to install waits for the click,
/// hidden or on quit.
#[test]
fn a_version_that_failed_to_install_waits_for_the_click() {
    use super::super::updates::HIDDEN_INSTALL_DELAY;
    use accshift_app::lifecycle::update_marker;
    let dir = std::env::temp_dir().join(format!("accshift-egui-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let marker = update_marker::path_in(&dir);
    let ctx = Context::default();
    let mut app = about_app(&ctx);
    app.updates.ready_for_test();
    app.updates.allow_unattended_for_test();
    let target = app.updates.target_for_test();
    update_marker::write(&marker, "0.0.1", &target).unwrap();
    assert!(update_marker::take(&marker, "0.0.1").is_some());
    app.updates.marker_for_test(marker);

    let long_ago = Instant::now()
        .checked_sub(HIDDEN_INSTALL_DELAY + std::time::Duration::from_secs(1))
        .expect("the machine has been up for a minute");
    app.set_window_hidden(true, long_ago);
    frame(&mut app, &ctx);
    assert!(app.updates.ready());
    app.install_update_on_quit();
    assert!(app.updates.ready());
    let _ = std::fs::remove_dir_all(&dir);
}
