use super::*;

const MINIMAL: &str = r#"{
  "id": "demo",
  "schemaVersion": 1,
  "name": "Demo Launcher",
  "shortName": "Demo",
  "os": {
    "windows": {
      "roots": {
        "files": ["${LOCALAPPDATA}/Demo"],
        "registry": [{ "root": "HKCU", "key": "Software\\Demo" }]
      },
      "detect": { "executableResolves": true },
      "executable": {
        "fileName": "Demo.exe",
        "candidates": [{ "kind": "path", "template": "${ProgramFiles}/Demo/Demo.exe" }]
      },
      "identity": {
        "source": { "kind": "registry", "root": "HKCU", "key": "Software\\Demo", "value": "userId" },
        "format": { "charset": "digits", "maxLength": 32 },
        "current": "identity"
      },
      "state": {
        "files": [{ "live": "${LOCALAPPDATA}/Demo/session.json", "snapshot": "session.json" }]
      },
      "close": { "processes": ["Demo.exe"] },
      "launch": {}
    }
  }
}"#;

fn with_windows(mutate: impl Fn(&mut serde_json::Value)) -> Result<Descriptor, DescriptorError> {
    let mut value: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
    mutate(&mut value);
    Descriptor::parse("test", &value.to_string())
}

#[test]
fn minimal_descriptor_is_accepted() {
    let descriptor = Descriptor::parse("test", MINIMAL).unwrap();
    assert_eq!(descriptor.id, "demo");
    assert!(descriptor.os.contains_key(&Os::Windows));
}

#[test]
fn windows_roots_require_the_resolvers_install_dir_spelling() {
    for name in ["INSTALLDIR", "InstallDir", "installDir"] {
        let result = with_windows(|v| {
            v["os"]["windows"]["roots"]["files"] = serde_json::json!([format!("${{{name}}}/Demo")]);
            v["os"]["windows"]["state"]["files"][0]["live"] =
                serde_json::json!(format!("${{{name}}}/Demo/session.json"));
        });
        if name == "installDir" {
            assert!(result.is_ok());
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.field, "os.windows.roots.files[0]");
            assert!(error.problem.contains(name), "{}", error.problem);
        }
    }
}

#[test]
fn wrong_schema_version_names_the_field_and_the_expectation() {
    let err = with_windows(|v| v["schemaVersion"] = serde_json::json!(2)).unwrap_err();
    assert_eq!(err.field, "schemaVersion");
    assert_eq!(err.problem, "expected 1, found 2");
    assert_eq!(
        err.to_string(),
        "Invalid platform descriptor test: field `schemaVersion` expected 1, found 2"
    );
}

#[test]
fn unknown_field_is_refused_rather_than_ignored() {
    // A typo in a key would otherwise quietly drop the step it describes.
    let err = with_windows(|v| v["os"]["windows"]["lunch"] = serde_json::json!({})).unwrap_err();
    assert!(
        err.problem.contains("unknown field `lunch`"),
        "{}",
        err.problem
    );
}

#[test]
fn state_path_outside_the_declared_roots_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["files"][0]["live"] =
            serde_json::json!("${APPDATA}/Elsewhere/session.json");
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.state.files[0].live");
    assert!(err.problem.contains("declared roots"), "{}", err.problem);
}

#[test]
fn parent_segments_are_refused_in_templates() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["files"][0]["live"] =
            serde_json::json!("${LOCALAPPDATA}/Demo/../../Roaming/session.json");
    })
    .unwrap_err();
    assert!(err.problem.contains("`..`"), "{}", err.problem);
}

#[test]
fn the_folder_of_the_previous_capture_is_not_a_snapshot_name() {
    let error = with_windows(|v| {
        v["os"]["windows"]["state"]["files"][0]["snapshot"] = ".Accshift-Previous".into();
    })
    .unwrap_err();
    assert_eq!(error.field, "os.windows.state.files[0].snapshot");
}

