//! A session that is a few members of a settings file.

use super::*;
use crate::platforms::descriptor::schema::{DescriptorError, Os};

struct Pc {
    root: crate::test_fs::TempDir,
    file: PathBuf,
    ctx: TempCtx,
    service: DescriptorService,
}

fn os_key() -> &'static str {
    Os::current().unwrap().as_str()
}

/// The tokens prove a session, the account beside them does not. A second file
/// goes with them, and a folder comes after them in a restore.
fn descriptor(live: &Path, adapt: impl Fn(&mut Value)) -> Result<Descriptor, DescriptorError> {
    let live = live.to_string_lossy().replace('\\', "/");
    let mut json: Value = serde_json::from_str(&fixture(Path::new(&live))).unwrap();
    let profile = &mut json["os"][os_key()];
    let config = format!("{live}/config.json");
    profile["state"] = serde_json::json!({
        "files": [{
            "live": format!("{live}/extra.dat"), "snapshot": "extra.dat", "clearOnSetup": true,
        }],
        "jsonMembers": [
            {
                "live": config, "snapshot": "tokens.json",
                "members": ["oauth:v2", "oauth.v1"],
                "snapshotMarker": true, "clearOnSetup": true,
            },
            {
                "live": config, "snapshot": "account.json",
                "members": ["lastAccount"], "clearOnSetup": true,
            },
        ],
        "directories": [{ "live": format!("{live}/store"), "snapshot": "store" }],
    });
    adapt(profile);
    Descriptor::parse("test", &json.to_string())
}

fn pc(tag: &str, adapt: impl Fn(&mut Value)) -> Pc {
    let root = scratch(tag);
    let live = root.join("live");
    fs::create_dir_all(live.join("store")).unwrap();
    let descriptor = descriptor(&live, adapt).unwrap();
    Pc {
        file: live.join("config.json"),
        ctx: TempCtx { root: root.clone() },
        service: DescriptorService::new(descriptor, DescriptorOrigin::Embedded),
        root,
    }
}

fn settings(launches: u32, session: &str) -> String {
    format!("{{\n  \"locale\": \"fr\",{session}\n  \"launches\": {launches},\n  \"window\": {{ \"x\": 1.50 }}\n}}\n")
}

fn session_of(id: &str) -> String {
    format!("\n  \"oauth:v2\": {{ \"t\": \"token-{id}\" }},\n  \"lastAccount\": \"{id}\",")
}

impl Pc {
    fn live(&self) -> String {
        fs::read_to_string(&self.file).unwrap()
    }

    fn sign_in(&self, launches: u32, id: &str) {
        fs::write(&self.file, settings(launches, &session_of(id))).unwrap();
        fs::write(self.file.with_file_name("extra.dat"), id).unwrap();
        fs::write(self.file.with_file_name("store").join("data"), id).unwrap();
    }

    fn extra(&self) -> Option<String> {
        fs::read_to_string(self.file.with_file_name("extra.dat")).ok()
    }

    fn capture(&self, id: &str) -> Result<(), String> {
        self.service.save_snapshot(&self.ctx, id)
    }

    fn snapshot(&self, id: &str, name: &str) -> PathBuf {
        let dir = self.service.snapshot_root(&self.ctx, id).unwrap();
        dir.join(name)
    }

