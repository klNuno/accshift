//! The shipped Antigravity descriptor: a session in the Windows Credential
//! Manager, and nothing that says whose it is.
#![cfg(windows)]

use super::*;
use crate::platforms::descriptor::cred::{self, Credential};
use crate::platforms::descriptor::load_embedded;

const FIRST: &str = "gemini:antigravity";
const UNIFIED: &str = "gemini:antigravity-unified";
const BOTH: [&str; 2] = [FIRST, UNIFIED];

struct Machine {
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    _credentials: cred::fake::Installed,
    _config: std::sync::MutexGuard<'static, ()>,
}

fn shipped() -> Descriptor {
    let mut loaded = load_embedded().0.into_iter();
    let found = loaded.find(|descriptor| descriptor.id == "antigravity");
    found.unwrap()
}

/// Never closes nor starts the app of the machine that runs the tests.
fn harmless(mut antigravity: Descriptor) -> Descriptor {
    for profile in antigravity.os.values_mut() {
        profile.close.processes.clear();
        profile.close.inside_install_dir.clear();
        profile.close.settle_ms = 0;
        profile.launch = None;
    }
    antigravity
}

fn on(root: &Path, antigravity: Descriptor, origin: DescriptorOrigin) -> DescriptorService {
    let at = |name: &str| root.join(name).display().to_string();
    DescriptorService::new(antigravity, origin)
        .with_environment([("LOCALAPPDATA", at("local")), ("APPDATA", at("roaming"))])
}

fn machine(tag: &str) -> Machine {
    let _config = config_guard();
    let root = scratch(&format!("antigravity-{tag}"));
    let app = root.join("local/Programs/antigravity");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("Antigravity.exe"), "exe").unwrap();
    Machine {
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service: on(&root, harmless(shipped()), DescriptorOrigin::Embedded),
        root,
        _credentials: cred::fake::install(),
        _config,
    }
}

impl Machine {
    /// Leaves `who` signed in, in these entries and in no other.
    fn sign_in(&self, who: &str, entries: &[&str]) {
        for target in BOTH {
            cred::delete(target).unwrap();
        }
        for target in entries {
            self.write(target, &format!("{who} in {target}"));
        }
    }

    fn write(&self, target: &str, blob: &str) {
        let credential = Credential {
            user: Some("antigravity".to_string()),
            comment: None,
            alias: None,
            persist: 2,
            blob: blob.as_bytes().to_vec(),
        };
        cred::write(target, &credential).unwrap();
    }

    fn entry(&self, target: &str) -> Option<String> {
        let found = cred::read(target).unwrap()?;
        assert_eq!(found.user.as_deref(), Some("antigravity"));
        assert_eq!(found.persist, 2);
        Some(String::from_utf8(found.blob).unwrap())
    }

    /// Exactly these entries are there, all of `who`.
    fn assert_signed_in(&self, who: &str, entries: &[&str]) {
        for target in BOTH {
            let expected = entries
                .contains(&target)
                .then(|| format!("{who} in {target}"));
            assert_eq!(self.entry(target), expected);
        }
    }

    /// Presses "+": the state it answers, the account, and the setup.
    fn begin(&self) -> SetupStatus {
        let begun = self.service.begin_setup(self.ctx.clone(), Value::Null);
        begun.unwrap()
    }

    fn poll(&self, setup: &SetupStatus) -> SetupStatus {
        let polled = self
            .service
            .get_setup_status(self.ctx.clone(), &setup.setup_id);
        polled.unwrap()
    }

    fn switch(&self, id: &str) {
        self.service.switch(&*self.ctx, id).unwrap();
        assert_eq!(
            self.service.current_account_id(&*self.ctx).as_deref(),
            Some(id)
        );
    }

    fn listed(&self) -> Vec<String> {
        let accounts = self.service.read_accounts(&*self.ctx).unwrap();
        assert!(accounts.iter().all(|account| account.snapshot_saved));
        accounts.into_iter().map(|a| a.account_id).collect()
    }