#[test]
fn segments_windows_reads_as_another_path_are_refused() {
    type Edit = fn(&mut serde_json::Value);
    let cases: [(&str, Edit); 10] = [
        ("os.windows.roots.files[0]", |v| {
            v["os"]["windows"]["roots"]["files"][0] = "${USERPROFILE}/.".into();
            v["os"]["windows"]["state"]["files"][0]["live"] =
                "${USERPROFILE}/./session.json".into();
        }),
        ("os.windows.state.caches[0]", |v| {
            v["os"]["windows"]["state"]["caches"] = serde_json::json!(["${LOCALAPPDATA}/Demo/."]);
        }),
        ("os.windows.state.files[0].live", |v| {
            v["os"]["windows"]["state"]["files"][0]["live"] =
                "${LOCALAPPDATA}/Demo/session.json:stream".into();
        }),
        ("os.windows.state.files[0].live[1]", |v| {
            v["os"]["windows"]["state"]["files"][0]["live"] = serde_json::json!([
                "${LOCALAPPDATA}/Demo/session.json",
                "${LOCALAPPDATA}/Demo/old. /session.json"
            ]);
        }),
        ("os.windows.executable.candidates[0].template", |v| {
            v["os"]["windows"]["executable"]["candidates"][0]["template"] =
                "${SystemDrive}/Windows./System32/cmd.exe".into();
        }),
        ("os.windows.executable.candidates[0].template", |v| {
            v["os"]["windows"]["executable"]["candidates"][0]["template"] =
                "${SystemDrive}/Windows /System32/cmd.exe".into();
        }),
        ("os.windows.executable.fileName", |v| {
            v["os"]["windows"]["executable"]["fileName"] = "Demo.exe.".into();
        }),
        ("os.windows.executable.relativeProbes[0]", |v| {
            v["os"]["windows"]["executable"]["relativeProbes"] = serde_json::json!(["bin/."]);
        }),
        ("os.windows.state.files[0].snapshot", |v| {
            v["os"]["windows"]["state"]["files"][0]["snapshot"] = "C:name".into();
        }),
        ("os.windows.state.files[0].snapshot", |v| {
            v["os"]["windows"]["state"]["files"][0]["snapshot"] = "session.".into();
        }),
    ];
    let accepted: Vec<&str> = cases
        .iter()
        .filter(|(field, edit)| {
            !with_windows(edit).is_err_and(|error| {
                error.field == *field && error.problem.contains("end with a dot or a space")
            })
        })
        .map(|(field, _)| *field)
        .collect();
    assert!(accepted.is_empty(), "accepted: {accepted:?}");
}

#[test]
fn ordinary_paths_still_load() {
    // Everything here loaded in 2.0.3.
    for root in [
        "${LOCALAPPDATA}/Demo",
        "${LOCALAPPDATA}/Demo/",
        "${LOCALAPPDATA}\\Demo",
        "${LOCALAPPDATA}//Demo",
        "${APPDATA}/.demo/v1.2",
        "C:/Games/Demo",
    ] {
        let live = format!("{}/session.json", root.trim_end_matches('/'));
        let result = with_windows(|v| {
            v["os"]["windows"]["roots"]["files"][0] = root.into();
            v["os"]["windows"]["state"]["files"][0]["live"] = live.clone().into();
        });
        assert!(result.is_ok(), "{root}: {result:?}");
    }
}

#[test]
fn only_windows_paths_refuse_those_segments() {
    // Loaded in 2.0.3, and a file name like any other on Linux and macOS.
    let json = serde_json::json!({
        "id": "demo", "schemaVersion": 1, "name": "Demo", "shortName": "Demo",
        "os": { "linux": {
            "roots": { "files": ["${HOME}/.demo/v1."] },
            "detect": { "pathExists": ["${HOME}/.demo"] },
            "identity": {
                "source": { "kind": "synthetic" },
                "format": { "charset": "alphanumeric", "maxLength": 64 },
                "current": "config"
            },
            "state": {
                "files": [{ "live": "${HOME}/.demo/v1./a:b", "snapshot": "a:b", "snapshotMarker": true }]
            },
            "close": { "processes": ["demo"] }
        } }
    });
    let result = Descriptor::parse("test", &json.to_string());
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn registry_value_outside_the_declared_roots_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["registryValues"] = serde_json::json!([{
            "root": "HKLM",
            "key": "SOFTWARE\\Elsewhere",
            "value": "token",
            "snapshot": "token.txt"
        }]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.state.registryValues[0].key");
    assert!(
        err.problem.contains("declared registry roots"),
        "{}",
        err.problem
    );
}

#[test]
fn duplicate_snapshot_names_are_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["directories"] = serde_json::json!([{
            "live": "${LOCALAPPDATA}/Demo/cache",
            "snapshot": "session.json"
        }]);
    })
    .unwrap_err();
    assert!(err.problem.contains("twice"), "{}", err.problem);
}