    /// What the restore left beside the live files.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.file.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

const WHOLE: [&str; 3] = ["config.json", "extra.dat", "store"];

#[test]
fn a_switch_brings_the_session_back_and_no_other_setting() {
    let _serial = config_guard();
    let pc = pc("members-switch", |_| {});
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();

    let stored = fs::read(pc.snapshot("aaaa1111", "tokens.json")).unwrap();
    assert!(!String::from_utf8_lossy(&stored).contains("token-"));
    let opened = read_decrypted_bytes(&pc.snapshot("aaaa1111", "tokens.json")).unwrap();
    assert_eq!(
        String::from_utf8(opened).unwrap(),
        r#"{"oauth:v2":{ "t": "token-aaaa1111" }}"#
    );

    pc.sign_in(7, "bbbb2222");
    pc.service.restore_snapshot(&pc.ctx, "aaaa1111").unwrap();
    assert_eq!(pc.live(), settings(7, &session_of("aaaa1111")));
    assert_eq!(pc.names(), WHOLE);
}

#[test]
fn members_the_account_does_not_have_leave_the_live_file() {
    let _serial = config_guard();
    let pc = pc("members-absent", |_| {});
    fs::write(&pc.file, settings(1, "\n  \"oauth.v1\": \"old\",")).unwrap();
    pc.capture("aaaa1111").unwrap();
    pc.sign_in(7, "bbbb2222");
    pc.service.restore_snapshot(&pc.ctx, "aaaa1111").unwrap();
    assert_eq!(
        pc.live(),
        "{\n  \"locale\": \"fr\",\n  \"launches\": 7,\n  \"window\": { \"x\": 1.50 },\n  \"oauth.v1\": \"old\"\n}\n"
    );

    // Kept apart when the descriptor says that a missing one proves nothing.
    let kept = |profile: &mut Value| {
        profile["state"]["jsonMembers"][1]["clearSnapshotWhenSourceMissing"] = false.into();
    };
    let pc = self::pc("members-kept", kept);
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();
    fs::write(&pc.file, settings(2, "\n  \"oauth:v2\": 5,")).unwrap();
    pc.capture("aaaa1111").unwrap();
    let account = read_decrypted_bytes(&pc.snapshot("aaaa1111", "account.json")).unwrap();
    assert_eq!(account, br#"{"lastAccount":"aaaa1111"}"#);
}

#[test]
fn a_file_the_launcher_has_not_written_yet_is_made_of_the_members() {
    let _serial = config_guard();
    let pc = pc("members-no-file", |_| {});
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();
    fs::remove_file(&pc.file).unwrap();
    pc.service.restore_snapshot(&pc.ctx, "aaaa1111").unwrap();
    assert_eq!(
        pc.live(),
        r#"{"oauth:v2":{ "t": "token-aaaa1111" },"lastAccount":"aaaa1111"}"#
    );
}

#[test]
fn a_file_that_is_not_json_stops_everything_before_a_change() {
    let _serial = config_guard();
    let pc = pc("members-broken", |_| {});
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();
    pc.sign_in(7, "bbbb2222");
    let broken = "{ \"oauth:v2\": \"token-secret\", ";
    fs::write(&pc.file, broken).unwrap();

    let runtime = pc.service.runtime(&pc.ctx).unwrap();
    for (what, result) in [
        ("capture", pc.capture("bbbb2222")),
        ("restore", pc.service.restore_snapshot(&pc.ctx, "aaaa1111")),
        ("clear", pc.service.clear_live_state(&pc.ctx, &runtime)),
    ] {
        let error = result.expect_err(what);
        assert!(error.contains("not valid JSON"), "{what}");
        assert!(!error.contains("token-secret"), "{what}");
        assert_eq!(pc.live(), broken, "{what}");
        assert_eq!(pc.extra().as_deref(), Some("bbbb2222"), "{what}");
        assert_eq!(pc.names(), WHOLE, "{what}");
    }
    let plan = pc.service.plan_switch(&pc.ctx, "aaaa1111").unwrap();
    assert!(plan.warnings.iter().any(|w| w.contains("not valid JSON")));
}

#[test]
fn an_add_takes_the_session_out_and_leaves_the_settings() {
    let _serial = config_guard();
    let pc = pc("members-setup", |_| {});
    pc.sign_in(3, "aaaa1111");
    let runtime = pc.service.runtime(&pc.ctx).unwrap();
    pc.service.clear_live_state(&pc.ctx, &runtime).unwrap();
    assert_eq!(pc.live(), settings(3, ""));
    assert_eq!(pc.extra(), None);
}

#[test]
fn a_marker_whose_members_say_nothing_is_no_session() {
    let _serial = config_guard();
    let pc = pc("members-marker", |_| {});
    let signed_out =
        "\n  \"oauth:v2\": {},\n  \"oauth.v1\": \"\",\n  \"lastAccount\": \"aaaa1111\",";
    fs::write(&pc.file, settings(1, signed_out)).unwrap();
    pc.capture("aaaa1111").unwrap();
    assert!(!pc.service.snapshot_has_content(&pc.ctx, "aaaa1111"));
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();
    assert!(pc.service.snapshot_has_content(&pc.ctx, "aaaa1111"));
}

#[test]
fn a_restore_cut_at_any_step_gives_the_whole_file_back() {
    let _serial = config_guard();
    let pc = pc("members-cut", |_| {});
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();
    pc.sign_in(7, "bbbb2222");
    // Three steps: the extra file, the settings file, the folder.
    for step in 0..=3 {
        *pc.service.probes.power_cut_at.lock().unwrap() = Some(step);
        let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pc.service.restore_snapshot(&pc.ctx, "aaaa1111")
        }));
        assert!(cut.is_err(), "cut {step}");
        *pc.service.probes.power_cut_at.lock().unwrap() = None;
        if step == 2 {
            assert_eq!(pc.live(), settings(7, &session_of("aaaa1111")));
        }
        pc.service.undo_interrupted_restore(&pc.ctx).unwrap();
        assert_eq!(
            pc.live(),
            settings(7, &session_of("bbbb2222")),
            "cut {step}"
        );
        assert_eq!(pc.extra().as_deref(), Some("bbbb2222"), "cut {step}");
        assert_eq!(pc.names(), WHOLE, "cut {step}");
    }
}

