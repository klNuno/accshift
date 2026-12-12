use super::*;
use accshift_app::mock::MockBackend;
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn deck_uses_the_dialog_and_keeps_unverified_after_minimize_on_the_mock() {
    let ctx = Context::default();
    let mut fixture: Value =
        serde_json::from_str(include_str!("../../../../parity/data/dev.json")).unwrap();
    fixture["spec"]["switchDelayMs"] = json!(0);
    for (command, path) in [
        (
            "get_boot_payload",
            "/result/storageSnapshot/stores/client.settings",
        ),
        (
            "load_client_storage_snapshot",
            "/result/stores/client.settings",
        ),
    ] {
        let settings = fixture["commands"][command][0].pointer_mut(path).unwrap();
        settings["deepLinksEnabled"] = json!(true);
        settings["minimizeOnAccountSwitch"] = json!(true);
        settings["animations"] = json!("off");
    }
    let mock = Arc::new(MockBackend::from_json(&fixture.to_string(), None).unwrap());
    let mut app = AppModel::with_backend(
        &ctx,
        mock.clone(),
        Some(mock.clone()),
        crate::app::Clock::wall(),
    );
    app.wait_boot(&ctx).unwrap();
    let url = format!(
        "accshift://switch/steam/76561198100000002?deck={}",
        "ab".repeat(32)
    );
    app.open_urls(&ctx, &[url]);
    let mut minimized = false;
    let mut pump = |app: &mut AppModel, ready: fn(&AppModel) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready(app) {
            assert!(Instant::now() < deadline);
            let mut output = ctx.run_ui(Default::default(), |ui| app.frame(ui));
            output.textures_delta.clear();
            minimized |= output.viewport_output.values().any(|v| {
                v.commands
                    .iter()
                    .any(|cmd| matches!(cmd, egui::ViewportCommand::Minimized(true)))
            });
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    pump(&mut app, |a| a.confirm_mount.is_some());
    assert_eq!(mock.seen("platform_switch_account"), 0);
    let mount = app.confirm_mount.unwrap();
    app.apply_confirm_dialog(&ctx, mount, crate::app::DialogEvent::Confirm);
    pump(&mut app, |a| !a.deep_links.controller.is_busy());
    assert_eq!(mock.seen("platform_switch_account"), 1);
    assert!(minimized);
    let toasts = app.toasts.toasts();
    assert!(toasts
        .iter()
        .any(|t| t.text.key_str() == Some("toast.deckSteamUnverified") && t.duration_ms.is_none()));
    assert!(!toasts.iter().any(|t| matches!(
        t.text.key_str(),
        Some("toast.deepLinkSwitched" | "toast.deckSteamConfirmed")
    )));
}