    /// "anna", signed in before accshift came, then "boris", added with "+".
    fn with_two_accounts(&self, entries: &[&str]) -> [String; 2] {
        self.sign_in("anna", entries);
        let anna = self.begin();
        assert_eq!(anna.state, "ready", "{}", anna.error_message);
        self.assert_signed_in("anna", entries);

        let setup = self.begin();
        assert_eq!(setup.state, "waiting_for_client");
        self.assert_signed_in("nobody", &[]);
        self.sign_in("boris", entries);
        let boris = self.poll(&setup);
        assert_eq!(boris.state, "ready", "{}", boris.error_message);
        assert_eq!(self.listed().len(), 2);
        [anna.account_id, boris.account_id]
    }
}

/// Which of the two entries the app uses is not known for sure.
#[test]
fn accounts_come_back_in_turn_whichever_entry_holds_them() {
    for entries in [&BOTH[..], &[FIRST], &[UNIFIED]] {
        let pc = machine("turns");
        let [anna, boris] = pc.with_two_accounts(entries);
        for _ in 0..2 {
            pc.switch(&anna);
            pc.assert_signed_in("anna", entries);
            pc.switch(&boris);
            pc.assert_signed_in("boris", entries);
        }
    }
}

/// Wrong guess: the session is under another name.
#[test]
fn an_add_that_finds_neither_entry_waits_and_erases_nothing() {
    const ELSEWHERE: &str = "gemini:antigravity-elsewhere";
    let pc = machine("no-entry");
    pc.write(ELSEWHERE, "a session");
    for _ in 0..2 {
        let setup = pc.begin();
        for _ in 0..2 {
            let status = pc.poll(&setup);
            assert_eq!(status.state, "waiting_for_client");
            assert_eq!(status.error_message, "");
        }
        pc.service
            .cancel_setup(pc.ctx.clone(), &setup.setup_id)
            .unwrap();
    }
    assert_eq!(pc.entry(ELSEWHERE).as_deref(), Some("a session"));
    assert_eq!(pc.listed(), Vec::<String>::new());
}

/// Nothing may be cleared on a guess about what is there.
#[test]
fn entries_that_cannot_be_read_stop_an_add_and_a_switch() {
    let pc = machine("unreadable");
    let [anna, boris] = pc.with_two_accounts(&BOTH);
    cred::fake::fail_reads(true);
    let begun = pc.service.begin_setup(pc.ctx.clone(), Value::Null);
    begun.unwrap_err();
    pc.service.switch(&*pc.ctx, &anna).unwrap_err();
    cred::fake::fail_reads(false);
    pc.assert_signed_in("boris", &BOTH);
    pc.switch(&anna);
    pc.switch(&boris);
    pc.assert_signed_in("boris", &BOTH);
}

/// The app writes its token again while it runs, and one entry may come after
/// the other.
#[test]
fn what_the_app_wrote_since_is_kept_when_the_account_leaves() {
    let pc = machine("renewed");
    let [anna, boris] = pc.with_two_accounts(&[UNIFIED]);
    pc.sign_in("boris", &BOTH);
    pc.write(UNIFIED, "renewed");
    pc.switch(&anna);
    pc.assert_signed_in("anna", &[UNIFIED]);
    pc.switch(&boris);
    assert_eq!(pc.entry(UNIFIED).as_deref(), Some("renewed"));
    assert_eq!(pc.entry(FIRST), Some(format!("boris in {FIRST}")));
}

/// One entry alone may be half a session.
#[test]
fn an_add_leaves_the_app_open_until_both_entries_are_written() {
    const APP: &str = "nothing-here.exe";
    let mut pc = machine("entries-late");
    pc.sign_in("anna", &BOTH);
    let anna = pc.begin().account_id;
    let mut descriptor = harmless(shipped());
    for profile in descriptor.os.values_mut() {
        assert!(profile.setup.settle_ms >= 10_000);
        profile.setup.settle_ms = 400;
        profile.close.processes = vec![APP.to_string()];
    }
    pc.service = on(&pc.root, descriptor, DescriptorOrigin::Embedded);
    *pc.service.probes.open.lock().unwrap() = Some(APP.to_string());
    let setup = pc.begin();
    pc.sign_in("boris", &[FIRST]);
    assert_eq!(pc.poll(&setup).state, "waiting_for_login");
    pc.sign_in("boris", &BOTH);
    assert_eq!(pc.poll(&setup).state, "waiting_for_login");
    std::thread::sleep(std::time::Duration::from_millis(450));
    let boris = pc.poll(&setup);
    assert_eq!(boris.state, "ready", "{}", boris.error_message);
    pc.switch(&anna);
    pc.switch(&boris.account_id);
    pc.assert_signed_in("boris", &BOTH);
}

