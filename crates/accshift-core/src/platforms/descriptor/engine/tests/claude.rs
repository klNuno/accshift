//! The shipped Claude descriptor, on the app from its own installer and on the
//! one from the Microsoft Store.
#![cfg(windows)]

use super::*;
use crate::platforms::descriptor::hooks::claude::fake as fake_page;
use crate::platforms::descriptor::load_embedded;
use crate::platforms::descriptor::packages::fake;
use crate::platforms::descriptor::schema::Setup;

const ONE: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const TWO: &str = "22222222-aaaa-4bbb-8ccc-000000000002";
const THREE: &str = "33333333-aaaa-4bbb-8ccc-000000000003";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Install {
    Direct,
    Store,
}

const INSTALLS: [Install; 2] = [Install::Direct, Install::Store];

struct Machine {
    install: Install,
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    _registry: reg::fake::Installed,
    _config: std::sync::MutexGuard<'static, ()>,
}

fn shipped() -> Descriptor {
    let mut loaded = load_embedded().0.into_iter();
    loaded.find(|descriptor| descriptor.id == "claude").unwrap()
}

/// Never closes nor starts the app of the machine that runs the tests.
fn harmless(mut claude: Descriptor) -> Descriptor {
    for profile in claude.os.values_mut() {
        let next = profile.successor.as_deref_mut().unwrap();
        for launcher in [&mut next.close, &mut profile.close] {
            launcher.processes.clear();
            launcher.inside_install_dir.clear();
            launcher.settle_ms = 0;
        }
        profile.successor.as_deref_mut().unwrap().launch = None;
        profile.launch = None;
    }
    claude
}

fn on(root: &Path, claude: Descriptor, origin: DescriptorOrigin) -> DescriptorService {
    let at = |name: &str| root.join(name).display().to_string();
    DescriptorService::new(claude, origin)
        .with_environment([("LOCALAPPDATA", at("local")), ("APPDATA", at("roaming"))])
}

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn machine(install: Install, tag: &str) -> Machine {
    let _config = config_guard();
    let root = scratch(&format!("claude-{tag}-{install:?}"));
    let _registry = reg::fake::install();
    let package = root.join("Claude_1.0.0.0_x64__pzs8sxrjxfjjc");
    match install {
        Install::Direct => {
            fake::install(&[]);
            put(&root.join("local/AnthropicClaude/claude.exe"), "exe");
        }
        Install::Store => {
            put(&package.join("app/Claude.exe"), "exe");
            fake::install(&[("Claude_pzs8sxrjxfjjc!Claude", package)]);
        }
    }
    Machine {
        install,
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service: on(&root, harmless(shipped()), DescriptorOrigin::Embedded),
        root,
        _registry,
        _config,
    }
}

impl Machine {
    fn data(&self, name: &str) -> PathBuf {
        let folder = match self.install {
            Install::Direct => "roaming/Claude",
            Install::Store => "local/Claude-Data/claude_pzs8sxrjxfjjc",
        };
        self.root.join(folder).join(name)
    }

    fn config(&self) -> Value {
        serde_json::from_slice(&fs::read(self.data("config.json")).unwrap()).unwrap()
    }

    /// Changes what the app wrote, `null` to take a member away.
    fn edit(&self, members: &[(&str, Value)]) {
        let path = self.data("config.json");
        let mut config = if path.exists() {
            self.config()
        } else {
            serde_json::json!({ "locale": "fr-FR", "window": { "width": 1200 } })
        };
        for (name, value) in members {
            config[*name] = value.clone();
        }
        config.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        put(&path, &config.to_string());
    }

    fn sign_in(&self, id: &str) {
        self.edit(&[
            ("lastKnownAccountUuid", id.into()),
            ("lastActiveOrgUuid", format!("org of {id}").into()),
            ("oauth:tokenCacheV2", format!("token of {id}").into()),
            ("oauth:tokenCache", format!("old token of {id}").into()),
        ]);
        put(&self.data("Network/Cookies"), &format!("cookies of {id}"));
    }