#[test]
fn the_plan_names_the_members_and_not_the_whole_file() {
    let _serial = config_guard();
    let pc = pc("members-plan", |_| {});
    pc.sign_in(1, "aaaa1111");
    let mut plan = pc.service.plan_switch(&pc.ctx, "aaaa1111").unwrap();
    pc.service.plan_setup_clear(&pc.ctx, &mut plan);
    let target = format!(r#"{} ["oauth:v2","oauth.v1"]"#, pc.file.display());
    for action in [PlanAction::Restore, PlanAction::Delete] {
        assert!(
            plan.steps
                .iter()
                .any(|step| step.action == action && step.target == target),
            "{action:?}: {:?}",
            plan.steps
        );
    }
    let whole = pc.file.display().to_string();
    assert!(plan.steps.iter().all(|step| step.target != whole));
}

#[test]
fn the_id_may_be_one_of_the_members() {
    let _serial = config_guard();
    let named = |key: &str| {
        let key = key.to_string();
        move |profile: &mut Value| {
            let config = profile["state"]["jsonMembers"][0]["live"].clone();
            profile["identity"]["source"] =
                serde_json::json!({ "kind": "jsonFile", "path": config, "key": key });
            profile["identity"]["current"] = "identity".into();
        }
    };
    let pc = pc("members-id", named("lastAccount"));
    pc.sign_in(1, "aaaa1111");
    assert_eq!(
        pc.service.current_account_id(&pc.ctx).as_deref(),
        Some("aaaa1111")
    );
    assert!(add_clears_identity(pc.service.profile().unwrap()));

    // One a switch leaves behind would name the account that left.
    let error = descriptor(&pc.root.join("live"), named("locale")).unwrap_err();
    assert_eq!(error.field, format!("os.{}.identity.source.path", os_key()));
}

#[test]
fn a_member_belongs_to_one_item_and_its_file_to_no_other_kind() {
    let live = std::env::temp_dir().join("accshift-members-schema");
    let refused = |adapt: fn(&mut Value)| {
        let field = descriptor(&live, adapt).unwrap_err().field;
        field.replace(&format!("os.{}.state.jsonMembers", os_key()), "")
    };
    assert_eq!(
        refused(|p| p["state"]["jsonMembers"][1]["members"] =
            serde_json::json!(["lastAccount", "oauth:v2"])),
        "[1].members[1]"
    );
    assert_eq!(
        refused(|p| p["state"]["jsonMembers"][0]["members"] = serde_json::json!([])),
        "[0].members"
    );
    // A name with a star takes in what another item holds.
    assert_eq!(
        refused(|p| p["state"]["jsonMembers"][1]["members"] = serde_json::json!(["oauth:*"])),
        "[1].members[0]"
    );
    assert_eq!(
        refused(|p| p["state"]["jsonMembers"][0]["members"] = serde_json::json!(["*"])),
        "[0].members"
    );
    assert_eq!(
        refused(|p| p["state"]["files"][0]["live"] = p["state"]["jsonMembers"][0]["live"].clone()),
        "[0].live"
    );
    let error = descriptor(&live, |p| {
        p["state"]["jsonMembers"][0]["member"] = "x".into();
    });
    let error = error.unwrap_err();
    assert!(error.problem.contains("unknown field `member`"), "{error}");
}

/// `path` as a descriptor writes it.
fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// Regression: the second item missed what the first one had prepared for the
// same file. The live file became a mix of two accounts, and so did its copy.
#[test]
fn two_items_of_one_file_write_its_place_the_same_way() {
    let live = std::env::temp_dir().join("accshift-members-schema");
    let error = descriptor(&live, |profile| {
        let other = format!("{}/Config.json", slashes(&live));
        profile["state"]["jsonMembers"][1]["live"] = other.into();
    })
    .unwrap_err();
    assert_eq!(
        error.field,
        format!("os.{}.state.jsonMembers[1].live", os_key())
    );
    assert!(error.problem.contains("jsonMembers[0]"), "{error}");
}

#[test]
fn a_file_a_folder_of_the_state_holds_is_refused() {
    let live = std::env::temp_dir()
        .join("accshift-members-schema")
        .join("live");
    let at = slashes(&live);
    let folder = |live: Value| serde_json::json!([{ "live": live, "snapshot": "store" }]);
    for (list, taken) in [
        ("directories", folder(at.clone().into())),
        (
            "directories",
            folder(serde_json::json!([
                format!("{at}/a"),
                format!("{at}/CONFIG.json")
            ])),
        ),
        ("caches", serde_json::json!([format!("{at}/")])),
    ] {
        let refused = descriptor(&live, |profile| {
            profile["roots"]["files"] = serde_json::json!([slashes(live.parent().unwrap())]);
            profile["state"][list] = taken.clone();
        });
        let error = refused.expect_err(list);
        assert_eq!(
            error.field,
            format!("os.{}.state.jsonMembers[0].live", os_key()),
            "{error}"
        );
    }
}

/// Leads to the live folder, which nothing in the text of a descriptor says.
const VARIABLE: &str = if cfg!(windows) {
    "LOCALAPPDATA"
} else {
    "HOME"
};

#[test]
fn one_file_reached_through_two_variables_stops_everything_before_a_change() {
    let _serial = config_guard();
    for what in ["jsonMembers", "files", "directories", "caches"] {
        let mut pc = pc("members-variables", |profile| {
            let live = PathBuf::from(profile["roots"]["files"][0].as_str().unwrap());
            let above = live.parent().unwrap();
            let name = above.file_name().unwrap().to_string_lossy();
            let root = format!("${{{VARIABLE}}}/{name}");
            // Windows does not tell letter cases apart.
            let file = if cfg!(windows) {
                "CONFIG.json"
            } else {
                "config.json"
            };
            let state = &mut profile["state"];
            match what {
                "jsonMembers" => state[what][1]["live"] = format!("{root}/live/{file}").into(),
                "files" => state[what][0]["live"] = format!("{root}/live/{file}").into(),
                "directories" => state[what][0]["live"] = format!("{root}/live").into(),
                _ => state[what] = serde_json::json!([format!("{root}/live")]),
            }
            profile["roots"]["files"] = serde_json::json!([slashes(above), root]);
        });
        let above = pc.root.parent().unwrap().to_string_lossy().into_owned();
        let replaced = service(&pc.root);
        pc.service =
            std::mem::replace(&mut pc.service, replaced).with_environment([(VARIABLE, above)]);

        // Captured before the descriptor went wrong.
        let right = descriptor(&pc.root.join("live"), |_| {}).unwrap();
        pc.sign_in(1, "aaaa1111");
        DescriptorService::new(right, DescriptorOrigin::Embedded)
            .save_snapshot(&pc.ctx, "aaaa1111")
            .unwrap();
        pc.sign_in(7, "bbbb2222");
        config_bridge::set_current_account(&pc.ctx, "gog", "bbbb2222").unwrap();

        let said = format!("`state.{what}`");
        let plan = pc.service.plan_switch(&pc.ctx, "aaaa1111").unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains(&said)), "{what}");
        for (asked, result) in [
            ("capture", pc.capture("bbbb2222")),
            ("restore", pc.service.restore_snapshot(&pc.ctx, "aaaa1111")),
            ("add", begin(&pc.service, &pc.ctx).map(|_| ())),
        ] {
            let error = result.expect_err(&format!("{what}, {asked}"));
            assert!(error.contains(&said), "{what}, {asked}");
        }
        assert_eq!(pc.live(), settings(7, &session_of("bbbb2222")), "{what}");
        assert_eq!(pc.extra().as_deref(), Some("bbbb2222"), "{what}");
        assert_eq!(pc.names(), WHOLE, "{what}");
        assert!(!pc.snapshot("bbbb2222", "").exists(), "{what}");
        assert_eq!(
            config_bridge::current_account(&pc.ctx, "gog").as_deref(),
            Some("bbbb2222"),
            "{what}"
        );
    }
}

