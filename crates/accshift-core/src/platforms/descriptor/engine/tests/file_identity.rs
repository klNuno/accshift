//! Launchers that write the account id in a file of their session.

use super::super::super::schema::Charset;
use super::*;

const SOURCES: [&str; 2] = ["jsonFile", "iniFile"];

/// The fixture, its id read from a file captured with the session.
fn service(live: &Path, kind: &str) -> DescriptorService {
    let descriptor = Descriptor::parse("test", &described(live, kind).to_string()).unwrap();
    DescriptorService::new(descriptor, DescriptorOrigin::Embedded)
}

/// The same, replaced by the launcher whose binary is `next.exe` in `root`. That
/// one keeps its session in `next`.
fn replaced_service(root: &Path, live: &Path, next: &Path, kind: &str) -> DescriptorService {
    let mut value = described(live, kind);
    let theirs = described(next, kind);
    let folder = |os: &str| match os {
        "windows" => "LOCALAPPDATA",
        _ => "HOME",
    };
    let executable = |os: &str, name: &str| {
        let template = format!("${{{}}}/{name}", folder(os));
        let candidates = serde_json::json!([{ "kind": "path", "template": template }]);
        serde_json::json!({ "fileName": name, "candidates": candidates })
    };
    for (os, profile) in value["os"].as_object_mut().unwrap() {
        let mut next = theirs["os"][os].clone();
        for list in ["files", "directories"] {
            for item in next["state"][list].as_array_mut().unwrap() {
                let name = format!("next-{}", item["snapshot"].as_str().unwrap());
                item["snapshot"] = name.into();
            }
        }
        next["executable"] = executable(os, "next.exe");
        profile["executable"] = executable(os, "first.exe");
        profile["successor"] = next;
    }
    let descriptor = Descriptor::parse("test", &value.to_string()).unwrap();
    DescriptorService::new(descriptor, DescriptorOrigin::Embedded)
        .with_environment([(folder(std::env::consts::OS), root.display().to_string())])
}

fn described(live: &Path, kind: &str) -> Value {
    let mut value: Value = serde_json::from_str(&fixture(live)).unwrap();
    let live = live.display().to_string().replace('\\', "/");
    let path = format!("{live}/account");
    let source = match kind {
        "jsonFile" => serde_json::json!({ "kind": kind, "path": path, "key": "user.id" }),
        _ => serde_json::json!({ "kind": kind, "path": path, "section": "User", "key": "Id" }),
    };
    for profile in value["os"].as_object_mut().unwrap().values_mut() {
        profile["identity"] = serde_json::json!({
            "source": source,
            "format": { "charset": "digits", "maxLength": 12, "minLength": 4 },
            "current": "identity",
        });
        profile["state"]["files"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({ "live": path, "snapshot": "account", "clearOnSetup": true }));
        profile["state"]["captureWhen"] =
            serde_json::json!([{ "kind": "pathNonEmpty", "path": format!("{live}/session.json") }]);
        profile["setup"]["trigger"] = serde_json::json!([{ "kind": "newIdentity" }]);
    }
    value
}