    /// Whose session each part of the live state holds.
    fn owners(&self) -> [Option<String>; 5] {
        let config = self.config();
        let part = |text: &str| Some(text.rsplit(' ').next().unwrap().to_string());
        let member = |name: &str| config[name].as_str().and_then(part);
        let cookies = fs::read_to_string(self.data("Network/Cookies")).ok();
        [
            member("lastKnownAccountUuid"),
            member("lastActiveOrgUuid"),
            member("oauth:tokenCacheV2"),
            member("oauth:tokenCache"),
            cookies.as_deref().and_then(part),
        ]
    }

    fn assert_signed_in(&self, id: Option<&str>) {
        let expected = [(); 5].map(|()| id.map(String::from));
        assert_eq!(self.owners(), expected, "{:?}", self.install);
        let config = self.config();
        assert_eq!(config["locale"], "fr-FR", "the app's settings changed");
        assert_eq!(config["window"]["width"], 1200);
        assert_eq!(self.service.current_account_id(&*self.ctx).as_deref(), id);
    }

    fn begin(&self) -> Result<SetupStatus, crate::error::PlatformError> {
        self.service.begin_setup(self.ctx.clone(), Value::Null)
    }

    fn poll(&self, setup: &SetupStatus) -> (String, String) {
        let status = self
            .service
            .get_setup_status(self.ctx.clone(), &setup.setup_id)
            .unwrap();
        (status.state, status.account_id)
    }

    fn switch(&self, id: &str) -> Result<(), String> {
        self.service.switch(&*self.ctx, id)
    }

    fn listed(&self) -> Vec<(String, bool)> {
        let accounts = self.service.read_accounts(&*self.ctx).unwrap();
        let mut accounts: Vec<_> = accounts
            .into_iter()
            .map(|account| (account.account_id, account.snapshot_saved))
            .collect();
        accounts.sort();
        accounts
    }

    /// `ONE`, signed in before accshift came, then `TWO`, added with "+".
    fn with_two_accounts(self) -> Self {
        self.sign_in(ONE);
        let adopted = self.begin().unwrap();
        assert_eq!(
            (adopted.state.as_str(), adopted.account_id.as_str()),
            ("ready", ONE)
        );
        self.assert_signed_in(Some(ONE));

        let setup = self.begin().unwrap();
        assert_eq!(setup.state, "waiting_for_client");
        self.assert_signed_in(None);
        self.sign_in(TWO);
        assert_eq!(self.poll(&setup), ("ready".into(), TWO.into()));
        assert_eq!(self.listed(), [(ONE.into(), true), (TWO.into(), true)]);
        self
    }

    fn files(&self) -> [Option<Vec<u8>>; 2] {
        ["config.json", "Network/Cookies"].map(|name| fs::read(self.data(name)).ok())
    }

    /// Neither "+" nor a switch goes on, and the user is told why.
    fn assert_stops(&self, others: &[&str]) {
        let before = self.files();
        let mut errors = vec![self.begin().unwrap_err().message];
        errors.extend(others.iter().map(|id| self.switch(id).unwrap_err()));
        for error in errors {
            let named = crate::platforms::descriptor::unnamed_sign_in(&error);
            assert_eq!(named, Some("Claude"), "{error}");
            assert!(!error.contains("Sign out"), "{error}");
            assert!(error.contains("Do not sign out there."), "{error}");
        }
        assert!(self.files() == before, "the session changed");
    }
}

#[test]
fn accounts_come_back_in_turn_on_both_installs() {
    for install in INSTALLS {
        let claude = machine(install, "turns").with_two_accounts();
        for id in [ONE, TWO, ONE, TWO] {
            claude.switch(id).unwrap();
            claude.assert_signed_in(Some(id));
        }
    }
}