#[test]
fn detect_with_no_condition_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["detect"] = serde_json::json!({});
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.detect");
}

/// A `nativeHook` identity source naming the one compiled hook, on the
/// demo descriptor's own roots.
fn hook_source() -> serde_json::Value {
    serde_json::json!({
        "kind": "nativeHook",
        "name": "discord-leveldb",
        "paths": { "leveldb": "${LOCALAPPDATA}/Demo/store" },
    })
}

#[test]
fn native_hook_is_refused_outside_the_allowlist() {
    let err = with_windows(|v| {
        v["os"]["windows"]["identity"]["source"] = hook_source();
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.source.name");
    assert!(
        err.problem.contains("riot, discord, epic"),
        "{}",
        err.problem
    );
}

#[test]
fn native_hook_is_accepted_for_the_platforms_entitled_to_one() {
    let descriptor = with_windows(|v| {
        v["id"] = serde_json::json!("discord");
        v["os"]["windows"]["identity"]["source"] = hook_source();
    })
    .unwrap();
    match &descriptor.os[&Os::Windows].identity.source {
        IdentitySource::NativeHook { name, paths } => {
            assert_eq!(name, "discord-leveldb");
            assert!(paths.contains_key("leveldb"));
        }
        other => panic!("expected a native hook source, found {other:?}"),
    }
}

#[test]
fn a_name_is_read_only_where_the_session_is() {
    let json = |path: &str, key: &str, claim: &str| serde_json::json!({ "kind": "jsonFile", "path": path, "key": key, "claim": claim });
    let session = "${LOCALAPPDATA}/Demo/session.json";
    let page = |paths: serde_json::Value| serde_json::json!({ "kind": "nativeHook", "name": "claude-web-cache", "paths": paths });
    let folders = serde_json::json!({ "database": "${LOCALAPPDATA}/Demo/db", "blobs": "${LOCALAPPDATA}/Demo/blobs" });
    let outside = serde_json::json!({ "database": "${LOCALAPPDATA}/Other", "blobs": "${LOCALAPPDATA}/Demo/blobs" });
    let credential =
        serde_json::json!({ "kind": "credential", "target": "demo.other", "key": "mail" });
    let read = |id: &str, name: &serde_json::Value| {
        with_windows(|v| {
            v["id"] = id.into();
            v["os"]["windows"]["identity"]["name"] = serde_json::json!([name]);
        })
    };
    for (id, name) in [
        ("demo", json(session, "user.name", "")),
        ("demo", json(session, "tokens.id_token", "email")),
        ("claude", page(folders.clone())),
    ] {
        let read = read(id, &name).unwrap();
        assert_eq!(read.os[&Os::Windows].identity.name.len(), 1);
    }
    for (id, field, name) in [
        (
            "demo",
            "path",
            json("${LOCALAPPDATA}/Demo/other.json", "a", ""),
        ),
        ("demo", "key", json(session, "a..b", "")),
        ("demo", "claim", json(session, "a", " email")),
        ("demo", "target", credential),
        ("demo", "name", page(folders)),
        ("claude", "paths.database", page(outside)),
        ("claude", "paths", page(serde_json::json!({}))),
        ("claude", "name", hook_source()),
    ] {
        let error = read(id, &name).unwrap_err();
        assert_eq!(error.field, format!("os.windows.identity.name[0].{field}"));
    }
    // A slip in `claim` would show the token itself.
    let slip =
        serde_json::json!({ "kind": "jsonFile", "path": session, "key": "a", "claims": "email" });
    let error = read("demo", &slip).unwrap_err();
    assert!(error.to_string().contains("claims"), "{error}");
}

#[test]
fn a_hook_this_build_does_not_have_names_the_field_and_the_known_names() {
    let err = with_windows(|v| {
        v["id"] = serde_json::json!("discord");
        v["os"]["windows"]["identity"]["source"] = serde_json::json!({
            "kind": "nativeHook",
            "name": "scan_leveldb",
            "paths": { "leveldb": "${LOCALAPPDATA}/Demo/store" },
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.source.name");
    assert!(err.problem.contains("discord-leveldb"), "{}", err.problem);
}

#[test]
fn a_hook_missing_the_path_it_works_on_is_refused() {
    let err = with_windows(|v| {
        v["id"] = serde_json::json!("discord");
        v["os"]["windows"]["identity"]["source"] = serde_json::json!({
            "kind": "nativeHook",
            "name": "discord-leveldb",
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.source.paths");
    assert!(
        err.problem.contains("`leveldb`") && err.problem.contains("none"),
        "{}",
        err.problem
    );
}

#[test]
fn a_hook_path_outside_the_roots_is_refused() {
    let err = with_windows(|v| {
        v["id"] = serde_json::json!("discord");
        v["os"]["windows"]["identity"]["source"] = serde_json::json!({
            "kind": "nativeHook",
            "name": "discord-leveldb",
            "paths": { "leveldb": "${APPDATA}/Elsewhere/store" },
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.source.paths.leveldb");
}

#[test]
fn synthetic_identity_cannot_claim_a_live_current_account() {
    let err = with_windows(|v| {
        v["os"]["windows"]["identity"]["source"] = serde_json::json!({ "kind": "synthetic" });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.current");
}

#[test]
fn state_without_a_process_to_close_is_refused() {
    // Replacing session files under a running launcher loses them when it
    // writes its own copy back on exit.
    let err = with_windows(|v| {
        v["os"]["windows"]["close"] = serde_json::json!({ "processes": [] });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.close.processes");
}

#[test]
fn unbalanced_placeholder_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["detect"] = serde_json::json!({ "pathExists": ["${LOCALAPPDATA/Demo"] });
    })
    .unwrap_err();
    assert!(err.problem.contains("closed by"), "{}", err.problem);
}

#[test]
fn placeholders_are_listed_in_order() {
    let template = PathTemplate::new("${LOCALAPPDATA}/Demo/${installDir}/x");
    assert_eq!(template.placeholders(), vec!["LOCALAPPDATA", "installDir"]);
}

#[test]
fn a_live_path_may_list_several_candidates() {
    let descriptor = with_windows(|v| {
        v["os"]["windows"]["state"]["files"][0]["live"] = serde_json::json!([
            "${LOCALAPPDATA}/Demo/Config/Windows/session.json",
            "${LOCALAPPDATA}/Demo/Config/WindowsEditor/session.json"
        ]);
    })
    .unwrap();
    let profile = &descriptor.os[&Os::Windows];
    assert_eq!(profile.state.files[0].live.candidates().len(), 2);
}

#[test]
fn every_candidate_of_a_path_list_is_checked_against_the_roots() {
    // The engine picks whichever exists, so one candidate outside the
    // sandbox is enough to let a switch write where it must not.
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["files"][0]["live"] = serde_json::json!([
            "${LOCALAPPDATA}/Demo/session.json",
            "${APPDATA}/Elsewhere/session.json"
        ]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.state.files[0].live[1]");
    assert!(err.problem.contains("declared roots"), "{}", err.problem);
}

#[test]
fn an_empty_path_list_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["files"][0]["live"] = serde_json::json!([]);
    })
    .unwrap_err();
    assert!(err.problem.contains("empty list"), "{}", err.problem);
}

#[test]
fn a_cache_outside_the_roots_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["caches"] = serde_json::json!(["${APPDATA}/Elsewhere/Cache"]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.state.caches[0]");
    assert!(err.problem.contains("declared roots"), "{}", err.problem);
}

#[test]
fn min_length_above_max_length_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["identity"]["format"]["minLength"] = serde_json::json!(64);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.format.minLength");
    assert_eq!(err.problem, "expected 1 to maxLength (32), found 64");
}

#[test]
fn a_relative_probe_that_climbs_out_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["executable"]["relativeProbes"] =
            serde_json::json!(["../../Windows/System32"]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.executable.relativeProbes[0]");
    assert!(
        err.problem.contains("relative sub-directory"),
        "{}",
        err.problem
    );
}

#[test]
fn any_of_with_no_nested_condition_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["setup"] = serde_json::json!({
            "trigger": [{ "kind": "anyOf", "conditions": [] }]
        });
    })
    .unwrap_err();
    assert!(err.field.ends_with(".conditions"), "{}", err.field);
}

#[test]
fn a_nested_condition_is_validated_like_any_other() {
    let err = with_windows(|v| {
        v["os"]["windows"]["setup"] = serde_json::json!({
            "trigger": [{ "kind": "anyOf", "conditions": [
                { "kind": "pathFresh", "path": "${LOCALAPPDATA}/Demo/session.json", "windowMs": 1000 },
                { "kind": "pathFresh", "path": "${APPDATA}/Elsewhere/session.json", "windowMs": 1000 }
            ]}]
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.setup[0].conditions[1].path");
}

/// Only the loader of the shipped descriptors takes the field: a file of the user
/// may not lead to a prompt for administrator rights.
#[test]
fn write_access_is_for_a_folder_of_a_shipped_launcher() {
    let body = |folder: &str, mutate: &dyn Fn(&mut serde_json::Value)| {
        let mut value: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
        let windows = &mut value["os"]["windows"];
        windows["roots"]["files"] =
            serde_json::json!(["${LOCALAPPDATA}/Demo", "${installDir}/Data"]);
        windows["close"]["beforeCapture"] = true.into();
        windows["state"]["writeAccess"] = folder.into();
        mutate(&mut value);
        value.to_string()
    };
    let shipped = body("${installDir}/Data/Session", &|_| {});
    Descriptor::parse_shipped("test", &shipped).unwrap();
    let refused = Descriptor::parse("test", &shipped).unwrap_err();
    assert_eq!(refused.field, "os.windows.state.writeAccess");

    let field = |body: String| Descriptor::parse_shipped("test", &body).unwrap_err().field;
    for elsewhere in [
        "${LOCALAPPDATA}/Demo/Data",
        "${installDir}",
        "${installDir}/Other",
        "${installDir}/Data/../Other",
        "C:/Games/Data",
    ] {
        assert_eq!(
            field(body(elsewhere, &|_| {})),
            "os.windows.state.writeAccess",
            "{elsewhere}"
        );
    }
    let open = body("${installDir}/Data", &|value| {
        value["os"]["windows"]["close"]["beforeCapture"] = false.into();
    });
    assert_eq!(field(open), "os.windows.close.beforeCapture");
    let linux = body("${installDir}/Data", &|value| {
        let mut profile = value["os"]["windows"].take();
        profile["roots"] = serde_json::json!({ "files": ["${installDir}/Data"] });
        profile["executable"]["candidates"][0]["template"] = "${HOME}/demo/demo".into();
        profile["identity"] = serde_json::json!({
            "source": { "kind": "synthetic" },
            "format": { "charset": "alphanumeric", "maxLength": 64 },
            "current": "config"
        });
        profile["state"]["files"] = serde_json::json!([]);
        value["os"] = serde_json::json!({ "linux": profile });
    });
    assert_eq!(field(linux), "os.linux.state.writeAccess");
}

/// Refused in the next generation of a launcher as well.
#[test]
fn write_access_is_refused_in_a_successor_of_the_user() {
    let refused = with_successor(|next| {
        next["roots"]["files"] = serde_json::json!(["${LOCALAPPDATA}/Demo", "${installDir}/Data"]);
        next["close"]["beforeCapture"] = true.into();
        next["state"]["writeAccess"] = "${installDir}/Data".into();
    })
    .unwrap_err();
    assert_eq!(refused.field, "os.windows.successor.state.writeAccess");
}

#[test]
fn a_least_size_of_nothing_is_refused() {
    let with_least = |bytes: u64| {
        with_windows(|v| {
            v["os"]["windows"]["setup"] = serde_json::json!({
                "trigger": [{
                    "kind": "pathNonEmpty",
                    "path": "${LOCALAPPDATA}/Demo/session.json",
                    "minBytes": bytes
                }]
            });
        })
    };
    assert!(with_least(8192).is_ok());
    let error = with_least(0).unwrap_err();
    assert_eq!(error.field, "os.windows.setup[0].minBytes");
}

#[test]
fn forgetting_cannot_be_made_sticky_without_something_to_hold_back() {
    let err = with_windows(|v| {
        v["os"]["windows"]["identity"]["blocklistOnForget"] = serde_json::json!(true);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.blocklistOnForget");
    assert!(err.problem.contains("discovery"), "{}", err.problem);
}

#[test]
fn a_log_source_with_no_way_to_find_the_id_is_refused() {
    // Without a prefix or a nearby word, any identifier on the line would
    // match, and log lines carry plenty that are not account ids.
    let err = with_windows(|v| {
        v["os"]["windows"]["identity"]["source"] = serde_json::json!({
            "kind": "logTail",
            "path": "${LOCALAPPDATA}/Demo/launcher.log",
            "lineContains": "Login"
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.source.prefix");
}

#[test]
fn a_log_source_outside_the_roots_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["identity"]["source"] = serde_json::json!({
            "kind": "logTail",
            "path": "${APPDATA}/Elsewhere/launcher.log",
            "lineContains": "Login",
            "prefix": "User: "
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.identity.source.path");
}

#[test]
fn an_uninstall_entry_needs_the_name_the_launcher_registers_under() {
    let err = with_windows(|v| {
        v["os"]["windows"]["executable"]["candidates"] =
            serde_json::json!([{ "kind": "uninstallEntry", "displayName": "  " }]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.executable.candidates[0].displayName");
}

#[test]
fn charset_guards_the_account_id() {
    assert!(Charset::Digits.accepts("12345"));
    assert!(!Charset::Digits.accepts("12a45"));
    assert!(Charset::Alphanumeric.accepts("a3f0c2d1"));
    assert!(!Charset::Alphanumeric.accepts("a3f0-c2d1"));
    assert!(!Charset::Alphanumeric.accepts("../evil"));
}

#[test]
fn uuid_charset_wants_the_canonical_shape_and_nothing_else() {
    assert!(Charset::Uuid.accepts("a9da419c-1234-5678-9abc-def012345678"));
    assert!(Charset::Uuid.accepts("A9DA419C-1234-5678-9ABC-DEF012345678"));
    // Dashes in the wrong places, a non-hex digit, and the wrong length.
    assert!(!Charset::Uuid.accepts("a9da41-c-1234-5678-9abc-def012345678"));
    assert!(!Charset::Uuid.accepts("g9da419c-1234-5678-9abc-def012345678"));
    assert!(!Charset::Uuid.accepts("a9da419c-1234-5678-9abc-def01234567"));
    assert!(!Charset::Uuid.accepts(""));
}

#[test]
fn os_profiles_may_be_partial_without_breaking_the_descriptor() {
    // A platform present on Windows only is not a broken descriptor.
    let descriptor = Descriptor::parse("test", MINIMAL).unwrap();
    assert!(!descriptor.os.contains_key(&Os::Linux));
    assert_eq!(descriptor.os.len(), 1);
}

#[test]
fn a_root_too_shallow_to_name_the_launcher_is_refused() {
    for root in ["C:/", "C:/Demo", "${USERPROFILE}", "${SystemDrive}/"] {
        let err = with_windows(|v| {
            v["os"]["windows"]["roots"]["files"] = serde_json::json!([root]);
        })
        .unwrap_err();
        assert_eq!(err.field, "os.windows.roots.files[0]", "{root}");
        assert!(
            err.problem.contains("own folder"),
            "{root}: {}",
            err.problem
        );
    }
}

#[test]
fn an_executable_candidate_off_the_known_anchors_is_refused() {
    for template in ["${ComSpec}", "C:/Windows/System32/cmd.exe"] {
        let err = with_windows(|v| {
            v["os"]["windows"]["executable"]["candidates"][0]["template"] =
                serde_json::json!(template);
        })
        .unwrap_err();
        assert_eq!(
            err.field, "os.windows.executable.candidates[0].template",
            "{template}"
        );
    }
}

#[test]
fn a_live_path_or_cache_equal_to_a_root_is_refused() {
    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["directories"] =
            serde_json::json!([{ "live": "${LOCALAPPDATA}/Demo", "snapshot": "all" }]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.state.directories[0].live");

    let err = with_windows(|v| {
        v["os"]["windows"]["state"]["caches"] = serde_json::json!(["${LOCALAPPDATA}/Demo"]);
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.state.caches[0]");

    with_windows(|v| {
        v["os"]["windows"]["state"]["caches"] = serde_json::json!(["${LOCALAPPDATA}/Demo/Cache"]);
    })
    .unwrap();
}

// Regression: a profile without `selectFilter` opened the picker on `*.exe`
// on every OS, so a Linux or macOS launcher binary could not be chosen.
#[test]
fn the_default_picker_filter_lists_exe_only_on_windows() {
    let descriptor = Descriptor::parse("test", MINIMAL).unwrap();
    let executable = descriptor.os[&Os::Windows].executable.as_ref().unwrap();
    assert!(executable.picker_filter(true).contains("*.exe"));
    assert_eq!(executable.picker_filter(false), "");
}

#[test]
fn a_declared_picker_filter_wins_on_every_os() {
    let descriptor = with_windows(|value| {
        value["os"]["windows"]["executable"]["selectFilter"] = "Scripts|*.sh".into();
    })
    .unwrap();
    let executable = descriptor.os[&Os::Windows].executable.as_ref().unwrap();
    assert_eq!(executable.picker_filter(true), "Scripts|*.sh");
    assert_eq!(executable.picker_filter(false), "Scripts|*.sh");
}

/// The demo launcher with a next generation that keeps its session elsewhere.
fn with_successor(mutate: impl Fn(&mut serde_json::Value)) -> Result<Descriptor, DescriptorError> {
    with_windows(|v| {
        let mut next = v["os"]["windows"].clone();
        next["roots"]["credentials"] = serde_json::json!(["demo.session"]);
        next["state"]["files"][0]["snapshot"] = "next.json".into();
        next["state"]["credentials"] =
            serde_json::json!([{ "target": "demo.session", "snapshot": "credential.json" }]);
        next["state"]["captureWhen"] = serde_json::json!([
            { "kind": "credentialPresent", "target": "demo.session" },
            { "kind": "jsonValue", "path": "${LOCALAPPDATA}/Demo/session.json", "key": "prod.tokens" },
        ]);
        mutate(&mut next);
        v["os"]["windows"]["successor"] = next;
    })
}

#[test]
fn a_launcher_may_have_a_next_generation() {
    let descriptor = with_successor(|_| {}).unwrap();
    let next = descriptor.os[&Os::Windows].successor.as_ref().unwrap();
    let names: Vec<&str> = next.state.snapshot_names().collect();
    assert_eq!(names, ["next.json", "credential.json"]);
}

#[test]
fn a_successor_that_breaks_the_accounts_is_refused() {
    type Edit = fn(&mut serde_json::Value);
    let cases: [(&str, Edit); 9] = [
        ("os.windows.successor.successor", |next| {
            next["successor"] = next.clone();
        }),
        ("os.windows.successor.executable", |next| {
            next.as_object_mut().unwrap().remove("executable");
        }),
        ("os.windows.successor.identity.format", |next| {
            next["identity"]["format"]["maxLength"] = 31.into();
        }),
        ("os.windows.successor.state", |next| {
            next["state"]["files"][0]["snapshot"] = "Session.json".into();
        }),
        ("os.windows.successor.state.files[0].live", |next| {
            next["state"]["files"][0]["live"] = "${APPDATA}/Elsewhere/session.json".into();
        }),
        ("os.windows.successor.state.credentials[0].target", |next| {
            next["state"]["credentials"][0]["target"] = "demo.other".into();
        }),
        ("os.windows.successor.state.captureWhen[0].target", |next| {
            next["state"]["captureWhen"][0]["target"] = "demo.other".into();
        }),
        ("os.windows.successor.state.captureWhen[1].path", |next| {
            next["state"]["captureWhen"][1]["path"] = "${APPDATA}/Elsewhere/session.json".into();
        }),
        ("os.windows.successor.state.captureWhen[1].key", |next| {
            next["state"]["captureWhen"][1]["key"] = "prod..tokens".into();
        }),
    ];
    for (field, edit) in cases {
        let error = with_successor(edit).unwrap_err();
        assert_eq!(error.field, field, "{}", error.problem);
    }
}

#[test]
fn a_credential_root_names_one_windows_entry() {
    let error = with_windows(|v| {
        v["os"]["windows"]["roots"]["credentials"] = serde_json::json!([""]);
    })
    .unwrap_err();
    assert_eq!(error.field, "os.windows.roots.credentials[0]");

    let error = with_windows(|v| {
        v["os"]["linux"] = serde_json::json!({
            "roots": { "files": ["${XDG_CONFIG_HOME}/Demo"], "credentials": ["demo.session"] },
            "detect": { "pathExists": ["${XDG_CONFIG_HOME}/Demo"] },
            "identity": {
                "source": { "kind": "synthetic" },
                "format": { "charset": "alphanumeric", "maxLength": 64 },
                "current": "config",
            },
        });
    })
    .unwrap_err();
    assert_eq!(error.field, "os.linux.roots.credentials[0]");
}

#[test]
fn an_id_read_from_a_file_travels_with_the_session() {
    let with_source = |source: serde_json::Value| {
        with_windows(|v| v["os"]["windows"]["identity"]["source"] = source.clone())
    };
    let session = "${LOCALAPPDATA}/Demo/session.json";
    for source in [
        serde_json::json!({ "kind": "jsonFile", "path": session, "key": "user.id" }),
        serde_json::json!({ "kind": "iniFile", "path": session, "section": "User", "key": "Id" }),
        serde_json::json!({ "kind": "iniFile", "path": session, "key": "Id" }),
    ] {
        with_source(source).unwrap();
    }
    for (field, source) in [
        (
            "path",
            serde_json::json!({ "kind": "jsonFile", "path": "${APPDATA}/Demo/session.json", "key": "id" }),
        ),
        // In the roots, and left behind by a switch.
        (
            "path",
            serde_json::json!({ "kind": "jsonFile", "path": "${LOCALAPPDATA}/Demo/log.json", "key": "id" }),
        ),
        (
            "key",
            serde_json::json!({ "kind": "jsonFile", "path": session, "key": "user." }),
        ),
        (
            "key",
            serde_json::json!({ "kind": "iniFile", "path": session, "section": "User", "key": " " }),
        ),
    ] {
        let error = with_source(source).unwrap_err();
        assert_eq!(
            error.field,
            format!("os.windows.identity.source.{field}"),
            "{}",
            error.problem
        );
    }
}

fn with_package(mutate: impl Fn(&mut serde_json::Value)) -> Result<Descriptor, DescriptorError> {
    with_windows(|v| {
        let profile = &mut v["os"]["windows"];
        profile["executable"] = serde_json::json!({
            "fileName": "Chat.exe",
            "candidates": [{
                "kind": "package",
                "family": "Demo.Chat_0123456789abc",
                "applicationId": "Chat",
                "binary": "app/Chat.exe",
            }],
        });
        mutate(profile);
    })
}

#[test]
fn a_package_names_its_family_its_application_and_a_binary_inside_it() {
    with_package(|_| {}).unwrap();
    for (field, value) in [
        ("family", "Demo.Chat"),
        ("family", "Demo Chat_0123456789abc"),
        ("family", "Demo.Chat_1.0.0.0_x64__0123456789abc"),
        ("applicationId", ""),
        ("applicationId", "Chat\\..\\Other"),
        ("binary", "../Chat.exe"),
        ("binary", "C:/Chat.exe"),
        ("binary", "app/Other.exe"),
    ] {
        let err = with_package(|p| p["executable"]["candidates"][0][field] = value.into());
        assert_eq!(
            err.unwrap_err().field,
            format!("os.windows.executable.candidates[0].{field}"),
            "{value}"
        );
    }
    let err = with_package(|p| p["executable"]["candidates"][0]["famly"] = "x".into()).unwrap_err();
    assert!(err.problem.contains("unknown field `famly`"), "{err}");
}

#[test]
fn a_packaged_app_takes_no_arguments() {
    let err = with_package(|p| p["launch"] = serde_json::json!({ "args": ["--x"] })).unwrap_err();
    assert_eq!(err.field, "os.windows.launch.args");
}

#[test]
fn closing_inside_the_install_folder_needs_a_launcher_to_look_for() {
    let err = with_windows(|v| {
        let profile = &mut v["os"]["windows"];
        profile["close"] = serde_json::json!({
            "processes": ["Demo.exe"], "insideInstallDir": ["demo.exe"],
        });
        profile["detect"] = serde_json::json!({ "pathExists": ["${LOCALAPPDATA}/Demo"] });
        let profile = profile.as_object_mut().unwrap();
        profile.remove("executable");
        profile.remove("launch");
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.executable");

    let err = with_windows(|v| {
        v["os"]["windows"]["close"] = serde_json::json!({
            "processes": ["Demo.exe"], "insideInstallDir": ["Demo.exe", "Other.exe"],
        });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.windows.close.insideInstallDir[1]");
}

#[test]
fn a_linux_launcher_is_not_told_by_its_folder() {
    let err = with_windows(|v| {
        let mut profile = v["os"]["windows"].take();
        profile["roots"] = serde_json::json!({ "files": ["${HOME}/.demo"] });
        profile["executable"]["candidates"][0]["template"] = "${HOME}/demo/demo".into();
        profile["identity"]["source"] = serde_json::json!({
            "kind": "jsonFile", "path": "${HOME}/.demo/session.json", "key": "id",
        });
        profile["state"]["files"][0]["live"] = "${HOME}/.demo/session.json".into();
        profile["close"]["insideInstallDir"] = serde_json::json!(["Demo.exe"]);
        v["os"] = serde_json::json!({ "linux": profile });
    })
    .unwrap_err();
    assert_eq!(err.field, "os.linux.close.insideInstallDir", "{err}");
}
