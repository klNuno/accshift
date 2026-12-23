use super::{
    clear_integrated_browser_cache_with, copy_game_settings, forget_account_with,
    get_copyable_games, parse_launch_options, remove_loginuser_entry, settle_client_stop,
    steam_id_to_account_id,
};
use std::fs;
use std::path::{Path, PathBuf};

// SteamID64 whose account ids are 1 and 2, used to build userdata paths.
const FROM_ID: &str = "76561197960265729";
const TO_ID: &str = "76561197960265730";

fn copy_test_root(tag: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("accshift-copygames-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn switch_write_failure_reopens_only_the_client() {
    check_recovery(true);
}

#[test]
fn switch_flags_failure_restores_and_reopens_only_the_client() {
    check_recovery(false);
}

fn check_recovery(first_write: bool) {
    use crate::error::AppError;
    let mut args = parse_launch_options("-silent -applaunch 42 steam://rungameid/99");
    args.extend(["-applaunch".into(), "730".into()]);
    let mut restored = false;
    let mut calls = vec![];
    let error = super::switch_after_stop(
        &args,
        || {
            if first_write {
                Err(AppError::RegistryWrite("write".into()))
            } else {
                Ok(())
            }
        },
        || Err(AppError::FileRead("flags".into())),
        || restored = true,
        || panic!("cannot prepare a failed switch"),
        || panic!("flags were never committed"),
        |args| {
            calls.push(args.to_vec());
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(restored, !first_write);
    assert!(error
        .to_string()
        .contains(if first_write { "write" } else { "flags" }));
    assert_eq!(calls, [Vec::<String>::new()]);
}

fn login_users(tag: &str, entries: &[(&str, &str)]) -> PathBuf {
    let root = copy_test_root(tag);
    fs::create_dir_all(root.join("config")).unwrap();
    let mut users = String::from("\"users\"\n{\n");
    for (id, name) in entries {
        users.push_str(&format!("\"{id}\"\n{{\n\"AccountName\" \"{name}\"\n}}\n"));
    }
    users.push('}');
    fs::write(root.join("config/loginusers.vdf"), users).unwrap();
    root
}

#[test]
fn switch_mode_rejects_an_id_that_aliases_another_users_folder() {
    // Same low 32 bits as FROM_ID, but not a public individual SteamID.
    let root = login_users("switch-id", &[("76561202255233025", "Pilot")]);
    assert!(super::resolve_target(&root, "Pilot", None).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn switch_preparation_error_reverts_without_launching_in_the_wrong_mode() {
    let mut reverted = false;
    let result = super::switch_after_stop(
        &["-applaunch".into(), "730".into()],
        || Ok(()),
        || Ok(()),
        || panic!("flags were written"),
        || Err(crate::error::AppError::FileRead("mode".into())),
        || reverted = true,
        |_| panic!("cannot open Steam in the wrong mode"),
    );
    assert!(result.unwrap_err().to_string().contains("mode"));
    assert!(reverted);
}

#[test]
fn switch_success_preserves_game_and_custom_options() {
    let args = ["-silent".into(), "-applaunch".into(), "730".into()];
    let mut launches = Vec::new();
    super::switch_after_stop(
        &args,
        || Ok(()),
        || Ok(()),
        || panic!("no failure"),
        || Ok(()),
        || panic!("no failure"),
        |args| {
            launches.push(args.to_vec());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(launches, [args]);
}

#[test]
fn switch_mode_resolves_one_name_ignoring_case() {
    let root = login_users("switch-case", &[(FROM_ID, "Pilot")]);
    let prepare = |id, mode| super::prepare_mode(&root, "PILOT", id, mode);
    assert!(prepare("", "invisible").is_err());
    let path = super::localconfig_path(&root, 1);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "broken").unwrap();
    assert!(prepare("", "invisible").is_err());
    let config = "\"UserLocalConfigStore\"\n{\n}\n";
    fs::write(&path, config).unwrap();
    let (target, state) = prepare("", "invisible").unwrap();
    assert_eq!(target.account_id, 1);
    assert_eq!(target.account_name, "Pilot");
    assert_eq!(state, "7");
    assert_eq!(prepare(FROM_ID, "online").unwrap().1, "1");
    assert!(prepare(FROM_ID, "unknown").is_err());
    assert!(prepare(TO_ID, "online").is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), config);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn switch_mode_refuses_unknown_mismatched_and_ambiguous_names() {
    let root = login_users("switch-ambiguous", &[(FROM_ID, "Pilot"), (TO_ID, "pilot")]);
    for (name, id) in [
        ("missing", None),
        ("missing", Some(FROM_ID)),
        ("Pilot", None),
        ("Pilot", Some(TO_ID)),
    ] {
        assert!(
            super::resolve_target(&root, name, id).is_err(),
            "{name} {id:?}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn running_game_url_plays_only_on_a_confirmed_match() {
    use super::super::{running_game_url, SteamSwitchParams};
    let root = login_users("switch-active", &[(FROM_ID, "Pilot")]);
    let target = super::resolve_target(&root, "pilot", None).unwrap();
    let url = |active| running_game_url(&target, &SteamSwitchParams::default(), "730", || active);
    assert_eq!(url(Some(1)).as_deref(), Some("steam://rungameid/730"));
    for active in [None, Some(0), Some(2)] {
        assert_eq!(url(active), None);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn running_game_url_never_bypasses_launch_settings_or_explicit_restart() {
    use super::super::{running_game_url, SteamSwitchParams};
    use serde_json::json;
    let root = login_users("switch-settings", &[(FROM_ID, "Pilot")]);
    let target = super::resolve_target(&root, "pilot", None).unwrap();
    for raw in [
        json!({"runAsAdmin":true}),
        json!({"launchOptions":"-silent"}),
        json!({"mode":"invisible"}),
        json!({"mode":"online"}),
        json!({"forceRestart":true}),
        json!({"shutdownMode":"force"}),
    ] {
        let params = SteamSwitchParams::from_value(raw.clone()).unwrap();
        assert_eq!(
            running_game_url(&target, &params, "730", || Some(1)),
            None,
            "{raw}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn parse_launch_options_keeps_quoted_groups() {
    let args = parse_launch_options("-silent -applaunch 730 \"-novid -fullscreen\"");
    assert_eq!(
        args,
        vec!["-silent", "-applaunch", "730", "-novid -fullscreen"]
    );
}

#[test]
fn parse_launch_options_handles_single_quotes() {
    let args = parse_launch_options("-foo 'bar baz' -qux");
    assert_eq!(args, vec!["-foo", "bar baz", "-qux"]);
}

#[test]
fn parse_launch_options_handles_escaped_spaces() {
    let args = parse_launch_options("-foo bar\\ baz");
    assert_eq!(args, vec!["-foo", "bar baz"]);
}

// -----------------------------------------------------------------------
// steam_id_to_account_id
// -----------------------------------------------------------------------

#[test]
fn steam_id_to_account_id_known_value() {
    // SteamID64 76561197960265729 -> low 32 bits = 1 (Gabe Newell's account)
    assert_eq!(steam_id_to_account_id("76561197960265729"), Some(1));
}

#[test]
fn steam_id_to_account_id_another_known_value() {
    // 76561197960265728 is the base (0x0110000100000000), low 32 bits = 0
    assert_eq!(steam_id_to_account_id("76561197960265728"), Some(0));
}

#[test]
fn steam_id_to_account_id_large_account_id() {
    // 76561198000000000 -> low 32 bits: 0x0110000100000000 subtracted from base
    // 76561198000000000 = 0x01100001_025317C0, low 32 = 0x025317C0 = 39_734_272
    assert_eq!(
        steam_id_to_account_id("76561198000000000"),
        Some(39_734_272)
    );
}

#[test]
fn steam_id_to_account_id_empty_string() {
    assert_eq!(steam_id_to_account_id(""), None);
}

#[test]
fn steam_id_to_account_id_non_numeric() {
    assert_eq!(steam_id_to_account_id("not_a_number"), None);
}

#[test]
fn steam_id_to_account_id_alphabetic_mixed() {
    assert_eq!(steam_id_to_account_id("7656abc"), None);
}

#[test]
fn steam_id_to_account_id_zero() {
    assert_eq!(steam_id_to_account_id("0"), Some(0));
}

#[test]
fn steam_id_to_account_id_max_u32_low_bits() {
    // 4294967295 = 0xFFFFFFFF, low 32 bits = u32::MAX
    assert_eq!(steam_id_to_account_id("4294967295"), Some(u32::MAX));
}

// -----------------------------------------------------------------------
// remove_loginuser_entry
// -----------------------------------------------------------------------

#[test]
fn remove_loginuser_entry_normal_format_removes_only_target() {
    // Standard Steam layout: every brace sits on its own line.
    let content = "\"users\"\n\
{\n\
\t\"111\"\n\
\t{\n\
\t\t\"AccountName\"\t\"first\"\n\
\t\t\"PersonaName\"\t\"First\"\n\
\t}\n\
\t\"222\"\n\
\t{\n\
\t\t\"AccountName\"\t\"second\"\n\
\t\t\"PersonaName\"\t\"Second\"\n\
\t}\n\
}\n";

    let (out, removed) = remove_loginuser_entry(content, "111");
    assert!(removed);
    assert!(!out.contains("\"111\""));
    assert!(!out.contains("first"));
    // The other account survives intact.
    assert!(out.contains("\"222\""));
    assert!(out.contains("second"));
    assert!(out.contains("Second"));
    // Root structure is preserved.
    assert!(out.starts_with("\"users\"\n{\n"));
    assert!(out.ends_with("}\n"));
}

#[test]
fn remove_loginuser_entry_inline_brace_keeps_following_accounts() {
    // Regression test for the silent-wipe bug (finding K4): a third-party
    // tool condensed the VDF so the opening brace shares the key line.
    // The old brace accounting drifted by one and deleted every account
    // after the target. Here removing "111" must keep "222" and "333".
    let content = "\"users\"\n\
{\n\
\t\"111\" {\n\
\t\t\"AccountName\"\t\"first\"\n\
\t\t\"PersonaName\"\t\"First\"\n\
\t}\n\
\t\"222\" {\n\
\t\t\"AccountName\"\t\"second\"\n\
\t\t\"PersonaName\"\t\"Second\"\n\
\t}\n\
\t\"333\" {\n\
\t\t\"AccountName\"\t\"third\"\n\
\t\t\"PersonaName\"\t\"Third\"\n\
\t}\n\
}\n";

    let (out, removed) = remove_loginuser_entry(content, "111");
    assert!(removed);
    assert!(!out.contains("\"111\""));
    assert!(!out.contains("first"));
    // Both following accounts MUST survive (this is the wipe regression).
    assert!(out.contains("\"222\""));
    assert!(out.contains("second"));
    assert!(out.contains("\"333\""));
    assert!(out.contains("third"));
    assert!(out.ends_with("}\n"));
}

#[test]
fn remove_loginuser_entry_inline_brace_removes_middle_account() {
    // Inline-brace layout, target in the middle: the accounts on both
    // sides must remain.
    let content = "\"users\"\n\
{\n\
\t\"111\" {\n\
\t\t\"AccountName\"\t\"first\"\n\
\t}\n\
\t\"222\" {\n\
\t\t\"AccountName\"\t\"second\"\n\
\t}\n\
\t\"333\" {\n\
\t\t\"AccountName\"\t\"third\"\n\
\t}\n\
}\n";

    let (out, removed) = remove_loginuser_entry(content, "222");
    assert!(removed);
    assert!(out.contains("\"111\""));
    assert!(out.contains("first"));
    assert!(!out.contains("\"222\""));
    assert!(!out.contains("second"));
    assert!(out.contains("\"333\""));
    assert!(out.contains("third"));
}

#[test]
fn remove_loginuser_entry_last_account() {
    // Removing the final account leaves the earlier ones and a valid
    // root block.
    let content = "\"users\"\n\
{\n\
\t\"111\"\n\
\t{\n\
\t\t\"AccountName\"\t\"first\"\n\
\t}\n\
\t\"222\"\n\
\t{\n\
\t\t\"AccountName\"\t\"second\"\n\
\t}\n\
}\n";

    let (out, removed) = remove_loginuser_entry(content, "222");
    assert!(removed);
    assert!(out.contains("\"111\""));
    assert!(out.contains("first"));
    assert!(!out.contains("\"222\""));
    assert!(!out.contains("second"));
    // Root open/close braces are intact.
    assert!(out.starts_with("\"users\"\n{\n"));
    assert!(out.ends_with("}\n"));
}

#[test]
fn remove_loginuser_entry_missing_target_is_noop() {
    let content = "\"users\"\n\
{\n\
\t\"111\"\n\
\t{\n\
\t\t\"AccountName\"\t\"first\"\n\
\t}\n\
}\n";

    let (out, removed) = remove_loginuser_entry(content, "999");
    assert!(!removed);
    assert_eq!(out, content);
}

#[test]
fn remove_loginuser_entry_ignores_braces_inside_strings() {
    // A brace inside a quoted value must not move the depth, otherwise the
    // wrong block boundary is found.
    let content = "\"users\"\n\
{\n\
\t\"111\"\n\
\t{\n\
\t\t\"PersonaName\"\t\"weird { name }\"\n\
\t}\n\
\t\"222\"\n\
\t{\n\
\t\t\"AccountName\"\t\"second\"\n\
\t}\n\
}\n";

    let (out, removed) = remove_loginuser_entry(content, "111");
    assert!(removed);
    assert!(!out.contains("weird { name }"));
    assert!(out.contains("\"222\""));
    assert!(out.contains("second"));
    assert!(out.ends_with("}\n"));
}

// -----------------------------------------------------------------------
// copy_game_settings (settings files merged into the target)
// -----------------------------------------------------------------------

fn game_folder(root: &Path, account: &str) -> PathBuf {
    root.join("userdata").join(account).join("730")
}

fn write_game_file(folder: &Path, relative: &str, content: &str) {
    let path = folder.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn read_game_file(folder: &Path, relative: &str) -> String {
    fs::read_to_string(folder.join(relative)).unwrap_or_else(|_| "missing".into())
}

#[test]
fn copy_game_settings_creates_target_when_absent() {
    let root = copy_test_root("absent");
    let source = game_folder(&root, "1");
    write_game_file(&source, "local/cfg/config.cfg", "from-data");
    // Destination account dir exists but has no copy of app 730 yet.
    fs::create_dir_all(root.join("userdata").join("2")).unwrap();

    copy_game_settings(&root, FROM_ID, TO_ID, "730").unwrap();

    let target = game_folder(&root, "2");
    assert_eq!(read_game_file(&target, "local/cfg/config.cfg"), "from-data");
    // The game folder is all the copy leaves in the account.
    assert_eq!(fs::read_dir(root.join("userdata/2")).unwrap().count(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_game_settings_keeps_the_saves_of_the_target() {
    let root = copy_test_root("saves");
    let source = game_folder(&root, "1");
    let target = game_folder(&root, "2");
    let saves = [
        "remote/save1.dat",
        "remote/progress.dat",
        "remote/cfg/save1.json",
        "remote/cfg/career.sav",
        "remotecache.vdf",
    ];
    for file in saves.into_iter().chain(["local/cfg/config.cfg"]) {
        write_game_file(&source, file, "source");
        write_game_file(&target, file, "target");
    }
    write_game_file(&target, "remote/only-here.sav", "target");
    write_game_file(&target, "local/cfg/only-here.cfg", "target");

    copy_game_settings(&root, FROM_ID, TO_ID, "730").unwrap();

    assert_eq!(read_game_file(&target, "local/cfg/config.cfg"), "source");
    for file in saves
        .into_iter()
        .chain(["remote/only-here.sav", "local/cfg/only-here.cfg"])
    {
        assert_eq!(read_game_file(&target, file), "target", "{file}");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_game_settings_refuses_a_linked_target() {
    for link in ["730", "730/local", "730/local/cfg"] {
        let root = copy_test_root("linked");
        write_game_file(&game_folder(&root, "1"), "local/cfg/config.cfg", "source");
        let elsewhere = root.join("elsewhere");
        write_game_file(&elsewhere, "config.cfg", "elsewhere");
        let link = root.join("userdata/2").join(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        crate::test_fs::link_folder(&link, &elsewhere);

        let result = copy_game_settings(&root, FROM_ID, TO_ID, "730");

        assert!(result.is_err(), "{} was followed", link.display());
        assert_eq!(read_game_file(&elsewhere, "config.cfg"), "elsewhere");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&root);
    }
}

#[test]
fn copy_game_settings_works_with_a_userdata_moved_to_another_disk() {
    let root = copy_test_root("moved-userdata");
    let moved = root.join("moved");
    let _ = fs::remove_dir_all(root.join("userdata"));
    crate::test_fs::link_folder(&root.join("userdata"), &{
        fs::create_dir_all(&moved).unwrap();
        moved.clone()
    });
    write_game_file(&game_folder(&root, "1"), "local/cfg/config.cfg", "source");
    write_game_file(&game_folder(&root, "2"), "local/cfg/config.cfg", "target");

    let result = copy_game_settings(&root, FROM_ID, TO_ID, "730").unwrap();

    assert_eq!((result.copied, result.total, result.error), (1, 1, None));
    let landed = fs::read_to_string(moved.join("2/730/local/cfg/config.cfg")).unwrap();
    assert_eq!(landed, "source");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_game_settings_replaces_a_file_the_player_made_read_only() {
    let root = copy_test_root("read-only");
    write_game_file(
        &game_folder(&root, "1"),
        "local/cfg/cs2_video.txt",
        "source",
    );
    let target = game_folder(&root, "2");
    write_game_file(&target, "local/cfg/cs2_video.txt", "target");
    let file = target.join("local/cfg/cs2_video.txt");
    let writable = fs::metadata(&file).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&file, read_only.clone()).unwrap();

    let result = copy_game_settings(&root, FROM_ID, TO_ID, "730").unwrap();

    assert_eq!((result.copied, result.total, result.error), (1, 1, None));
    assert_eq!(fs::read_to_string(&file).unwrap(), "source");
    assert!(fs::metadata(&file).unwrap().permissions().readonly());

    // A failed copy leaves the attribute as well as the bytes.
    let blocked = crate::storage::block_temp_file(&file);
    assert!(copy_game_settings(&root, FROM_ID, TO_ID, "730").is_err());
    drop(blocked);
    assert!(fs::metadata(&file).unwrap().permissions().readonly());
    fs::set_permissions(&file, writable).unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_game_settings_tells_how_many_files_landed() {
    let root = copy_test_root("partial");
    let source = game_folder(&root, "1");
    let target = game_folder(&root, "2");
    for file in ["cfg/a.cfg", "cfg/b.cfg", "cfg/c.cfg"] {
        write_game_file(&source, file, "source");
        write_game_file(&target, file, "target");
    }
    let copy = || copy_game_settings(&root, FROM_ID, TO_ID, "730");

    let blocked = crate::storage::block_temp_file(&target.join("cfg").join("b.cfg"));
    let result = copy().unwrap();
    assert_eq!((result.copied, result.total), (1, 3));
    assert!(result.error.is_some());
    assert_eq!(read_game_file(&target, "cfg/a.cfg"), "source");
    assert_eq!(read_game_file(&target, "cfg/b.cfg"), "target");
    drop(blocked);

    // Nothing landed at all: a failure, not a partial copy.
    let blocked = crate::storage::block_temp_file(&target.join("cfg").join("a.cfg"));
    assert!(copy().is_err());
    drop(blocked);

    // Copying again finishes the job and leaves no temp file.
    let result = copy().unwrap();
    assert_eq!((result.copied, result.total, result.error), (3, 3, None));
    assert_eq!(read_game_file(&target, "cfg/c.cfg"), "source");
    assert_eq!(fs::read_dir(target.join("cfg")).unwrap().count(), 3);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_game_with_only_saves_has_no_settings_to_copy() {
    let root = copy_test_root("only-saves");
    write_game_file(
        &root,
        "steamapps/appmanifest_730.acf",
        "\"AppState\"\n{\n\t\"appid\"\t\"730\"\n\t\"name\"\t\"Demo\"\n}\n",
    );
    let source = game_folder(&root, "1");
    write_game_file(&source, "remote/save1.dat", "save");
    write_game_file(&source, "remote/cfg/slot1.json", "save");
    write_game_file(&source, "remotecache.vdf", "index");

    let offered = || get_copyable_games(&root, FROM_ID).unwrap();
    assert_eq!(offered().len(), 0);
    let result = copy_game_settings(&root, FROM_ID, TO_ID, "730").unwrap();
    assert_eq!((result.copied, result.total), (0, 0));
    assert!(!game_folder(&root, "2").exists());

    write_game_file(&source, "remote/cfg/hero_grid_config.json", "grid");
    assert_eq!(offered().len(), 1);
    assert_eq!(offered()[0].app_id, "730");
    let _ = fs::remove_dir_all(&root);
}

// -----------------------------------------------------------------------
// forget_account (stop Steam before reading loginusers.vdf)
// -----------------------------------------------------------------------

const FORGET_BEFORE_EXIT: &str = "\"users\"\n\
{\n\
\t\"111\"\n\
\t{\n\
\t\t\"AccountName\"\t\"first\"\n\
\t\t\"MostRecent\"\t\"1\"\n\
\t}\n\
\t\"222\"\n\
\t{\n\
\t\t\"AccountName\"\t\"second\"\n\
\t\t\"MostRecent\"\t\"0\"\n\
\t}\n\
}\n";

// What Steam writes while it shuts down: the user signed in a third
// account during the session and "222" became the most recent one.
const FORGET_AFTER_EXIT: &str = "\"users\"\n\
{\n\
\t\"111\"\n\
\t{\n\
\t\t\"AccountName\"\t\"first\"\n\
\t\t\"MostRecent\"\t\"0\"\n\
\t}\n\
\t\"222\"\n\
\t{\n\
\t\t\"AccountName\"\t\"second\"\n\
\t\t\"MostRecent\"\t\"1\"\n\
\t}\n\
\t\"333\"\n\
\t{\n\
\t\t\"AccountName\"\t\"third\"\n\
\t\t\"MostRecent\"\t\"0\"\n\
\t}\n\
}\n";

#[test]
fn forget_account_keeps_what_steam_flushed_on_exit() {
    let root = copy_test_root("forget-flush");
    let path = root.join("config").join("loginusers.vdf");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, FORGET_BEFORE_EXIT).unwrap();

    let flush_path = path.clone();
    forget_account_with(&root, "111", move || {
        fs::write(&flush_path, FORGET_AFTER_EXIT).unwrap();
        Ok(true)
    })
    .unwrap();

    let out = fs::read_to_string(&path).unwrap();
    assert!(!out.contains("\"111\""), "{out}");
    assert!(
        out.contains("\"333\""),
        "the flushed account was lost: {out}"
    );
    assert!(
        out.contains("\"second\"\n\t\t\"MostRecent\"\t\"1\""),
        "the flushed MostRecent was reverted: {out}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn forget_account_does_not_stop_steam_for_an_unknown_account() {
    let root = copy_test_root("forget-unknown");
    let path = root.join("config").join("loginusers.vdf");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, FORGET_BEFORE_EXIT).unwrap();

    let mut stopped = false;
    forget_account_with(&root, "999", || {
        stopped = true;
        Ok(true)
    })
    .unwrap();

    assert!(!stopped);
    assert_eq!(fs::read_to_string(&path).unwrap(), FORGET_BEFORE_EXIT);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn forget_account_refuses_an_elevated_steam_without_writing() {
    let root = copy_test_root("forget-elevated");
    let path = root.join("config").join("loginusers.vdf");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, FORGET_BEFORE_EXIT).unwrap();

    let result = forget_account_with(&root, "111", || Err(crate::error::AppError::SteamElevated));

    assert!(matches!(result, Err(crate::error::AppError::SteamElevated)));
    assert_eq!(fs::read_to_string(&path).unwrap(), FORGET_BEFORE_EXIT);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_game_settings_rejects_non_numeric_app_id() {
    let root = copy_test_root("badid");
    assert!(copy_game_settings(&root, FROM_ID, TO_ID, "../evil").is_err());
    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn copy_game_settings_works_while_steam_runs() {
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};

    const STEAM_FIXTURE: &str = "ACCSHIFT_TEST_STEAM_FIXTURE";
    if std::env::var_os(STEAM_FIXTURE).is_some() {
        // The parent holds stdin open until the copy completes.
        let _ = std::io::stdin().read_line(&mut String::new());
        return;
    }

    let root = copy_test_root("running");
    let src = root.join("userdata").join("1").join("730");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("new.cfg"), b"new").unwrap();
    let target = root.join("userdata").join("2").join("730");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("old.cfg"), b"old").unwrap();

    // Linux uses the link's basename for the process name. Run just this test
    // in the child so the fixture uses the same binary on every distribution.
    let fake_steam = root.join("steam");
    symlink(std::env::current_exe().unwrap(), &fake_steam).unwrap();
    let (_, module) = module_path!().split_once("::").unwrap();
    let test_name = format!("{module}::copy_game_settings_works_while_steam_runs");
    let mut steam = Command::new(&fake_steam)
        .args(["--exact", &test_name])
        .env(STEAM_FIXTURE, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // The kernel frees the parent just before it renames the child.
    let comm = || fs::read_to_string(format!("/proc/{}/comm", steam.id()));
    for _ in 0..200 {
        if comm().is_ok_and(|name| name.trim() == "steam") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let comm = comm();
    let probe_saw_steam = super::is_steam_running();
    let result = copy_game_settings(&root, FROM_ID, TO_ID, "730");
    let stayed_running = steam.try_wait().unwrap().is_none();
    assert!(steam.wait().unwrap().success());

    assert_eq!(comm.unwrap().trim(), "steam");
    assert!(
        stayed_running,
        "the fake Steam process exited during the copy"
    );
    assert!(probe_saw_steam, "the fake Steam process was not detected");
    result.unwrap();
    assert_eq!(fs::read(target.join("new.cfg")).unwrap(), b"new");
    assert_eq!(fs::read(target.join("old.cfg")).unwrap(), b"old");
    let _ = fs::remove_dir_all(&root);
}

// -----------------------------------------------------------------------
// clear_integrated_browser_cache (stop like a switch, relaunch after)
// -----------------------------------------------------------------------

#[test]
fn clearing_the_browser_cache_stops_steam_first_and_relaunches_it() {
    let root = copy_test_root("htmlcache");
    let cache = root.join("htmlcache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("entry"), b"x").unwrap();

    let mut relaunched = false;
    clear_integrated_browser_cache_with(
        &cache,
        || {
            assert!(cache.exists(), "the cache went before Steam was stopped");
            Ok(true)
        },
        || {
            relaunched = true;
            Ok(())
        },
    )
    .unwrap();

    assert!(!cache.exists());
    assert!(relaunched);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clearing_the_browser_cache_refuses_an_elevated_steam() {
    let root = copy_test_root("htmlcache-elevated");
    let cache = root.join("htmlcache");
    fs::create_dir_all(&cache).unwrap();

    let result = clear_integrated_browser_cache_with(
        &cache,
        || Err(crate::error::AppError::SteamElevated),
        || panic!("Steam was never stopped, so it must not be relaunched"),
    );

    assert!(matches!(result, Err(crate::error::AppError::SteamElevated)));
    assert!(cache.exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn library_paths_keep_an_escaped_quote_and_unescape_backslashes() {
    let root = copy_test_root("libraryfolders");
    let steamapps = root.join("steamapps");
    fs::create_dir_all(&steamapps).unwrap();
    let vdf = r#""libraryfolders"
{
	"0"
	{
		"path"		"D:\\Games \"SSD\"\\Steam"
	}
	"1"
	{
		"path"		"E:\\Steam"
	}
}
"#;
    fs::write(steamapps.join("libraryfolders.vdf"), vdf).unwrap();

    let paths = super::load_library_paths(&root);

    // A naive split on `"` cut the first path at its escaped quote.
    assert!(
        paths.contains(&PathBuf::from(r#"D:\Games "SSD"\Steam"#)),
        "{paths:?}"
    );
    assert!(paths.contains(&PathBuf::from(r"E:\Steam")), "{paths:?}");
    assert!(paths.contains(&root));
    assert_eq!(paths.len(), 3, "{paths:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn app_manifest_name_keeps_an_escaped_quote() {
    let manifest = r#""AppState"
{
	"appid"		"730"
	"name"		"The \"Quoted\" Game"
}
"#;
    assert_eq!(
        super::extract_appid_and_name(manifest),
        (Some("730".into()), Some(r#"The "Quoted" Game"#.into()))
    );
}

// A stop where steam.exe died from a non-elevated kill, but one of its web
// helpers refused TerminateProcess while already exiting and outlived the
// wait. Its helpers inherit the client's token, so this is not elevation:
// reporting SteamElevated aborted the switch and left Steam closed.
#[test]
fn settle_client_stop_ignores_helper_access_denied_after_client_was_killed() {
    use crate::error::AppError;
    let result = settle_client_stop(true, Ok(()), Err(AppError::SteamElevated));
    assert!(result.is_ok(), "got {result:?}");
}

#[test]
fn settle_client_stop_keeps_elevation_of_an_orphan_helper() {
    use crate::error::AppError;
    let result = settle_client_stop(false, Ok(()), Err(AppError::SteamElevated));
    assert!(matches!(result, Err(AppError::SteamElevated)));
}

#[test]
fn settle_client_stop_keeps_client_elevation() {
    use crate::error::AppError;
    let result = settle_client_stop(true, Err(AppError::SteamElevated), Ok(()));
    assert!(matches!(result, Err(AppError::SteamElevated)));
}

#[test]
fn settle_client_stop_ignores_a_slow_helper() {
    use crate::error::AppError;
    let result = settle_client_stop(true, Ok(()), Err(AppError::KillSteamTimeout));
    assert!(result.is_ok());
}