/// The app writes its tokens and its cookies again while it runs.
#[test]
fn what_the_app_renewed_is_kept_when_the_account_leaves() {
    for install in INSTALLS {
        let claude = machine(install, "renewed").with_two_accounts();
        claude.edit(&[("oauth:tokenCacheV2", "renewed for TWO".into())]);
        put(&claude.data("Network/Cookies"), "renewed cookies");
        claude.switch(ONE).unwrap();
        claude.assert_signed_in(Some(ONE));
        claude.switch(TWO).unwrap();
        assert_eq!(claude.config()["oauth:tokenCacheV2"], "renewed for TWO");
        let cookies = fs::read_to_string(claude.data("Network/Cookies"));
        assert_eq!(cookies.unwrap(), "renewed cookies");
    }
}

/// Wrong guess: the app is signed in and keeps its tokens under other names.
#[test]
fn an_id_without_a_token_stops_and_erases_nothing() {
    for install in INSTALLS {
        let lose_the_tokens = |claude: &Machine| {
            claude.edit(&[
                ("oauth:tokenCacheV2", Value::Null),
                ("oauth:tokenCache", Value::Null),
                ("session", "somewhere else".into()),
            ])
        };
        let claude = machine(install, "no-token");
        claude.sign_in(ONE);
        lose_the_tokens(&claude);
        claude.assert_stops(&[]);
        assert_eq!(claude.listed(), [(ONE.into(), false)], "no copy to offer");
        // It was only signed out: signing in is all it takes.
        claude.sign_in(ONE);
        assert_eq!(claude.begin().unwrap().account_id, ONE);
        drop(claude);

        let claude = machine(install, "no-token-third").with_two_accounts();
        claude.sign_in(THREE);
        lose_the_tokens(&claude);
        claude.assert_stops(&[ONE, TWO]);
        let listed = [(ONE, true), (TWO, true), (THREE, false)];
        assert_eq!(claude.listed(), listed.map(|(id, copy)| (id.into(), copy)));
    }
}

/// A copy the account has does not make up for a session nobody saw.
#[test]
fn an_add_leaves_a_listed_account_whose_session_it_does_not_see() {
    for install in INSTALLS {
        let claude = machine(install, "listed-no-token").with_two_accounts();
        claude.edit(&[
            ("oauth:tokenCacheV2", Value::Null),
            ("oauth:tokenCache", Value::Null),
            ("session", "somewhere else".into()),
        ]);
        let before = claude.files();
        let setup = claude.begin().unwrap();
        assert_eq!(claude.poll(&setup).0, "waiting_for_client");
        assert!(claude.files() == before, "the session changed");
        claude.edit(&[("session", Value::Null)]);
        claude.sign_in(THREE);
        assert_eq!(claude.poll(&setup), ("ready".into(), THREE.into()));
        claude.switch(TWO).unwrap();
        claude.assert_signed_in(Some(TWO));
    }
}

/// The app has renamed its token cache once, and left the old one in place.
#[test]
fn a_token_cache_of_a_later_version_goes_with_its_account() {
    for install in INSTALLS {
        let claude = machine(install, "later-version").with_two_accounts();
        let third = |claude: &Machine| claude.config().get("oauth:tokenCacheV3").cloned();
        claude.edit(&[("oauth:tokenCacheV3", "newer token of TWO".into())]);
        claude.switch(ONE).unwrap();
        claude.assert_signed_in(Some(ONE));
        assert_eq!(third(&claude), None);
        claude.edit(&[
            ("oauth:tokenCacheV3", "newer token of ONE".into()),
            ("oauth:tokenCacheV2", Value::Null),
            ("oauth:tokenCache", Value::Null),
        ]);
        claude.switch(TWO).unwrap();
        claude.assert_signed_in(Some(TWO));
        assert_eq!(third(&claude), Some("newer token of TWO".into()));
        claude.switch(ONE).unwrap();
        assert_eq!(third(&claude), Some("newer token of ONE".into()));
        assert_eq!(claude.config().get("oauth:tokenCacheV2"), None);
    }
}

