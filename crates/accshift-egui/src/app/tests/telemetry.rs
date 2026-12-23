//! The enhanced statistics switch of the Privacy tab, on the mock backend.

use super::super::settings_panel::SettingsAction;
use super::pump;
use super::*;
use serde_json::json;

fn frame(app: &mut AppModel, ctx: &Context) {
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.frame(ui));
    output.textures_delta.clear();
}

/// Clicks the switch while the panel shows `before`; the call fails, and
/// the state read after it is `after`. Returns the keys of the toasts.
fn failed_switch(before: Value, after: Value) -> Vec<String> {
    let ctx = Context::default();
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../parity/data/empty.json")).unwrap();
    fixture["commands"]["telemetry_get_state"] = json!([{ "args": {}, "result": after }]);
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(&ctx, mock.clone(), Some(mock.clone()), Clock::wall());
    app.wait_boot(&ctx).unwrap();
    frame(&mut app, &ctx);
    app.toggle_settings_panel();
    app.settings_panel.as_mut().unwrap().telemetry = Some(serde_json::from_value(before).unwrap());

    mock.fail("telemetry_set_mode_b", Some("not_found"));
    app.apply_settings(&ctx, SettingsAction::ToggleTelemetryB);
    pump::until(&mut app, &ctx, frame, |a| !a.toasts().toasts().is_empty());
    let toasts = app.toasts().toasts().iter();
    toasts
        .filter_map(|toast| toast.text.key_str().map(String::from))
        .collect()
}

fn state(mode_b: bool, forget_pending: bool) -> Value {
    json!({
        "mode_a_enabled": false,
        "mode_b_enabled": mode_b,
        "install_id_set": mode_b,
        "forget_pending": forget_pending,
        "onboarding_completed": true
    })
}

#[test]
fn a_switch_off_whose_deletion_waits_says_so() {
    // The statistics are off as soon as the switch is stored: only the
    // deletion on the server is still owed.
    let toasts = failed_switch(state(true, false), state(false, true));
    assert_eq!(toasts, ["settings.telemetryDeletePending"]);
}

#[test]
fn a_switch_off_that_was_not_stored_is_a_failure() {
    let toasts = failed_switch(state(true, false), state(true, false));
    assert_eq!(toasts, ["settings.telemetryDisableFailed"]);
}

#[test]
fn a_switch_on_that_fails_is_a_failure() {
    let toasts = failed_switch(state(false, false), state(false, false));
    assert_eq!(toasts, ["settings.telemetryEnableFailed"]);
}