fn sign_in(live: &Path, kind: &str, id: &str) {
    fs::create_dir_all(live.join("auth")).unwrap();
    fs::write(live.join("session.json"), format!("session of {id}")).unwrap();
    fs::write(live.join("auth/token"), format!("token of {id}")).unwrap();
    let text = match kind {
        "jsonFile" => format!(r#"{{"user":{{"id":{id},"name":"someone"}}}}"#),
        _ => format!("; Id=9999\r\n[Other]\r\nId=8888\r\n[User]\r\nId = {id}\r\n"),
    };
    fs::write(live.join("account"), text).unwrap();
}

#[test]
fn accounts_named_by_a_file_come_back_in_turn() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch(&format!("file-id-{kind}"));
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = service(&live, kind);
        for id in ["1111", "2222"] {
            sign_in(&live, kind, id);
            service.capture_current_account(&ctx).unwrap();
        }
        for id in ["1111", "2222", "1111"] {
            service.switch(&ctx, id).unwrap();
            assert_eq!(service.current_account_id(&ctx).as_deref(), Some(id));
            assert_eq!(
                fs::read_to_string(live.join("session.json")).unwrap(),
                format!("session of {id}")
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_forgotten_account_signed_in_again_is_added() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch(&format!("file-id-again-{kind}"));
        let live = root.join("live");
        let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
        let service = service(&live, kind);
        sign_in(&live, kind, "1111");
        service.capture_current_account(&*ctx).unwrap();
        service.forget(&*ctx, "1111").unwrap();

        let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
        sign_in(&live, kind, "1111");
        let status = service
            .get_setup_status(ctx.clone(), &started.setup_id)
            .unwrap();
        assert_eq!(
            (status.state.as_str(), status.account_id.as_str()),
            ("ready", "1111")
        );
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_session_the_file_does_not_name_is_not_replaced() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch(&format!("file-id-none-{kind}"));
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = service(&live, kind);
        sign_in(&live, kind, "1111");
        service.capture_current_account(&ctx).unwrap();
        // Too short for the declared format.
        sign_in(&live, kind, "22");

        assert_eq!(service.current_account_id(&ctx), None);
        let error = service.switch(&ctx, "1111").unwrap_err();
        assert!(error.contains("could not find all of the session"));
        assert_eq!(
            fs::read_to_string(live.join("session.json")).unwrap(),
            "session of 22"
        );
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn a_json_id_is_read_only_when_it_is_exact() {
    let _config = config_guard();
    let root = scratch("file-id-exact");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let mut service = service(&live, "jsonFile");
    for profile in service.descriptor.os.values_mut() {
        profile.identity.format.charset = Charset::Alphanumeric;
        profile.identity.format.max_length = 32;
    }
    for (id, read) in [
        ("76561198000000001", Some("76561198000000001")),
        ("\"0042ab\"", Some("0042ab")),
        // Past what a number can hold, two accounts would read the same.
        ("100000000000000000000", None),
        ("true", None),
        ("null", None),
        ("{\"a\":1}", None),
        ("", None),
    ] {
        sign_in(&live, "jsonFile", id);
        assert_eq!(service.current_account_id(&ctx).as_deref(), read, "{id}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_ini_file_without_sections_is_read_too() {
    let text = "\u{feff}user = 1111\n[User]\nuser=2222\n";
    assert_eq!(
        session::ini_value(text, "", "user").as_deref(),
        Some("1111")
    );
    assert_eq!(
        session::ini_value(text, "user", "user").as_deref(),
        Some("2222")
    );
}

/// The service, with or without what tells that there is a session.
fn gated(live: &Path, kind: &str, gate: bool, adopts: bool) -> DescriptorService {
    let mut service = service(live, kind);
    for profile in service.descriptor.os.values_mut() {
        profile.setup.adopt_signed_in = adopts;
        if !gate {
            profile.state.capture_when.clear();
        }
    }
    service
}

/// Neither an add nor a switch goes on, and the session stays.
fn assert_stops(service: &DescriptorService, ctx: &dyn AppContext, live: &Path, case: &str) {
    let files =
        || ["account", "session.json", "auth/token"].map(|file| fs::read(live.join(file)).ok());
    let before = files();
    for switches in [false, true] {
        let error = if switches {
            service.switch(ctx, LISTED).err()
        } else {
            service.begin(ctx).err()
        };
        let case = format!("{case}, switches {switches}");
        let said = error.as_deref().and_then(unnamed_sign_in);
        assert_eq!(said, Some("Test Launcher"), "{case}: {error:?}");
        assert!(error.unwrap().ends_with("Do not sign out there."), "{case}");
        assert!(files() == before, "{case}: the session changed");
    }
}

/// An account to switch to.
const LISTED: &str = "9999";

fn list_one(service: &DescriptorService, ctx: &dyn AppContext, live: &Path, kind: &str) {
    sign_in(live, kind, LISTED);
    service.capture_current_account(ctx).unwrap();
    assert!(service.has_snapshot(ctx, LISTED));
}

/// The sign-in is somewhere the descriptor does not look.
#[test]
fn an_id_with_no_session_beside_it_stops_an_add_and_a_switch() {
    let _config = config_guard();
    for kind in SOURCES {
        for (gate, adopts) in [(true, true), (true, false), (false, true), (false, false)] {
            let case = format!("{kind}, gate {gate}, adopts {adopts}");
            let root = scratch("file-id-alone");
            let live = root.join("live");
            let ctx = TempCtx { root: root.clone() };
            let service = gated(&live, kind, gate, adopts);
            let lose_the_session = || {
                fs::remove_file(live.join("session.json")).unwrap();
                fs::remove_dir_all(live.join("auth")).unwrap();
            };
            list_one(&service, &ctx, &live, kind);
            sign_in(&live, kind, "1111");
            lose_the_session();
            assert_stops(&service, &ctx, &live, &case);
            assert!(!service.snapshot_root(&ctx, "1111").unwrap().exists());

            // Signed back in, then out: the account has its capture. What is
            // left goes only when nothing tells whether there is a session.
            for switches in [true, false] {
                sign_in(&live, kind, "1111");
                service.capture_current_account(&ctx).unwrap();
                assert!(service.snapshot_has_content(&ctx, "1111"), "{case}");
                lose_the_session();
                if switches {
                    service.switch(&ctx, LISTED).unwrap();
                    continue;
                }
                let status = service.begin(&ctx).unwrap();
                assert_eq!(status.state, "waiting_for_client", "{case}");
                assert_eq!(live.join("account").exists(), gate, "{case}");
            }
        }
    }
}

#[test]
fn a_session_with_no_id_stops_an_add_and_a_switch() {
    let _config = config_guard();
    for kind in SOURCES {
        for gate in [true, false] {
            let root = scratch("file-id-missing");
            let live = root.join("live");
            let ctx = TempCtx { root: root.clone() };
            let service = gated(&live, kind, gate, true);
            list_one(&service, &ctx, &live, kind);
            // Too short for the declared format.
            sign_in(&live, kind, "22");
            assert_stops(&service, &ctx, &live, &format!("{kind}, gate {gate}"));
        }
    }
}

/// Both the id and what tells that there is a session are somewhere else: what
/// an add would erase may be that session.
#[test]
fn an_add_erases_nothing_when_it_sees_neither_an_id_nor_a_session() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch("file-id-unseen");
        let live = root.join("live");
        let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
        let service = gated(&live, kind, true, true);
        list_one(&service, &*ctx, &live, kind);
        sign_in(&live, kind, "22");
        fs::remove_file(live.join("session.json")).unwrap();

        let mut plan = DryRunPlan::new("gog", "setup", "");
        service.plan_setup_clear(&*ctx, &mut plan);
        assert!(plan.steps.is_empty(), "{kind}: {:?}", plan.steps);
        let started = service.begin(&*ctx).unwrap();
        assert_eq!(started.state, "waiting_for_client", "{kind}");
        let token = fs::read_to_string(live.join("auth/token"));
        assert_eq!(token.unwrap(), "token of 22", "{kind}: erased");
        assert!(live.join("account").exists(), "{kind}");

        // It was only a launcher with nobody signed in.
        sign_in(&live, kind, "2222");
        let status = service
            .get_setup_status(ctx.clone(), &started.setup_id)
            .unwrap();
        assert_eq!(
            (status.state.as_str(), status.account_id.as_str()),
            ("ready", "2222"),
            "{kind}"
        );
    }
}

/// The recorded account is not said to have signed in: its own session would be
/// lost under that one.
#[test]
fn a_session_with_no_id_is_not_filed_under_the_recorded_account() {
    let _config = config_guard();
    for kind in SOURCES {
        for gate in [true, false] {
            let root = scratch("file-id-recorded");
            let live = root.join("live");
            let ctx = TempCtx { root: root.clone() };
            let mut service = gated(&live, kind, gate, true);
            for profile in service.descriptor.os.values_mut() {
                profile.identity.current = CurrentSource::Config;
            }
            list_one(&service, &ctx, &live, kind);
            config_bridge::set_current_account(&ctx, "gog", LISTED).unwrap();
            sign_in(&live, kind, "22");
            assert_stops(&service, &ctx, &live, &format!("{kind}, gate {gate}"));
            let capture = service.snapshot_root(&ctx, LISTED).unwrap();
            let session = snapshot_crypto::read_decrypted_bytes(&capture.join("session.json"));
            assert_eq!(session.unwrap(), format!("session of {LISTED}").as_bytes());
        }
    }
}

/// A session file as an OpenAI app writes it. Its ID token names the account.
fn write_token(live: &Path, claims: Value) {
    use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
    let part = |value: Value| BASE64_URL_SAFE_NO_PAD.encode(value.to_string());
    let token = [part(serde_json::json!({ "alg": "RS256" })), part(claims)].join(".");
    let session = serde_json::json!({ "tokens": { "id_token": token + ".signature" } });
    fs::write(live.join("session.json"), session.to_string()).unwrap();
}

#[test]
fn an_account_goes_by_the_address_in_its_token() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch(&format!("file-id-name-{kind}"));
        let live = root.join("live");
        let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
        let mut service = service(&live, kind);
        for profile in service.descriptor.os.values_mut() {
            let mut files = profile.state.files.iter();
            let session = files.find(|item| item.snapshot == "session.json").unwrap();
            profile.identity.name = vec![NameSource::JsonFile {
                path: session.live.clone(),
                key: "tokens.id_token".into(),
                claim: "email".into(),
            }];
        }
        let labels = || {
            let accounts = service.read_accounts(&*ctx).unwrap().into_iter();
            let mut labels: Vec<_> = accounts.map(|a| (a.account_id, a.label)).collect();
            labels.sort();
            labels
        };
        let email = |who: &str| serde_json::json!({ "email": format!("{who}@example.com") });
        sign_in(&live, kind, "1111");
        assert_eq!(labels(), [("1111".into(), String::new())]);
        write_token(&live, email("ada"));
        assert_eq!(labels(), [("1111".into(), "ada@example.com".into())]);

        // Stored before the address was known, with the id for a name.
        service.capture_current_account(&*ctx).unwrap();
        config_bridge::set_label(&*ctx, "gog", "1111", "1111").unwrap();
        let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
        sign_in(&live, kind, "2222");
        write_token(&live, email("bob"));
        let status = service
            .get_setup_status(ctx.clone(), &started.setup_id)
            .unwrap();
        assert_eq!(status.account_display_name, "bob@example.com");
        assert!(!status.already_listed);
        let named = |ada: &str| {
            [
                ("1111".to_string(), ada.to_string()),
                ("2222".to_string(), "bob@example.com".to_string()),
            ]
        };
        assert_eq!(labels(), named("ada@example.com"), "read in its copy");
        config_bridge::set_label(&*ctx, "gog", "1111", "Work").unwrap();
        assert_eq!(labels(), named("Work"));

        // Nothing that fits on a line, or that a token does not say.
        config_bridge::set_label(&*ctx, "gog", "2222", "").unwrap();
        for claims in [
            serde_json::json!({ "email": 12, "name": "Bob" }),
            serde_json::json!({ "email": "bob@example.com\nsecond line" }),
            serde_json::json!({ "email": "b".repeat(255) }),
            serde_json::json!(["email"]),
        ] {
            write_token(&live, claims);
            service.save_snapshot(&*ctx, "2222").unwrap();
            assert_eq!(labels()[1].1, "");
        }
        let _ = fs::remove_dir_all(&root);
    }
}

fn copies(service: &DescriptorService, ctx: &dyn AppContext) -> Vec<(String, bool)> {
    let accounts = service.read_accounts(ctx).unwrap().into_iter();
    let mut copies: Vec<_> = accounts
        .map(|account| (account.account_id, account.snapshot_saved))
        .collect();
    copies.sort();
    copies
}

// Regression: the launcher's own id puts the account in the list, and picking
// it there only said that it had no copy.
#[test]
fn the_account_that_is_signed_in_is_kept_when_it_is_picked() {
    let _config = config_guard();
    for kind in SOURCES {
        for close_first in [true, false] {
            let root = scratch(&format!("file-id-pick-{kind}-{close_first}"));
            let live = root.join("live");
            let ctx = TempCtx { root: root.clone() };
            let mut service = service(&live, kind);
            for profile in service.descriptor.os.values_mut() {
                profile.close.before_capture = close_first;
            }
            sign_in(&live, kind, "1111");
            assert_eq!(copies(&service, &ctx), [("1111".into(), false)]);

            // The plan says the same, and what comes back is what it takes.
            let plan = service.plan_switch(&ctx, "1111").unwrap();
            let failing = |warning: &String| warning.contains("No snapshot");
            assert!(!plan.warnings.iter().any(failing), "{:?}", plan.warnings);
            let session = live.join("session.json").display().to_string();
            let back = plan.steps.iter().find(|step| {
                step.action == PlanAction::Restore && Path::new(&step.target) == Path::new(&session)
            });
            assert_eq!(back.unwrap().note, "from the capture above");

            service.switch(&ctx, "1111").unwrap();
            assert_eq!(copies(&service, &ctx), [("1111".into(), true)]);
            assert_eq!(launches(&service), 1);
            let session = || fs::read_to_string(live.join("session.json")).unwrap();
            assert_eq!(session(), "session of 1111");

            // It comes back like any other from then on.
            sign_in(&live, kind, "2222");
            service.switch(&ctx, "1111").unwrap();
            assert_eq!(session(), "session of 1111");
            assert_eq!(
                copies(&service, &ctx),
                [("1111".into(), true), ("2222".into(), true)]
            );
            let _ = fs::remove_dir_all(&root);
        }
    }
}

#[test]
fn an_account_with_no_copy_is_refused_unless_its_session_is_there() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch(&format!("file-id-pick-refused-{kind}"));
        let live = root.join("live");
        let ctx = TempCtx { root: root.clone() };
        let service = service(&live, kind);
        let refused = |id: &str| {
            let error = service.switch(&ctx, id).unwrap_err();
            assert!(error.starts_with("No auth snapshot found for account"));
            let plan = service.plan_switch(&ctx, id).unwrap();
            assert!(plan.warnings[0].ends_with("the switch would fail here."));
            assert_eq!(launches(&service), 0);
        };
        sign_in(&live, kind, "1111");
        refused("2222");
        assert_eq!(copies(&service, &ctx), [("1111".into(), false)]);

        // Signed out: the file still names the account.
        fs::remove_file(live.join("session.json")).unwrap();
        refused("1111");
        assert_eq!(copies(&service, &ctx), [("1111".into(), false)]);
        let _ = fs::remove_dir_all(&root);
    }
}