/// The web session is in the cookies: the tokens alone are half an account.
#[test]
fn a_session_without_its_cookies_is_neither_listed_nor_erased() {
    for install in INSTALLS {
        let claude = machine(install, "no-cookies");
        claude.sign_in(ONE);
        fs::remove_file(claude.data("Network/Cookies")).unwrap();
        claude.assert_stops(&[]);
        assert_eq!(claude.listed(), [(ONE.into(), false)], "no copy to offer");
    }
}

/// The copy it has may be of tokens the app has replaced since.
#[test]
fn a_listed_account_without_its_cookies_keeps_its_last_tokens() {
    for install in INSTALLS {
        let claude = machine(install, "no-cookies-listed").with_two_accounts();
        claude.edit(&[("oauth:tokenCacheV2", "renewed for TWO".into())]);
        fs::remove_file(claude.data("Network/Cookies")).unwrap();
        claude.assert_stops(&[ONE]);
        put(&claude.data("Network/Cookies"), "cookies of TWO");
        claude.switch(ONE).unwrap();
        claude.switch(TWO).unwrap();
        assert_eq!(claude.config()["oauth:tokenCacheV2"], "renewed for TWO");
    }
}

/// Runs until closed, and is closed 400 ms after a sign-in.
fn stays_open(claude: &mut Machine, change: impl Fn(&mut Setup)) {
    const APP: &str = "nothing-here.exe";
    let mut descriptor = harmless(shipped());
    for profile in descriptor.os.values_mut() {
        let next = profile.successor.as_deref_mut().unwrap();
        for (close, setup) in [
            (&mut next.close, &mut next.setup),
            (&mut profile.close, &mut profile.setup),
        ] {
            assert!(setup.settle_ms > 30_000);
            setup.settle_ms = 400;
            close.processes = vec![APP.to_string()];
            change(setup);
        }
    }
    claude.service = on(&claude.root, descriptor, DescriptorOrigin::Embedded);
    *claude.service.probes.open.lock().unwrap() = Some(APP.to_string());
}

fn wait_for_the_app_to_settle() {
    std::thread::sleep(std::time::Duration::from_millis(450));
}

/// Closing it at each look would leave no time to do anything in it.
#[test]
fn an_add_does_not_close_the_app_again_and_again() {
    for install in INSTALLS {
        let mut claude = machine(install, "cookies-never").with_two_accounts();
        stays_open(&mut claude, |_| {});
        let setup = claude.begin().unwrap();
        claude.sign_in(THREE);
        fs::remove_file(claude.data("Network/Cookies")).unwrap();
        let launched = launches(&claude.service);
        assert_eq!(claude.poll(&setup).0, "waiting_for_login");
        wait_for_the_app_to_settle();
        assert_eq!(claude.poll(&setup).0, "waiting_for_login");
        assert_eq!(launches(&claude.service), launched, "never closed");
        drop(claude);

        // What the capture needs is missing once the app is closed only.
        let mut claude = machine(install, "closed-in-vain").with_two_accounts();
        stays_open(&mut claude, |setup| {
            let never = serde_json::json!({ "kind": "sinceStart", "ms": 3_600_000 });
            setup.confirm.push(serde_json::from_value(never).unwrap());
        });
        let setup = claude.begin().unwrap();
        claude.sign_in(THREE);
        assert_eq!(claude.poll(&setup).0, "waiting_for_login");
        let launched = launches(&claude.service);
        for closed in 1..=2 {
            wait_for_the_app_to_settle();
            for _ in 0..3 {
                assert_eq!(claude.poll(&setup).0, "waiting_for_login");
                assert_eq!(launches(&claude.service), launched + closed);
            }
        }
    }
}