/// The copy of another account takes the mode of the live file from the moment
/// it is prepared, and is the owner's alone when there is no live file.
#[cfg(unix)]
#[test]
fn a_restored_file_is_readable_by_whoever_could_read_the_live_one() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = config_guard();
    let pc = pc("members-mode", |_| {});
    pc.sign_in(1, "aaaa1111");
    pc.capture("aaaa1111").unwrap();
    let live = pc.file.parent().unwrap().to_path_buf();
    let mode = |name: &str| {
        let meta = fs::metadata(live.join(name)).unwrap();
        meta.permissions().mode() & 0o777
    };
    for (config, extra) in [
        (Some(0o600), Some(0o640)),
        (Some(0o644), None),
        (None, None),
    ] {
        pc.sign_in(7, "bbbb2222");
        for (name, asked) in [("config.json", config), ("extra.dat", extra)] {
            match asked {
                Some(asked) => {
                    fs::set_permissions(live.join(name), fs::Permissions::from_mode(asked)).unwrap()
                }
                None => fs::remove_file(live.join(name)).unwrap(),
            }
        }
        // Ready, and nothing live touched yet.
        *pc.service.probes.power_cut_at.lock().unwrap() = Some(0);
        let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pc.service.restore_snapshot(&pc.ctx, "aaaa1111")
        }));
        assert!(cut.is_err());
        *pc.service.probes.power_cut_at.lock().unwrap() = None;
        let wanted = [config.unwrap_or(0o600), extra.unwrap_or(0o600)];
        let ready =
            ["config.json", "extra.dat"].map(|n| mode(&format!("{n}.accshift-restore-tmp")));
        assert_eq!(ready, wanted);
        pc.service.undo_interrupted_restore(&pc.ctx).unwrap();

        pc.service.restore_snapshot(&pc.ctx, "aaaa1111").unwrap();
        assert_eq!(["config.json", "extra.dat"].map(mode), wanted);
    }
}
