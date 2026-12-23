//! Launchers installed as a package, whose folder Windows alone knows.

use super::super::executable::launch_command;
use super::*;
use crate::platforms::descriptor::packages::fake;

const APP: &str = "Demo.Chat_0123456789abc!Chat";

/// A scratch folder that goes with the test, with its context and a service.
struct Pc {
    root: PathBuf,
    ctx: Arc<TempCtx>,
    service: DescriptorService,
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// `exe` is the launcher's process name, its own for a test that starts it.
fn pc(tag: &str, exe: &str, adapt: impl Fn(&mut Value)) -> Pc {
    let root = scratch(tag);
    let live = root.join("live");
    fs::create_dir_all(&live).unwrap();
    let mut json: Value = serde_json::from_str(&fixture(&live)).unwrap();
    let profile = &mut json["os"]["windows"];
    profile["detect"] = serde_json::json!({ "executableResolves": true });
    profile["executable"] = serde_json::json!({
        "fileName": exe,
        "candidates": [{
            "kind": "package",
            "family": "Demo.Chat_0123456789abc",
            "applicationId": "Chat",
            "binary": format!("app/{exe}"),
        }],
    });
    profile["close"] = serde_json::json!({
        "processes": [exe], "settleMs": 0, "insideInstallDir": [exe],
    });
    profile["launch"] = serde_json::json!({});
    adapt(profile);
    let descriptor = Descriptor::parse("test", &json.to_string()).unwrap();
    fake::install(&[]);
    Pc {
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service: DescriptorService::new(descriptor, DescriptorOrigin::Embedded),
        root,
    }
}

impl Pc {
    fn package_folder(&self, version: &str) -> PathBuf {
        self.root
            .join(format!("Demo.Chat_{version}_x64__0123456789abc"))
    }

    /// Installs one version in place of the others, and returns its binary.
    fn install(&self, version: &str, exe: &str) -> PathBuf {
        let folder = self.package_folder(version);
        let binary = folder.join("app").join(exe);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"exe").unwrap();
        fake::install(&[(APP, folder)]);
        binary
    }

    fn command(&self) -> Command {
        let profile = self.service.profile().unwrap();
        let binary = self.service.resolve_executable(&*self.ctx).unwrap();
        launch_command(profile, profile.launch.as_ref().unwrap(), &binary)
    }
}

#[test]
fn a_package_is_found_where_its_latest_update_put_it() {
    let pc = pc("package-update", "Chat.exe", |_| {});
    let app: AppCtx = pc.ctx.clone();
    assert!(!pc.service.is_installed(app.clone()));
    assert!(pc.service.get_path(app.clone()).is_err());

    let first = pc.install("1.0.0.0", "Chat.exe");
    assert!(pc.service.is_installed(app.clone()));
    assert_eq!(
        pc.service.get_path(app.clone()).unwrap(),
        first.to_string_lossy()
    );

    let second = pc.install("1.1.0.0", "Chat.exe");
    assert_eq!(pc.service.resolve_executable(&*pc.ctx).unwrap(), second);
}

#[test]
fn a_path_chosen_inside_a_package_follows_its_updates() {
    let pc = pc("package-by-hand", "Chat.exe", |_| {});
    let app: AppCtx = pc.ctx.clone();
    let first = pc.install("1.0.0.0", "Chat.exe");
    pc.service
        .set_path(app.clone(), &first.to_string_lossy())
        .unwrap();

    // The former version is still on the disk, and no longer the one to run.
    let second = pc.install("1.1.0.0", "Chat.exe");
    assert!(first.is_file());
    assert_eq!(pc.service.resolve_executable(&*pc.ctx).unwrap(), second);
    assert_eq!(pc.service.get_path(app).unwrap(), second.to_string_lossy());
}