/// The app writes its cookies up to 30 s after a sign-in.
#[test]
fn an_add_leaves_the_app_open_until_its_cookies_are_written() {
    for install in INSTALLS {
        let mut claude = machine(install, "cookies-late").with_two_accounts();
        stays_open(&mut claude, |_| {});
        let setup = claude.begin().unwrap();
        claude.sign_in(THREE);
        put(&claude.data("Network/Cookies"), "nobody yet");
        assert_eq!(claude.poll(&setup).0, "waiting_for_login");
        put(&claude.data("Network/Cookies"), "cookies of THREE");
        assert_eq!(claude.poll(&setup).0, "waiting_for_login");
        wait_for_the_app_to_settle();
        assert_eq!(claude.poll(&setup), ("ready".into(), THREE.into()));
        claude.switch(ONE).unwrap();
        claude.switch(THREE).unwrap();
        let cookies = fs::read_to_string(claude.data("Network/Cookies"));
        assert_eq!(cookies.unwrap(), "cookies of THREE");
    }
}

/// Wrong guess: neither the id nor the tokens are where the descriptor looks.
/// The cookies alone would be the session.
#[test]
fn an_add_that_finds_no_name_waits_and_erases_nothing() {
    for install in INSTALLS {
        let claude = machine(install, "no-names");
        claude.edit(&[("account", "somewhere else".into())]);
        put(&claude.data("Network/Cookies"), "a session");
        let before = claude.files();
        let setup = claude.begin().unwrap();
        for _ in 0..2 {
            assert_eq!(claude.poll(&setup).0, "waiting_for_client");
        }
        assert!(claude.files() == before, "the session changed");
        assert_eq!(claude.listed(), []);
    }
}

#[test]
fn an_id_nobody_can_read_stops_and_erases_nothing() {
    for install in INSTALLS {
        let claude = machine(install, "bad-id").with_two_accounts();
        claude.edit(&[("lastKnownAccountUuid", "not an id".into())]);
        claude.assert_stops(&[ONE]);
    }
}

#[test]
fn an_app_with_nobody_signed_in_takes_the_first_account() {
    for install in INSTALLS {
        let claude = machine(install, "fresh");
        claude.edit(&[]);
        put(&claude.data("Network/Cookies"), "no session");
        let setup = claude.begin().unwrap();
        assert_eq!(setup.state, "waiting_for_client");
        // The id comes before its token.
        claude.edit(&[("lastKnownAccountUuid", ONE.into())]);
        assert_eq!(claude.poll(&setup).0, "waiting_for_client");
        claude.sign_in(ONE);
        assert_eq!(claude.poll(&setup), ("ready".into(), ONE.into()));
    }
}

/// A sign-out keeps the id and takes the tokens: the copy made before stays.
#[test]
fn a_sign_out_in_the_app_leaves_the_copy_alone() {
    for install in INSTALLS {
        let claude = machine(install, "signed-out").with_two_accounts();
        claude.edit(&[
            ("oauth:tokenCacheV2", Value::Null),
            ("oauth:tokenCache", Value::Null),
        ]);
        put(&claude.data("Network/Cookies"), "no session");
        claude.switch(ONE).unwrap();
        claude.assert_signed_in(Some(ONE));
        claude.switch(TWO).unwrap();
        claude.assert_signed_in(Some(TWO));
    }
}

/// Half a write of the account that leaves would be applied to the cookies of
/// the next one.
#[test]
fn the_cookies_of_two_accounts_are_never_mixed() {
    for install in INSTALLS {
        let claude = machine(install, "journal").with_two_accounts();
        let journal = claude.data("Network/Cookies-journal");
        put(&journal, "half a write");
        claude.switch(ONE).unwrap();
        assert!(!journal.exists());
        claude.switch(TWO).unwrap();
        assert_eq!(fs::read_to_string(&journal).unwrap(), "half a write");
        claude.begin().unwrap();
        assert!(!journal.exists());
        assert!(!claude.data("Network/Cookies").exists());
    }
}

