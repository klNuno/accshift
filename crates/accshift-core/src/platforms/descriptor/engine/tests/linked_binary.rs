//! The folder a launcher runs from: through a link, or inside a macOS app.

use super::super::executable::install_folder;
use super::*;
use crate::platforms::descriptor::schema::Os;

const VARIABLE: &str = if cfg!(windows) {
    "LOCALAPPDATA"
} else {
    "HOME"
};

#[test]
fn a_launcher_behind_a_link_runs_from_the_folder_the_link_points_to() {
    let _config = config_guard();
    let root = scratch("linked-binary");
    let (bin, app) = (root.join("bin"), root.join("share").join("demo"));
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("Demo.exe"), "binary").unwrap();
    let link = bin.join("demo.exe");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(app.join("Demo.exe"), &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(app.join("Demo.exe"), &link);
    if let Err(error) = made {
        // Windows without Developer Mode or admin rights makes no links.
        eprintln!("no symbolic link here ({error}): the case is skipped");
        let _ = fs::remove_dir_all(&root);
        return;
    }

    let mut json: Value = serde_json::from_str(&fixture(&root.join("live"))).unwrap();
    let profile = &mut json["os"][Os::current().unwrap().as_str()];
    profile["executable"] = serde_json::json!({
        "fileName": "demo.exe",
        "candidates": [{ "kind": "path", "template": format!("${{{VARIABLE}}}/bin/demo.exe") }],
    });
    profile["close"] = serde_json::json!({
        "processes": ["demo.exe"], "insideInstallDir": ["demo.exe"],
    });
    let descriptor = Descriptor::parse("test", &json.to_string()).unwrap();
    let service = DescriptorService::new(descriptor, DescriptorOrigin::Embedded)
        .with_environment([(VARIABLE, root.to_string_lossy())]);
    let ctx = TempCtx { root: root.clone() };

    let plan = service.plan_switch(&ctx, "aaaa1111").unwrap();
    let close = plan.steps.iter().find(|s| s.action == PlanAction::Close);
    let folder = fs::canonicalize(&app).unwrap();
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        close.unwrap().note,
        format!("only from {}", folder.display())
    );
}

#[test]
fn a_macos_app_keeps_its_helpers_in_its_bundle() {
    let binary = Path::new("/Applications/Demo.app/Contents/MacOS/Demo");
    let bundle = Path::new("/Applications/Demo.app");
    assert_eq!(install_folder(binary, true), Some(bundle));

    let updater = bundle.join("Contents/Frameworks/Updater.app/Contents/MacOS/Updater");
    assert_eq!(install_folder(&updater, true), Some(bundle));

    let tool = Path::new("/opt/demo/bin/demo");
    assert_eq!(install_folder(tool, true), Some(Path::new("/opt/demo/bin")));
    assert_eq!(install_folder(binary, false), binary.parent());
}