#[test]
fn a_packaged_launcher_is_opened_through_windows_and_another_copy_by_its_binary() {
    let pc = pc("package-launch", "Chat.exe", |_| {});
    pc.install("1.0.0.0", "Chat.exe");
    let command = pc.command();
    assert!(Path::new(command.get_program()).ends_with("explorer.exe"));
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, [format!("shell:AppsFolder\\{APP}").as_str()]);

    // The same app from its own installer, which the user pointed at.
    let copy = pc.root.join("AnotherChat").join("Chat.exe");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::write(&copy, b"exe").unwrap();
    pc.service
        .set_path(pc.ctx.clone(), &copy.to_string_lossy())
        .unwrap();
    let command = pc.command();
    assert_eq!(command.get_program(), copy.as_os_str());
    assert_eq!(command.get_args().count(), 0);
    assert_eq!(command.get_current_dir(), copy.parent());
}

#[test]
fn a_successor_from_the_store_is_still_found_after_it_updates() {
    let pc = pc("package-successor", "Chat.exe", |profile| {
        let mut next = profile.clone();
        for list in ["files", "directories"] {
            for item in next["state"][list].as_array_mut().into_iter().flatten() {
                let name = format!("next-{}", item["snapshot"].as_str().unwrap());
                item["snapshot"] = name.into();
            }
        }
        profile["executable"]["candidates"] = serde_json::json!([
            { "kind": "path", "template": "${LOCALAPPDATA}/AccshiftAbsent/Chat.exe" },
        ]);
        profile["successor"] = next;
    });
    let on_successor = || {
        let profile = pc.service.profile().unwrap();
        pc.service.is_successor(profile)
    };
    assert!(!on_successor());
    pc.install("1.0.0.0", "Chat.exe");
    assert!(on_successor());
    fs::remove_dir_all(pc.package_folder("1.0.0.0")).unwrap();
    pc.install("1.1.0.0", "Chat.exe");
    assert!(on_successor());
}

#[test]
fn the_plan_says_which_processes_close_and_how_the_package_opens() {
    let pc = pc("package-plan", "Chat.exe", |_| {});
    let binary = pc.install("1.0.0.0", "Chat.exe");
    let plan = pc.service.plan_switch(&*pc.ctx, "aaaa1111").unwrap();
    let step = |action| {
        let step = plan.steps.iter().find(|step| step.action == action);
        step.unwrap_or_else(|| panic!("{:?}", plan.steps))
    };
    let folder = pc.package_folder("1.0.0.0");
    assert_eq!(
        step(PlanAction::Close).note,
        format!("only from {}", folder.display())
    );
    let launch = step(PlanAction::Launch);
    assert_eq!(launch.target, binary.display().to_string());
    assert_eq!(launch.note, format!("as {APP}"));
}