/// The command-line tool has the same file name and its own folder.
#[test]
fn only_the_app_of_its_own_folder_is_closed() {
    for install in INSTALLS {
        let claude = machine(install, "plan").with_two_accounts();
        let service = on(&claude.root, shipped(), DescriptorOrigin::Embedded);
        let plan = service.plan_switch(&*claude.ctx, ONE).unwrap();
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
        let closed: Vec<_> = plan
            .steps
            .iter()
            .filter(|step| step.action == PlanAction::Close)
            .collect();
        assert_eq!(closed.len(), 1);
        let folder = match install {
            Install::Direct => claude.root.join("local/AnthropicClaude"),
            Install::Store => claude.root.join("Claude_1.0.0.0_x64__pzs8sxrjxfjjc"),
        };
        let note = closed[0].note.replace('/', "\\");
        let folder = folder.display().to_string().replace('/', "\\");
        assert_eq!(note, format!("only from {folder}"));

        // The tokens, the ids and the cookies, and no write left in progress.
        let count = |action| plan.steps.iter().filter(|s| s.action == action).count();
        assert_eq!(count(PlanAction::Restore), 3, "{:?}", plan.steps);
        assert_eq!(count(PlanAction::Delete), 1, "{:?}", plan.steps);
        assert!(plan.steps.iter().any(|s| s.action == PlanAction::Launch));
    }
}

/// Someone who tried the descriptor from a file of their own had it run under
/// the same id.
#[test]
fn accounts_of_a_user_descriptor_with_this_id_stay() {
    for install in INSTALLS {
        let mut claude = machine(install, "was-a-file");
        let file = claude.root.join("platforms/claude.json");
        claude.service = on(
            &claude.root,
            harmless(shipped()),
            DescriptorOrigin::User(file),
        );
        let mut claude = claude.with_two_accounts();
        config_bridge::set_label(&*claude.ctx, "claude", ONE, "Work").unwrap();

        claude.service = on(
            &claude.root,
            harmless(shipped()),
            DescriptorOrigin::Embedded,
        );
        assert_eq!(claude.listed(), [(ONE.into(), true), (TWO.into(), true)]);
        let accounts = claude.service.read_accounts(&*claude.ctx).unwrap();
        let work = accounts.iter().find(|account| account.account_id == ONE);
        assert_eq!(work.unwrap().label, "Work");
        for id in [ONE, TWO] {
            claude.switch(id).unwrap();
            claude.assert_signed_in(Some(id));
        }
    }
}

impl Machine {
    /// Has the page of the app store what it was told about these accounts.
    fn tell(&self, accounts: &[(&str, &str)]) {
        let page = self.data("IndexedDB/https_claude.ai_0.indexeddb.leveldb");
        fs::create_dir_all(&page).unwrap();
        fs::write(page.join("000003.log"), fake_page::log(accounts)).unwrap();
    }

    fn label(&self, id: &str) -> String {
        let accounts = self.service.read_accounts(&*self.ctx).unwrap();
        let found = accounts.into_iter().find(|a| a.account_id == id);
        found.unwrap().label
    }
}

// Regression: the app names its account by itself, so the list had it before
// any copy of it, and picking it only said that there was none.
#[test]
fn the_account_that_is_signed_in_can_be_picked_before_it_is_added() {
    for install in INSTALLS {
        let claude = machine(install, "pick");
        claude.sign_in(ONE);
        assert_eq!(claude.listed(), [(ONE.into(), false)]);
        let plan = claude.service.plan_switch(&*claude.ctx, ONE).unwrap();
        let failing = |warning: &String| warning.contains("No snapshot");
        assert!(!plan.warnings.iter().any(failing), "{:?}", plan.warnings);

        claude.switch(ONE).unwrap();
        claude.assert_signed_in(Some(ONE));
        assert_eq!(claude.listed(), [(ONE.into(), true)]);
        claude.with_two_accounts_after(TWO).switch(ONE).unwrap();
    }
}

impl Machine {
    /// Adds `id`, one more account.
    fn with_two_accounts_after(self, id: &str) -> Self {
        let setup = self.begin().unwrap();
        assert_eq!(setup.state, "waiting_for_client");
        self.sign_in(id);
        assert_eq!(self.poll(&setup), ("ready".into(), id.into()));
        self
    }
}

