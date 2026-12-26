//! The shipped Epic descriptor on a machine that holds the old launcher, the
//! one that replaced it, or both.
#![cfg(windows)]

use super::*;
use crate::platforms::descriptor::cred::{self, Credential};
use crate::platforms::descriptor::load_embedded;

const ONE: &str = "11111111111111111111111111111111";
const TWO: &str = "22222222222222222222222222222222";
const TARGET: &str = "credentials.com.epicgames.eglv2.prod";
const IDENTIFIERS: &str = "Software\\Epic Games\\Unreal Engine\\Identifiers";
const UNINSTALL: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{GUID}";

/// Where the new launcher put the session of the account signed in.
#[derive(Clone, Copy)]
enum Session {
    InFile,
    InCredential,
}

struct Machine {
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    _registry: reg::fake::Installed,
    _credentials: cred::fake::Installed,
    _config: std::sync::MutexGuard<'static, ()>,
}

/// A machine with no launcher at all.
fn machine(tag: &str) -> Machine {
    let _config = config_guard();
    let root = scratch(tag);
    Machine {
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service: epic_on(&root),
        root,
        _registry: reg::fake::install(),
        _credentials: cred::fake::install(),
        _config,
    }
}

fn epic_on(root: &Path) -> DescriptorService {
    let mut epic = load_embedded()
        .0
        .into_iter()
        .find(|descriptor| descriptor.id == "epic")
        .unwrap();
    // Never the launcher of the machine that runs the tests.
    with_every_profile(&mut epic, |profile| {
        profile.close.processes.clear();
        profile.launch = None;
    });
    let at = |name: &str| root.join(name).display().to_string();
    DescriptorService::new(epic, DescriptorOrigin::Embedded).with_environment([
        ("LOCALAPPDATA", at("local")),
        ("ProgramFiles", at("programs")),
        ("ProgramFiles(x86)", at("programs-x86")),
    ])
}

fn with_every_profile(epic: &mut Descriptor, mut change: impl FnMut(&mut OsProfile)) {
    for profile in epic.os.values_mut() {
        if let Some(next) = profile.successor.as_deref_mut() {
            change(next);
        }
        change(profile);
    }
}