/// A program that stays, under the name and in the folder of the caller.
fn start(folder: &Path, exe: &str) -> std::process::Child {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let path = folder.join(exe);
    fs::create_dir_all(folder).unwrap();
    fs::copy(system.join("System32").join("PING.EXE"), &path).unwrap();
    Command::new(path)
        .args(["-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap()
}

fn end(mut child: std::process::Child) -> bool {
    let lived = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    lived
}

#[test]
fn closing_a_packaged_launcher_spares_a_tool_of_the_same_name() {
    let exe = format!("accshift-chat-{}.exe", std::process::id());
    let pc = pc("package-close", &exe, |_| {});
    // An update came while the launcher was open: it runs from the old folder.
    let old = start(&pc.package_folder("1.0.0.0").join("app"), &exe);
    let tool = start(&pc.root.join("bin"), &exe);
    pc.install("1.1.0.0", &exe);

    let was_running = pc.service.is_running(&*pc.ctx);
    let mut closed = false;
    let quit = pc.service.quit_and_wait(&*pc.ctx, &mut closed);
    let still_running = pc.service.is_running(&*pc.ctx);
    let (launcher_lived, tool_lived) = (end(old), end(tool));

    assert!(was_running);
    assert_eq!(quit, Ok(()));
    assert!(closed && !still_running && !launcher_lived);
    assert!(tool_lived, "the tool was killed with the launcher");
}

#[test]
fn a_launcher_that_is_not_found_leaves_its_namesakes_alone_and_stops_there() {
    let exe = format!("accshift-lost-{}.exe", std::process::id());
    let pc = pc("package-lost", &exe, |_| {});
    let tool = start(&pc.root.join("bin"), &exe);
    let quit = pc.service.quit_and_wait(&*pc.ctx, &mut false);
    assert!(end(tool), "a program nobody could place was killed");
    let error = quit.unwrap_err();
    assert_eq!(
        launcher_still_running(&error).map(|(_, names)| names),
        Some(exe.as_str())
    );
}

// Some launchers have a helper in a folder their publisher shares.
#[test]
fn only_the_named_processes_are_told_apart_by_their_folder() {
    let exe = format!("accshift-main-{}.exe", std::process::id());
    let helper_exe = format!("accshift-help-{}.exe", std::process::id());
    let pc = pc("package-helper", &exe, |profile| {
        profile["close"]["processes"] = serde_json::json!([exe, helper_exe]);
    });
    pc.install("1.0.0.0", &exe);
    let helper = start(&pc.root.join("shared"), &helper_exe);
    let tool = start(&pc.root.join("bin"), &exe);

    let was_running = pc.service.is_running(&*pc.ctx);
    let plan = pc.service.plan_switch(&*pc.ctx, "aaaa1111").unwrap();
    let quit = pc.service.quit_and_wait(&*pc.ctx, &mut false);
    let (helper_lived, tool_lived) = (end(helper), end(tool));

    assert!(was_running);
    assert_eq!(quit, Ok(()));
    assert!(!helper_lived, "the helper was taken for another program");
    assert!(tool_lived, "the tool was killed with the launcher");
    let mut close = plan.steps.iter().filter(|s| s.action == PlanAction::Close);
    assert!(close.next().unwrap().note.starts_with("only from "));
    assert_eq!(close.next().unwrap().note, "");
}

// Regression: the names came from one look at the launcher, and the folders
// from another. In between, a package may be gone while it updates.
#[test]
fn a_package_gone_during_a_close_leaves_its_namesakes_alone() {
    let exe = format!("accshift-gone-{}.exe", std::process::id());
    let pc = pc("package-gone", &exe, |profile| {
        let mut next = profile.clone();
        for list in ["files", "directories"] {
            for item in next["state"][list].as_array_mut().into_iter().flatten() {
                let name = format!("next-{}", item["snapshot"].as_str().unwrap());
                item["snapshot"] = name.into();
            }
        }
        profile["executable"]["candidates"] = serde_json::json!([
            { "kind": "path", "template": "${LOCALAPPDATA}/AccshiftAbsent/Chat.exe" },
        ]);
        profile["close"] = serde_json::json!({ "processes": [exe], "settleMs": 0 });
        profile["successor"] = next;
    });
    pc.install("1.0.0.0", &exe);
    let tool = start(&pc.root.join("bin"), &exe);
    let gone_at_the_second_look = || {
        let probes = &pc.service.probes;
        probes.looks.store(0, std::sync::atomic::Ordering::SeqCst);
        *probes.at_look.lock().unwrap() = Some(Box::new(|look| {
            if look == 1 {
                fake::install(&[]);
            }
        }));
    };
    gone_at_the_second_look();
    let running = pc.service.is_running(&*pc.ctx);
    pc.install("1.0.0.0", &exe);
    gone_at_the_second_look();
    let quit = pc.service.quit_and_wait(&*pc.ctx, &mut false);
    assert!(end(tool), "the tool was killed with the launcher");
    assert!(!running, "the tool was taken for the launcher");
    assert_eq!(quit, Ok(()));
}