#[test]
fn a_sign_out_in_the_app_leaves_the_copy_alone() {
    let pc = machine("signed-out");
    let [anna, boris] = pc.with_two_accounts(&BOTH);
    pc.sign_in("nobody", &[]);
    pc.switch(&anna);
    pc.switch(&boris);
    pc.assert_signed_in("boris", &BOTH);
}

/// The `agy` command shares the session and is never closed.
#[test]
fn only_the_app_of_its_own_folder_is_closed() {
    let pc = machine("plan");
    let [anna, _] = pc.with_two_accounts(&BOTH);
    let service = on(&pc.root, shipped(), DescriptorOrigin::Embedded);
    let plan = service.plan_switch(&*pc.ctx, &anna).unwrap();
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    let steps = |action| plan.steps.iter().filter(move |s| s.action == action);
    let app = pc.root.join("local/Programs/antigravity");
    let note = format!("only from {}", app.display()).replace('/', "\\");
    let closed: Vec<_> = steps(PlanAction::Close)
        .map(|step| (step.target.as_str(), step.note.replace('/', "\\")))
        .collect();
    let names = ["Antigravity.exe", "language_server.exe"];
    assert_eq!(closed, names.map(|name| (name, note.clone())));
    assert_eq!(steps(PlanAction::Restore).count(), 2);
    assert_eq!(steps(PlanAction::Launch).count(), 1);
}

/// Someone who tried the descriptor from a file of their own had it run under
/// the same id.
#[test]
fn accounts_of_a_user_descriptor_with_this_id_stay() {
    let mut pc = machine("was-a-file");
    let file = pc.root.join("platforms/antigravity.json");
    pc.service = on(&pc.root, harmless(shipped()), DescriptorOrigin::User(file));
    let [anna, boris] = pc.with_two_accounts(&BOTH);
    config_bridge::set_label(&*pc.ctx, "antigravity", &anna, "Work").unwrap();

    pc.service = on(&pc.root, harmless(shipped()), DescriptorOrigin::Embedded);
    assert_eq!(pc.listed().len(), 2);
    let accounts = pc.service.read_accounts(&*pc.ctx).unwrap();
    let work = accounts.iter().find(|account| account.account_id == anna);
    assert_eq!(work.unwrap().label, "Work");
    let current = pc.service.current_account_id(&*pc.ctx);
    assert_eq!(current.as_ref(), Some(&boris));
    pc.switch(&anna);
    pc.assert_signed_in("anna", &BOTH);
    pc.switch(&boris);
    pc.assert_signed_in("boris", &BOTH);
}

impl Machine {
    /// Signs `who` in as the app writes it, the address beside the token.
    fn sign_in_with_address(&self, who: &str) {
        self.sign_in(who, &[]);
        let session = serde_json::json!({
            "token": format!("token of {who}"),
            "id_token_email": format!("{who}@example.com"),
        });
        self.write(UNIFIED, &session.to_string());
    }