// Regression: Google signs back in to the account the browser knows, without a
// question, and the add waited for another one for ever.
#[test]
fn an_add_ends_when_the_browser_signs_in_to_a_listed_account() {
    for install in INSTALLS {
        for again in [ONE, TWO] {
            let claude = machine(install, "same").with_two_accounts();
            config_bridge::set_label(&*claude.ctx, "claude", again, "Work").unwrap();
            let setup = claude.begin().unwrap();
            assert_eq!(claude.poll(&setup).0, "waiting_for_client");
            claude.sign_in(again);
            claude.edit(&[("oauth:tokenCacheV2", "newer token".into())]);
            let status = claude
                .service
                .get_setup_status(claude.ctx.clone(), &setup.setup_id)
                .unwrap();
            assert_eq!(status.state, "ready");
            assert!(status.already_listed);
            assert_eq!(status.account_id, again);
            assert_eq!(status.account_display_name, "Work");
            assert_eq!(claude.listed(), [(ONE.into(), true), (TWO.into(), true)]);

            let other = if again == ONE { TWO } else { ONE };
            claude.switch(other).unwrap();
            claude.assert_signed_in(Some(other));
            claude.switch(again).unwrap();
            assert_eq!(claude.config()["oauth:tokenCacheV2"], "newer token");
        }
    }
}

/// The CLI may switch while an add waits in the window.
#[test]
fn a_switch_made_during_an_add_is_not_a_sign_in() {
    for install in INSTALLS {
        let claude = machine(install, "switch-while").with_two_accounts();
        let setup = claude.begin().unwrap();
        wait_a_moment();
        claude.switch(ONE).unwrap();
        for _ in 0..2 {
            assert_eq!(claude.poll(&setup).0, "waiting_for_client");
        }
        claude.assert_signed_in(Some(ONE));
    }
}

/// Past the millisecond the flow began in.
fn wait_a_moment() {
    std::thread::sleep(Duration::from_millis(5));
}

#[test]
fn an_account_goes_by_the_address_the_page_knows() {
    for install in INSTALLS {
        let claude = machine(install, "address");
        claude.sign_in(ONE);
        assert_eq!(claude.label(ONE), "");
        claude.tell(&[(TWO, "two@example.com")]);
        assert_eq!(claude.label(ONE), "", "the address of somebody else");
        claude.tell(&[(TWO, "two@example.com"), (ONE, "one@example.com")]);
        assert_eq!(claude.label(ONE), "one@example.com");

        let adopted = claude.begin().unwrap();
        assert_eq!(adopted.account_display_name, "one@example.com");
        let setup = claude.begin().unwrap();
        claude.sign_in(TWO);
        let status = claude
            .service
            .get_setup_status(claude.ctx.clone(), &setup.setup_id)
            .unwrap();
        assert_eq!(status.account_display_name, "two@example.com");

        // Stored by now: the page forgets the account that left.
        claude.tell(&[]);
        assert_eq!(claude.label(ONE), "one@example.com");
        assert_eq!(claude.label(TWO), "two@example.com");
    }
}

/// Added before accshift could tell the address, an account is stored with its
/// id for a name.
#[test]
fn an_address_takes_the_place_of_an_id_and_never_of_a_name() {
    for install in INSTALLS {
        let claude = machine(install, "renamed").with_two_accounts();
        config_bridge::set_label(&*claude.ctx, "claude", ONE, &ONE.to_uppercase()).unwrap();
        config_bridge::set_label(&*claude.ctx, "claude", TWO, "Work").unwrap();
        claude.tell(&[(ONE, "one@example.com"), (TWO, "two@example.com")]);
        assert_eq!(claude.label(TWO), "Work");
        claude.switch(ONE).unwrap();
        assert_eq!(claude.label(ONE), "one@example.com");

        for id in [ONE, TWO, ONE] {
            claude.switch(id).unwrap();
        }
        claude.tell(&[]);
        assert_eq!(claude.label(ONE), "one@example.com");
        assert_eq!(claude.label(TWO), "Work");
    }
}
