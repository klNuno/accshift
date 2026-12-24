//! Launchers that write the account id in a file of their session.

use super::super::super::schema::Charset;
use super::*;

const SOURCES: [&str; 2] = ["jsonFile", "iniFile"];

/// The fixture, its id read from a file captured with the session.
fn service(live: &Path, kind: &str) -> DescriptorService {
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
    let descriptor = Descriptor::parse("test", &value.to_string()).unwrap();
    DescriptorService::new(descriptor, DescriptorOrigin::Embedded)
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