    fn storage(&self) -> Value {
        let path = self.root.join("roaming/Antigravity/app_storage.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    /// `who` clicked Continue in the app's own window about its terms.
    fn accept_terms(&self, who: &str) {
        let folder = self.root.join("roaming/Antigravity");
        fs::create_dir_all(&folder).unwrap();
        let storage = serde_json::json!({
            "theme": "dark",
            "agy.onboarding.lastLoginUsername": format!("{who}@example.com"),
            "agy.onboarding.lastLoginIsGcpTos": "false",
        });
        fs::write(folder.join("app_storage.json"), storage.to_string()).unwrap();
    }

    fn accepted_by(&self) -> Value {
        assert_eq!(self.storage()["theme"], "dark");
        self.storage()["agy.onboarding.lastLoginUsername"].clone()
    }

    fn labels(&self) -> Vec<(String, String)> {
        let accounts = self.service.read_accounts(&*self.ctx).unwrap().into_iter();
        accounts.map(|a| (a.account_id, a.label)).collect()
    }
}

// Regression: the app asks to accept its terms again when the account it opens
// on is not the one that accepted them last.
#[test]
fn the_terms_an_account_accepted_come_back_with_it() {
    let pc = machine("terms");
    pc.sign_in("anna", &[UNIFIED]);
    pc.accept_terms("anna");
    let anna = pc.begin().account_id;
    let setup = pc.begin();
    pc.sign_in("boris", &[UNIFIED]);
    let boris = pc.poll(&setup).account_id;
    pc.accept_terms("boris");
    for (id, who) in [(&anna, "anna"), (&boris, "boris"), (&anna, "anna")] {
        pc.switch(id);
        assert_eq!(pc.accepted_by(), format!("{who}@example.com"));
        assert_eq!(pc.storage()["agy.onboarding.lastLoginIsGcpTos"], "false");
    }
}

/// What a copy of an earlier version lacks is never made up: the app asks once.
#[test]
fn accounts_added_before_the_terms_were_kept_still_come_back() {
    let pc = machine("terms-before");
    let [anna, boris] = pc.with_two_accounts(&[UNIFIED]);
    pc.accept_terms("boris");
    pc.switch(&anna);
    pc.assert_signed_in("anna", &[UNIFIED]);
    assert_eq!(pc.accepted_by(), Value::Null, "the app will ask");
    pc.accept_terms("anna");
    for (id, who) in [(&boris, "boris"), (&anna, "anna")] {
        pc.switch(id);
        assert_eq!(pc.accepted_by(), format!("{who}@example.com"));
    }
    // An acceptance is no session: nobody is listed for it.
    pc.sign_in("nobody", &[]);
    let setup = pc.begin();
    assert_eq!(setup.state, "waiting_for_client");
    assert_eq!(pc.listed().len(), 2);
}

#[test]
fn an_account_goes_by_the_address_beside_its_token() {
    let pc = machine("address");
    pc.sign_in_with_address("anna");
    let anna = pc.begin();
    assert_eq!(anna.account_display_name, "anna@example.com");
    let setup = pc.begin();
    pc.sign_in_with_address("boris");
    let boris = pc.poll(&setup);
    assert_eq!(boris.account_display_name, "boris@example.com");
    let expected = [
        (anna.account_id.clone(), "anna@example.com".to_string()),
        (boris.account_id.clone(), "boris@example.com".to_string()),
    ];
    assert_eq!(pc.labels(), expected);

    // Nameless since an earlier version: each one gets its own address, whoever
    // signed in to the app since.
    for id in [&anna.account_id, &boris.account_id] {
        config_bridge::set_label(&*pc.ctx, "antigravity", id, "").unwrap();
    }
    pc.sign_in_with_address("carl");
    assert_eq!(pc.labels(), expected);
    config_bridge::set_label(&*pc.ctx, "antigravity", &anna.account_id, "Work").unwrap();
    pc.switch(&anna.account_id);
    assert_eq!(pc.labels()[0].1, "Work");
    // The row of Boris holds the session of Carl since that switch.
    assert_eq!(pc.labels()[1].1, "carl@example.com");
}

/// Regression: a name read in a session that left said who a row was, and
/// picking it opened somebody else.
#[test]
fn an_address_follows_the_session_its_row_holds() {
    let pc = machine("address-follows");
    pc.sign_in_with_address("anna");
    let anna = pc.begin().account_id;
    let setup = pc.begin();
    pc.sign_in_with_address("boris");
    let boris = pc.poll(&setup).account_id;
    // Carl signs in within the app, on the row of Boris.
    pc.sign_in_with_address("carl");
    pc.switch(&anna);
    let labels = |of_boris: &str| {
        [
            (anna.clone(), "anna@example.com".to_string()),
            (boris.clone(), of_boris.to_string()),
        ]
    };
    assert_eq!(pc.labels(), labels("carl@example.com"));
    pc.service.restore_previous(&*pc.ctx, &boris).unwrap();
    assert_eq!(pc.labels(), labels("boris@example.com"));
}