fn put(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn list_as_installed(hive: RegistryHive, folder: &Path) {
    for (value, data) in [
        ("DisplayName", "Epic Games Launcher"),
        ("InstallLocation", folder.to_str().unwrap()),
    ] {
        reg::fake::set(hive, UNINSTALL, value, data);
    }
}

impl Machine {
    fn old_launcher(&self) -> PathBuf {
        self.root
            .join("programs-x86/Epic Games/Launcher/Portal/Binaries/Win64/EpicGamesLauncher.exe")
    }

    fn new_launcher(&self) -> PathBuf {
        self.root
            .join("local/Epic Games/Launcher/EpicGamesLauncher.exe")
    }

    fn settings(&self) -> PathBuf {
        self.root
            .join("local/EpicGamesLauncher/Saved/Config/Windows/GameUserSettings.ini")
    }

    fn auth(&self, name: &str) -> PathBuf {
        self.root.join("local/com.epicgames.eglv2/auth").join(name)
    }

    /// What the maker's own migration leaves: the new launcher, and the old
    /// one's registry values.
    fn migrate(&self) {
        fs::remove_dir_all(self.root.join("programs-x86")).unwrap();
        fs::remove_dir_all(self.root.join("local/EpicGamesLauncher")).unwrap();
        put(&self.new_launcher(), "binary");
    }

    fn sign_in_old(&self, id: &str) {
        put(&self.settings(), old_settings(id));
        reg::fake::set(RegistryHive::CurrentUser, IDENTIFIERS, "AccountId", id);
    }

    fn sign_in_new(&self, id: &str, session: Session) {
        put(&self.auth("auth.json"), auth_json(id, session));
        put(&self.auth("access-token-prod.dpapi"), token(id));
        match session {
            Session::InFile => cred::delete(TARGET).unwrap(),
            Session::InCredential => cred::write(TARGET, &credential(id)).unwrap(),
        }
    }

    /// Whose session each of the three live parts holds.
    fn signed_in(&self) -> [Option<String>; 3] {
        let owner = |bytes: Option<Vec<u8>>| {
            let text = String::from_utf8(bytes?).unwrap();
            let owner = [ONE, TWO].into_iter().find(|id| text.contains(id));
            Some(owner.unwrap_or("nobody").to_string())
        };
        [
            owner(fs::read(self.auth("auth.json")).ok()),
            owner(
                fs::read(self.auth("access-token-prod.dpapi"))
                    .ok()
                    .map(|sealed| crate::os::decrypt_bytes(&sealed).unwrap()),
            ),
            owner(cred::read(TARGET).unwrap().map(|found| found.blob)),
        ]
    }

    /// Signs in to an account and leaves it captured, the live session kept.
    fn capture_new(&self, id: &str, session: Session) {
        self.sign_in_new(id, session);
        self.service.capture_current_account(&*self.ctx).unwrap();
    }

    fn capture_old(&self, id: &str, label: &str) {
        self.sign_in_old(id);
        self.service.capture_current_account(&*self.ctx).unwrap();
        config_bridge::set_label(&*self.ctx, "epic", id, label).unwrap();
    }

    fn switch(&self, id: &str) -> Result<(), String> {
        self.service.switch(&*self.ctx, id)
    }

    /// Id, label and whether a capture can be restored.
    fn listed(&self) -> Vec<(String, String, bool)> {
        let mut accounts: Vec<_> = self
            .service
            .read_accounts(&*self.ctx)
            .unwrap()
            .into_iter()
            .map(|account| (account.account_id, account.label, account.snapshot_saved))
            .collect();
        accounts.sort();
        accounts
    }

    /// An operation that gets as far as closing the launcher fails there.
    fn refuse_to_close(&mut self) {
        with_every_profile(&mut self.service.descriptor, |profile| {
            profile.close.processes = vec!["nothing-here.exe".to_string()];
        });
        *self.service.probes.stuck.lock().unwrap() = vec!["nothing-here.exe".to_string()];
    }

    fn snapshot(&self, id: &str) -> PathBuf {
        self.service.snapshot_root(&*self.ctx, id).unwrap()
    }
}

fn old_settings(id: &str) -> String {
    format!("[RememberMe]\r\nEnable=True\r\nData={id}\r\n")
}

fn auth_json(id: &str, session: Session) -> String {
    let tokens = match session {
        Session::InFile => {
            format!(r#","encrypted_tokens":{{"v":1,"scheme":"dpapi","data":"session-{id}"}}"#)
        }
        Session::InCredential => String::new(),
    };
    format!(
        r#"{{"prod":{{"account_info":{{"email":"player@example.com","display_name":"name-{id}"}}{tokens}}}}}"#
    )
}

fn token(id: &str) -> Vec<u8> {
    let json = format!(r#"{{"access_token":"secret","account_id":"{id}"}}"#);
    crate::os::encrypt_bytes(json.as_bytes()).unwrap()
}

fn credential(id: &str) -> Credential {
    Credential {
        user: Some("prod".to_string()),
        comment: None,
        alias: None,
        persist: 3,
        blob: format!("session-{id}").into_bytes(),
    }
}

fn all(id: &str) -> [Option<String>; 3] {
    [
        Some(id.to_string()),
        Some(id.to_string()),
        Some(id.to_string()),
    ]
}

fn files_only(id: &str) -> [Option<String>; 3] {
    [Some(id.to_string()), Some(id.to_string()), None]
}

fn row(id: &str, label: &str, captured: bool) -> (String, String, bool) {
    (id.to_string(), label.to_string(), captured)
}

#[test]
fn two_accounts_of_the_new_launcher_come_back_in_turn() {
    let pc = machine("epic-new-turns");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(ONE, Session::InFile);
    let first = fs::read(pc.auth("auth.json")).unwrap();
    pc.capture_new(TWO, Session::InFile);
    let second = fs::read(pc.auth("auth.json")).unwrap();
    assert_eq!(pc.listed(), [row(ONE, "", true), row(TWO, "", true)]);

    for (id, auth) in [(ONE, &first), (TWO, &second), (ONE, &first)] {
        pc.switch(id).unwrap();
        assert_eq!(&fs::read(pc.auth("auth.json")).unwrap(), auth);
        assert_eq!(pc.signed_in(), files_only(id));
        assert_eq!(pc.service.get_current_account(pc.ctx.clone()).unwrap(), id);
    }
}

#[test]
fn a_capture_of_the_old_launcher_is_refused_before_the_new_one_closes() {
    let mut pc = machine("epic-old-capture");
    put(&pc.old_launcher(), "binary");
    pc.capture_old(ONE, "Main");
    pc.capture_old(TWO, "Alt");
    pc.migrate();
    pc.sign_in_new(ONE, Session::InFile);
    let before = fs::read(pc.auth("auth.json")).unwrap();
    pc.refuse_to_close();

    assert_eq!(
        pc.switch(TWO).expect_err("an old capture was restored"),
        format!("No auth snapshot found for account {TWO}. Sign in to this account once first.")
    );
    assert_eq!(launches(&pc.service), 0);
    assert_eq!(fs::read(pc.auth("auth.json")).unwrap(), before);
    assert!(!pc.settings().exists(), "the old session was written back");
    assert_eq!(
        pc.listed(),
        [row(ONE, "Main", false), row(TWO, "Alt", false)]
    );
    let plan = pc.service.plan_switch(&*pc.ctx, TWO).unwrap();
    assert_eq!(
        plan.warnings,
        [format!(
            "No snapshot stored for account {TWO}: the switch would fail here."
        )]
    );
}

#[test]
fn an_account_known_before_the_migration_keeps_its_row() {
    let pc = machine("epic-same-row");
    put(&pc.old_launcher(), "binary");
    pc.capture_old(ONE, "Main");
    pc.capture_old(TWO, "Alt");
    pc.migrate();

    // One signs in from the launcher, the other through the add flow.
    pc.sign_in_new(ONE, Session::InFile);
    let started = pc.service.begin_setup(pc.ctx.clone(), Value::Null).unwrap();
    assert_eq!(started.state, "waiting_for_client");
    assert_eq!(pc.signed_in(), [None, None, None]);
    pc.sign_in_new(TWO, Session::InFile);
    let status = pc
        .service
        .get_setup_status(pc.ctx.clone(), &started.setup_id)
        .unwrap();
    assert_eq!(
        (status.state.as_str(), status.account_id.as_str()),
        ("ready", TWO)
    );
    // It fills the name asked for next: anything else would replace the label.
    assert_eq!(status.account_display_name, "Alt");

    assert_eq!(pc.listed(), [row(ONE, "Main", true), row(TWO, "Alt", true)]);
    pc.switch(ONE).unwrap();
    assert_eq!(pc.signed_in(), files_only(ONE));
    pc.switch(TWO).unwrap();
    assert_eq!(pc.signed_in(), files_only(TWO));
}

#[test]
fn a_machine_the_launcher_has_not_migrated_works_as_before() {
    let pc = machine("epic-old-only");
    put(&pc.old_launcher(), "binary");
    // Both launchers are listed under the same name.
    list_as_installed(
        RegistryHive::LocalMachine,
        &pc.root.join("programs-x86/Epic Games"),
    );
    // The first capture is the folder 2.0.3 wrote.
    for (name, text) in [
        ("GameUserSettings.ini", old_settings(ONE)),
        ("registry_account_id.txt", ONE.to_string()),
    ] {
        crate::snapshot_crypto::write_encrypted_bytes(
            &pc.snapshot(ONE).join(name),
            text.as_bytes(),
        )
        .unwrap();
    }
    config_bridge::set_label(&*pc.ctx, "epic", ONE, "Main").unwrap();
    pc.capture_old(TWO, "Alt");

    assert_eq!(pc.listed(), [row(ONE, "Main", true), row(TWO, "Alt", true)]);
    for id in [ONE, TWO, ONE] {
        pc.switch(id).unwrap();
        assert_eq!(fs::read_to_string(pc.settings()).unwrap(), old_settings(id));
        assert_eq!(
            reg::fake::get(RegistryHive::CurrentUser, IDENTIFIERS, "AccountId").as_deref(),
            Some(id)
        );
    }
    assert_eq!(
        pc.service.resolve_executable(&*pc.ctx).unwrap(),
        pc.old_launcher().components().collect::<PathBuf>()
    );
    assert!(!pc.auth("auth.json").exists());
}

#[test]
fn the_credential_travels_with_its_account() {
    let pc = machine("epic-credential");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(ONE, Session::InFile);
    pc.capture_new(TWO, Session::InCredential);
    let stored = fs::read(pc.snapshot(TWO).join("credential.json")).unwrap();
    assert!(stored.starts_with(crate::snapshot_crypto::ENCRYPTED_HEADER));

    pc.switch(ONE).unwrap();
    assert_eq!(
        pc.signed_in(),
        files_only(ONE),
        "the launcher would open the session of the account that left"
    );
    pc.switch(TWO).unwrap();
    assert_eq!(pc.signed_in(), all(TWO));
    assert!(cred::read(TARGET).unwrap() == Some(credential(TWO)));

    pc.service.begin_setup(pc.ctx.clone(), Value::Null).unwrap();
    assert_eq!(pc.signed_in(), [None, None, None]);
}

#[test]
fn a_credential_that_fails_leaves_the_session_as_it_was() {
    let pc = machine("epic-credential-fails");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(ONE, Session::InFile);
    pc.capture_new(TWO, Session::InCredential);

    cred::fake::fail_writes(true);
    pc.switch(ONE)
        .expect_err("the live credential stayed there");
    assert_eq!(pc.signed_in(), all(TWO));

    cred::fake::fail_writes(false);
    cred::fake::fail_reads(true);
    pc.switch(ONE)
        .expect_err("the live credential was not read");
    cred::fake::fail_reads(false);
    assert_eq!(pc.signed_in(), all(TWO));
    pc.switch(ONE).unwrap();
    pc.switch(TWO).unwrap();
    assert_eq!(pc.signed_in(), all(TWO));
}

#[test]
fn a_switch_cut_halfway_puts_the_credential_back() {
    // Before each of the three parts, then before the account is recorded.
    for step in 0..=3 {
        for (from, to) in [
            (Session::InCredential, Session::InFile),
            (Session::InFile, Session::InCredential),
        ] {
            let pc = machine("epic-cut");
            put(&pc.new_launcher(), "binary");
            pc.capture_new(TWO, to);
            pc.capture_new(ONE, from);
            let before = pc.signed_in();
            interrupted::cut_switch(&pc.service, &*pc.ctx, TWO, step);

            pc.service.settle_at_startup(&*pc.ctx).unwrap();
            assert_eq!(pc.signed_in(), before, "cut at step {step}");
        }
    }
}

#[test]
fn a_signed_out_launcher_keeps_the_capture_it_had() {
    let pc = machine("epic-signed-out");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(TWO, Session::InFile);
    pc.capture_new(ONE, Session::InFile);
    // Signed out from the launcher: the name stays for the next sign-in.
    put(&pc.auth("auth.json"), auth_json(ONE, Session::InCredential));

    pc.switch(TWO).unwrap();
    pc.switch(ONE).unwrap();
    let auth = fs::read_to_string(pc.auth("auth.json")).unwrap();
    assert_eq!(auth, auth_json(ONE, Session::InFile));
}

#[test]
fn a_capture_with_no_session_file_keeps_the_one_it_had() {
    for session in [Session::InFile, Session::InCredential] {
        let pc = machine("epic-no-session-file");
        put(&pc.new_launcher(), "binary");
        pc.capture_new(TWO, Session::InFile);
        pc.capture_new(ONE, session);
        // The token and the credential are enough to capture the account.
        cred::write(TARGET, &credential(ONE)).unwrap();
        fs::remove_file(pc.auth("auth.json")).unwrap();

        pc.switch(TWO).unwrap();
        assert_eq!(pc.listed(), [row(ONE, "", true), row(TWO, "", true)]);
        pc.switch(ONE).unwrap();
        assert_eq!(pc.signed_in(), all(ONE));
    }
}

#[test]
fn a_session_nobody_can_name_is_never_replaced() {
    let pc = machine("epic-unnamed");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(TWO, Session::InFile);
    pc.capture_new(ONE, Session::InFile);
    put(&pc.auth("access-token-prod.dpapi"), "another format");
    let before = fs::read(pc.auth("auth.json")).unwrap();

    let error = pc
        .switch(TWO)
        .expect_err("the live session was replaced with no copy kept");
    assert_eq!(
        crate::platforms::descriptor::unnamed_session(&error),
        Some("Epic Games Launcher"),
        "{error}"
    );
    assert!(pc.service.begin_setup(pc.ctx.clone(), Value::Null).is_err());
    assert_eq!(fs::read(pc.auth("auth.json")).unwrap(), before);
}

// A sign-out may leave the credential behind, with no token that names it.
#[test]
fn a_credential_left_by_a_sign_out_stops_until_the_next_sign_in() {
    let pc = machine("epic-credential-left");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(TWO, Session::InFile);
    pc.capture_new(ONE, Session::InCredential);
    let sign_out = || {
        fs::remove_file(pc.auth("access-token-prod.dpapi")).unwrap();
        cred::write(TARGET, &credential(ONE)).unwrap();
    };
    sign_out();
    for refused in [pc.ask(Asked::Switch), pc.ask(Asked::Add)] {
        let error = refused.expect_err("a session nobody can name was replaced");
        assert!(
            error.contains("or sign back in if you already did"),
            "signing out again changes nothing: {error}"
        );
    }

    pc.sign_in_new(ONE, Session::InCredential);
    pc.switch(TWO).unwrap();
    assert_eq!(pc.signed_in(), files_only(TWO));

    sign_out();
    pc.service.forget(&*pc.ctx, ONE).unwrap();
    assert_eq!(pc.listed(), [row(TWO, "", true)]);
    assert!(cred::read(TARGET).unwrap() == Some(credential(ONE)));
}

#[test]
fn going_back_to_the_old_launcher_finds_its_captures() {
    let pc = machine("epic-back");
    put(&pc.old_launcher(), "binary");
    pc.capture_old(ONE, "Main");
    pc.capture_old(TWO, "Alt");
    pc.migrate();
    pc.capture_new(ONE, Session::InCredential);
    pc.capture_new(TWO, Session::InFile);

    fs::remove_file(pc.new_launcher()).unwrap();
    put(&pc.old_launcher(), "binary");
    pc.sign_in_old(TWO);
    pc.switch(ONE).unwrap();
    assert_eq!(
        fs::read_to_string(pc.settings()).unwrap(),
        old_settings(ONE)
    );

    // And the new captures outlive the switches of the old one.
    put(&pc.new_launcher(), "binary");
    pc.switch(ONE).unwrap();
    assert_eq!(pc.signed_in(), all(ONE));
    pc.switch(TWO).unwrap();
    assert_eq!(pc.signed_in(), files_only(TWO));
}

#[test]
fn a_launcher_installed_for_this_user_alone_is_found() {
    let pc = machine("epic-per-user");
    let folder = pc.root.join("elsewhere");
    put(&folder.join("EpicGamesLauncher.exe"), "binary");
    list_as_installed(RegistryHive::CurrentUser, &folder);

    assert_eq!(
        pc.service.resolve_executable(&*pc.ctx),
        Ok(folder.join("EpicGamesLauncher.exe"))
    );
    pc.capture_new(ONE, Session::InFile);
    assert_eq!(pc.listed(), [row(ONE, "", true)]);
}

#[test]
fn an_old_binary_left_behind_does_not_bring_the_old_launcher_back() {
    let pc = machine("epic-both");
    put(&pc.old_launcher(), "binary");
    assert!(pc.service.resolve_executable(&*pc.ctx).is_ok());
    put(&pc.new_launcher(), "binary");
    assert_eq!(
        pc.service.resolve_executable(&*pc.ctx).unwrap(),
        pc.new_launcher().components().collect::<PathBuf>()
    );
    pc.capture_new(ONE, Session::InFile);
    assert_eq!(pc.listed(), [row(ONE, "", true)]);
}

#[test]
fn a_path_set_before_the_migration_does_not_start_the_old_launcher() {
    let pc = machine("epic-path");
    let set_path = |path: &Path| {
        config_bridge::set_path_override(&*pc.ctx, "epic", path.to_str().unwrap()).unwrap();
    };
    let found = || {
        let path = pc.service.resolve_executable(&*pc.ctx).unwrap();
        fs::canonicalize(path).unwrap()
    };
    let at = |path: &Path| fs::canonicalize(path).unwrap();
    let custom = pc.root.join("custom/EpicGamesLauncher.exe");
    put(&pc.old_launcher(), "binary");
    put(&custom, "binary");
    set_path(&custom);
    assert_eq!(found(), at(&custom), "not migrated, the path decides");

    // The migration may leave the old binary where it was.
    put(&pc.new_launcher(), "binary");
    assert_eq!(found(), at(&pc.new_launcher()));
    set_path(&pc.old_launcher());
    assert_eq!(found(), at(&pc.new_launcher()));

    // The new launcher is in two places: the path says which.
    let folder = pc.root.join("elsewhere");
    let second = folder.join("EpicGamesLauncher.exe");
    put(&second, "binary");
    list_as_installed(RegistryHive::CurrentUser, &folder);
    assert_eq!(found(), at(&pc.new_launcher()));
    set_path(&second);
    assert_eq!(found(), at(&second));
}

#[test]
fn an_add_never_files_one_account_under_another() {
    // A sign-in to one account went no further than its folder, then the
    // account already listed signed in.
    let halfway = |tag: &str| {
        let pc = machine(tag);
        put(&pc.new_launcher(), "binary");
        pc.capture_new(ONE, Session::InFile);
        let started = pc.service.begin_setup(pc.ctx.clone(), Value::Null).unwrap();
        let cache = pc.root.join("local/com.epicgames.eglv2/cache/prod/account");
        fs::create_dir_all(cache.join(TWO)).unwrap();
        pc.sign_in_new(ONE, Session::InFile);
        (pc, started.setup_id)
    };
    let poll = |pc: &Machine, setup_id: &str| {
        let status = pc.service.get_setup_status(pc.ctx.clone(), setup_id);
        let status = status.unwrap();
        (status.state, status.account_id, status.already_listed)
    };
    let (pc, setup_id) = halfway("epic-add-mixed");
    let ended = ("ready".to_string(), ONE.to_string(), true);
    assert_eq!(poll(&pc, &setup_id), ended);
    assert!(!pc.snapshot(TWO).exists());
    drop(pc);

    // The folder names a session only when the session does not.
    let (pc, setup_id) = halfway("epic-add-unread");
    put(&pc.auth("access-token-prod.dpapi"), "another format");
    let ended = ("ready".to_string(), TWO.to_string(), false);
    assert_eq!(poll(&pc, &setup_id), ended);
}

/// What the player asks for while the launcher is replaced.
#[derive(Clone, Copy, Debug)]
enum Asked {
    Switch,
    Add,
}

/// `TWO` captured in both launchers, then `ONE` signed in to the new one and
/// not captured yet. The old one is still there, and names `ONE` too.
fn both_launchers(tag: &str) -> Machine {
    let pc = machine(tag);
    put(&pc.old_launcher(), "binary");
    pc.capture_old(TWO, "Alt");
    pc.sign_in_old(ONE);
    put(&pc.new_launcher(), "binary");
    pc.capture_new(TWO, Session::InFile);
    pc.sign_in_new(ONE, Session::InFile);
    pc
}

impl Machine {
    fn ask(&self, asked: Asked) -> Result<(), String> {
        match asked {
            Asked::Switch => self.switch(TWO),
            Asked::Add => self.service.begin(&*self.ctx).map(|_| ()),
        }
    }

    /// The new launcher's binary goes at look `from` and is back at look `to`,
    /// as while it updates itself.
    fn binary_gone(&self, from: usize, to: usize) {
        let binary = self.new_launcher();
        let aside = binary.with_extension("old");
        let probes = &self.service.probes;
        probes.looks.store(0, std::sync::atomic::Ordering::SeqCst);
        *probes.at_look.lock().unwrap() = Some(Box::new(move |look| {
            if look == from {
                fs::rename(&binary, &aside).unwrap();
            } else if look == to {
                fs::rename(&aside, &binary).unwrap();
            }
        }));
    }

    /// Whose session the capture of `id` holds.
    fn captured(&self, id: &str) -> Option<String> {
        let token = self.snapshot(id).join("access-token-prod.dpapi");
        let sealed = snapshot_crypto::read_decrypted_bytes(&token).ok()?;
        let text = String::from_utf8(crate::os::decrypt_bytes(&sealed).ok()?).unwrap();
        let owner = [ONE, TWO].into_iter().find(|id| text.contains(id));
        owner.map(str::to_string)
    }

    /// Puts the binary back if it is still gone. Returns the looks there were.
    fn binary_back(&self) -> usize {
        *self.service.probes.at_look.lock().unwrap() = None;
        let aside = self.new_launcher().with_extension("old");
        let _ = fs::rename(aside, self.new_launcher());
        count(&self.service.probes.looks)
    }
}

#[test]
fn a_launcher_replaced_during_an_operation_loses_no_session() {
    for asked in [Asked::Switch, Asked::Add] {
        let mut pc = both_launchers("epic-replaced");
        // Each look for the binary in turn misses it.
        for from in 0.. {
            pc.binary_gone(from, from + 1);
            let done = pc.ask(asked);
            if pc.binary_back() <= from {
                break;
            }
            let live = pc.signed_in() == files_only(ONE);
            let captured = pc.snapshot(ONE).join("auth.json").exists();
            assert!(live || captured, "{asked:?}, look {from} missed: {done:?}");
            if captured || done.is_ok() {
                drop(pc);
                pc = both_launchers("epic-replaced");
            }
        }
    }
}

#[test]
fn a_launcher_replaced_during_a_capture_mixes_no_accounts() {
    for asked in [Asked::Switch, Asked::Add] {
        for from in 0.. {
            let pc = both_launchers("epic-capture-mixed");
            // The old launcher still names the account captured before.
            pc.sign_in_old(TWO);
            let kept = pc.captured(TWO);
            pc.binary_gone(from, from + 1);
            let done = pc.ask(asked);
            let looks = pc.binary_back();
            assert_eq!(pc.captured(TWO), kept, "{asked:?}, look {from}: {done:?}");
            if looks <= from {
                break;
            }
        }
    }
}

#[test]
fn nothing_is_written_once_the_launcher_is_gone() {
    for asked in [Asked::Switch, Asked::Add] {
        let pc = both_launchers("epic-gone");
        // A switch checks the id before it starts.
        pc.binary_gone(usize::MAX, usize::MAX);
        pc.service.validate_account_id(TWO).unwrap();
        let checks = pc.binary_back();
        pc.binary_gone(checks + 1, usize::MAX);
        let stopped = pc.ask(asked);
        assert!(!pc.snapshot(ONE).exists(), "{asked:?}: {stopped:?}");
        assert_eq!(
            crate::platforms::descriptor::launcher_replaced(&stopped.unwrap_err()),
            Some("Epic Games Launcher")
        );
        assert_eq!(pc.signed_in(), files_only(ONE));

        pc.binary_back();
        pc.ask(asked).unwrap();
        assert!(pc.snapshot(ONE).join("auth.json").exists());
    }
}

#[test]
fn an_add_waits_for_the_launcher_to_be_back() {
    for from in 0.. {
        let pc = both_launchers("epic-add-gone");
        pc.sign_in_new(TWO, Session::InFile);
        let started = pc.service.begin_setup(pc.ctx.clone(), Value::Null).unwrap();
        pc.sign_in_new(ONE, Session::InFile);
        let poll = || {
            let status = pc.service.setup_status(&*pc.ctx, &started.setup_id);
            status.unwrap().state
        };

        pc.binary_gone(from, usize::MAX);
        let first = poll();
        if first != "ready" {
            assert!(first.starts_with("waiting_for_"), "look {from}: {first}");
            pc.binary_back();
            assert_eq!(poll(), "ready", "look {from}");
        }
        assert_eq!(pc.captured(ONE).as_deref(), Some(ONE), "look {from}");
        if pc.binary_back() <= from {
            break;
        }
    }
}

/// The launcher that updates itself to the new one during an add keeps it.
#[test]
fn an_add_follows_the_launcher_to_its_next_version() {
    let pc = machine("epic-add-migrates");
    put(&pc.old_launcher(), "binary");
    pc.capture_old(TWO, "Alt");
    let started = pc.service.begin_setup(pc.ctx.clone(), Value::Null).unwrap();
    put(&pc.new_launcher(), "binary");
    pc.sign_in_new(ONE, Session::InFile);
    let status = pc.service.setup_status(&*pc.ctx, &started.setup_id);
    assert_eq!(status.unwrap().account_id, ONE);
    assert_eq!(pc.captured(ONE).as_deref(), Some(ONE));
}

/// The session is written while the launcher closes: it may name an account
/// the folders did not.
#[test]
fn an_add_reads_the_account_again_once_the_launcher_is_closed() {
    for at in 0.. {
        let pc = machine("epic-add-late");
        put(&pc.new_launcher(), "binary");
        pc.capture_new(ONE, Session::InFile);
        let started = pc.service.begin_setup(pc.ctx.clone(), Value::Null).unwrap();
        let cache = pc.root.join("local/com.epicgames.eglv2/cache/prod/account");
        fs::create_dir_all(cache.join(TWO)).unwrap();
        pc.sign_in_new(ONE, Session::InFile);
        let session = pc.auth("access-token-prod.dpapi");
        put(&session, "another format");

        let probes = &pc.service.probes;
        probes.looks.store(0, std::sync::atomic::Ordering::SeqCst);
        *probes.at_look.lock().unwrap() = Some(Box::new(move |look| {
            if look == at {
                put(&session, token(ONE));
            }
        }));
        let polled = pc.service.setup_status(&*pc.ctx, &started.setup_id);
        assert_eq!(pc.captured(TWO), None, "look {at}: {polled:?}");
        if pc.binary_back() <= at {
            break;
        }
    }
}

#[test]
fn an_operation_never_starts_the_other_launcher() {
    let mut pc = both_launchers("epic-start");
    with_every_profile(&mut pc.service.descriptor, |profile| {
        profile.launch = serde_json::from_str("{}").ok();
    });
    let start = pc.service.generation().unwrap();
    fs::remove_file(pc.new_launcher()).unwrap();
    // Set for the old launcher, whose binary is still there.
    let old = pc.old_launcher();
    for by_hand in ["", old.to_str().unwrap()] {
        config_bridge::set_path_override(&*pc.ctx, "epic", by_hand).unwrap();
        assert_eq!(
            pc.service.launch(&*pc.ctx, start.profile).unwrap_err(),
            "Could not locate Epic Games Launcher executable"
        );
    }
}

#[test]
fn a_forgotten_account_does_not_come_back_from_the_launcher_cache() {
    let pc = machine("epic-forget");
    put(&pc.new_launcher(), "binary");
    pc.capture_new(ONE, Session::InFile);
    let cache = pc.root.join("local/com.epicgames.eglv2/cache/prod/account");
    for id in [ONE, TWO] {
        fs::create_dir_all(cache.join(id)).unwrap();
    }
    assert_eq!(pc.listed(), [row(ONE, "", true), row(TWO, "", false)]);

    pc.service.forget(&*pc.ctx, TWO).unwrap();
    assert_eq!(pc.listed(), [row(ONE, "", true)]);
}