// Regression: a browser signs back in to the account it knows, without asking,
// and the add waited for another one for ever.
#[test]
fn an_add_ends_when_a_listed_account_signs_in_again() {
    let _config = config_guard();
    for kind in SOURCES {
        for again in ["1111", "2222"] {
            let root = scratch(&format!("file-id-same-{kind}-{again}"));
            let live = root.join("live");
            let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
            let service = service(&live, kind);
            for id in ["1111", "2222"] {
                sign_in(&live, kind, id);
                service.capture_current_account(&*ctx).unwrap();
            }
            config_bridge::set_label(&*ctx, "gog", again, "Work").unwrap();

            let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
            let poll = || {
                service
                    .get_setup_status(ctx.clone(), &started.setup_id)
                    .unwrap()
            };
            assert_eq!(poll().state, "waiting_for_client");
            sign_in(&live, kind, again);
            fs::write(live.join("session.json"), "a newer session").unwrap();
            let status = poll();
            assert_eq!(status.state, "ready");
            assert_eq!(status.account_id, again);
            assert_eq!(status.account_display_name, "Work");
            assert!(status.already_listed);
            assert_eq!(
                copies(&service, &*ctx),
                [("1111".into(), true), ("2222".into(), true)]
            );

            // The copy is the one of this sign-in.
            sign_in(&live, kind, "3333");
            service.switch(&*ctx, again).unwrap();
            assert_eq!(
                fs::read_to_string(live.join("session.json")).unwrap(),
                "a newer session"
            );
            let _ = fs::remove_dir_all(&root);
        }
    }
}

// The launcher may keep naming the account that signed out.
#[test]
fn an_add_started_signed_out_ends_on_the_same_account() {
    let _config = config_guard();
    for kind in SOURCES {
        let root = scratch(&format!("file-id-out-{kind}"));
        let live = root.join("live");
        let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
        let mut service = service(&live, kind);
        for profile in service.descriptor.os.values_mut() {
            let gate = profile.state.capture_when.clone();
            profile.setup.trigger.extend(gate);
        }
        sign_in(&live, kind, "1111");
        service.capture_current_account(&*ctx).unwrap();
        fs::remove_file(live.join("session.json")).unwrap();

        let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
        let poll = || {
            let polled = service.get_setup_status(ctx.clone(), &started.setup_id);
            let status = polled.unwrap();
            (status.state, status.already_listed)
        };
        assert_eq!(poll(), ("waiting_for_client".into(), false));
        sign_in(&live, kind, "1111");
        assert_eq!(poll(), ("ready".into(), true));
        let _ = fs::remove_dir_all(&root);
    }
}

// Regression: the session was read while the launcher ran and gone once it had
// closed, and the copy that was good was replaced by nothing.
#[test]
fn a_session_that_goes_with_the_launcher_leaves_the_copy_alone() {
    let _config = config_guard();
    // It stays when nothing looks that often.
    const NEVER: usize = usize::MAX;
    for look in (0..6).chain([NEVER]) {
        let root = scratch(&format!("file-id-gone-{look}"));
        let (live, next) = (root.join("live"), root.join("next"));
        let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
        let service = replaced_service(&root, &live, &next, "jsonFile");
        sign_in(&live, "jsonFile", "1111");
        service.capture_current_account(&*ctx).unwrap();
        let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
        sign_in(&live, "jsonFile", "1111");

        let probes = &service.probes;
        probes.looks.store(0, std::sync::atomic::Ordering::SeqCst);
        *probes.at_look.lock().unwrap() = Some(Box::new(move |at| {
            if at == look {
                fs::remove_dir_all(&live).unwrap();
            }
        }));
        let status = service.get_setup_status(ctx.clone(), &started.setup_id);
        assert_eq!(status.unwrap().state == "ready", look == NEVER, "{look}");
        *service.probes.at_look.lock().unwrap() = None;
        assert_eq!(
            copies(&service, &*ctx),
            [("1111".into(), true)],
            "gone at look {look}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}

// A launcher that comes to replace the first one during an add may bring a
// session of its own, which nobody signed in to for this add.
#[test]
fn a_session_the_next_launcher_came_with_does_not_end_an_add() {
    let _config = config_guard();
    for kind in SOURCES {
        for came_signed_in in [true, false] {
            let root = scratch(&format!("file-id-came-{kind}-{came_signed_in}"));
            let (live, next) = (root.join("live"), root.join("next"));
            let binary = root.join("next.exe");
            let ctx: AppCtx = Arc::new(TempCtx { root: root.clone() });
            let service = replaced_service(&root, &live, &next, kind);
            fs::write(&binary, "binary").unwrap();
            sign_in(&next, kind, "1111");
            service.capture_current_account(&*ctx).unwrap();
            fs::remove_file(&binary).unwrap();
            fs::remove_dir_all(&next).unwrap();

            let started = service.begin_setup(ctx.clone(), Value::Null).unwrap();
            let poll = || {
                let polled = service.get_setup_status(ctx.clone(), &started.setup_id);
                let status = polled.unwrap();
                (status.state, status.already_listed)
            };
            let waiting = || ("waiting_for_client".to_string(), false);
            assert_eq!(poll(), waiting());
            fs::write(&binary, "binary").unwrap();
            if came_signed_in {
                sign_in(&next, kind, "1111");
                assert_eq!(poll(), waiting());
                assert_eq!(poll(), waiting());
                sign_in(&next, kind, "2222");
                assert_eq!(poll(), ("ready".into(), false));
            } else {
                assert_eq!(poll(), waiting());
                sign_in(&next, kind, "1111");
                assert_eq!(poll(), ("ready".into(), true));
            }
            let _ = fs::remove_dir_all(&root);
        }
    }
}
