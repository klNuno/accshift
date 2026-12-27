//! The shipped ChatGPT descriptor: one sign-in file, shared with the `codex`
//! command, and the app from the Microsoft Store.
#![cfg(windows)]

use super::*;
use crate::platforms::descriptor::load_embedded;
use crate::platforms::descriptor::packages::fake;

const ADA: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const BOB: &str = "22222222-aaaa-4bbb-8ccc-000000000002";

struct Machine {
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    _config: std::sync::MutexGuard<'static, ()>,
}

fn shipped() -> Descriptor {
    let mut loaded = load_embedded().0.into_iter();
    loaded.find(|found| found.id == "chatgpt").unwrap()
}

/// Never closes nor starts the app of the machine that runs the tests.
fn harmless(mut chatgpt: Descriptor) -> Descriptor {
    for profile in chatgpt.os.values_mut() {
        profile.close.processes.clear();
        profile.close.inside_install_dir.clear();
        profile.close.settle_ms = 0;
        profile.launch = None;
    }
    chatgpt
}

fn on(root: &Path, chatgpt: Descriptor, origin: DescriptorOrigin) -> DescriptorService {
    DescriptorService::new(chatgpt, origin)
        .with_environment([("USERPROFILE", root.join("home").display().to_string())])
}

fn machine(tag: &str, origin: DescriptorOrigin) -> Machine {
    let _config = config_guard();
    let root = scratch(&format!("chatgpt-{tag}"));
    let package = root.join("OpenAI.Codex_1.0.0.0_x64__2p2nqsd0c76g0");
    fs::create_dir_all(package.join("app")).unwrap();
    fs::write(package.join("app/ChatGPT.exe"), "exe").unwrap();
    fake::install(&[("OpenAI.Codex_2p2nqsd0c76g0!App", package)]);
    fs::create_dir_all(root.join("home/.codex")).unwrap();
    fs::write(root.join("home/.codex/config.toml"), "model = \"kept\"").unwrap();
    Machine {
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service: on(&root, harmless(shipped()), origin),
        root,
        _config,
    }
}

/// The sign-in file as the app writes it. Its ID token holds the address.
fn session(id: &str, who: &str, refresh: &str) -> Value {
    use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
    let part = |value: Value| BASE64_URL_SAFE_NO_PAD.encode(value.to_string());
    let claims = serde_json::json!({ "email": format!("{who}@example.com") });
    let header = serde_json::json!({ "alg": "RS256" });
    serde_json::json!({
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": format!("{}.{}.signature", part(header), part(claims)),
            "access_token": format!("access of {who}"),
            "refresh_token": refresh,
            "account_id": id,
        },
        "last_refresh": "2026-12-01T00:00:00Z",
    })
}

impl Machine {
    fn auth(&self) -> PathBuf {
        self.root.join("home/.codex/auth.json")
    }

    fn write(&self, session: &Value) {
        fs::write(self.auth(), session.to_string()).unwrap();
    }

    fn live(&self) -> Option<Value> {
        let config = fs::read_to_string(self.root.join("home/.codex/config.toml"));
        assert_eq!(config.unwrap(), "model = \"kept\"", "the settings changed");
        let bytes = fs::read(self.auth()).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    fn begin(&self) -> SetupStatus {
        let begun = self.service.begin_setup(self.ctx.clone(), Value::Null);
        begun.unwrap()
    }

    fn switch(&self, id: &str) {
        self.service.switch(&*self.ctx, id).unwrap();
        let current = self.service.current_account_id(&*self.ctx);
        assert_eq!(current.as_deref(), Some(id));
    }

    /// Each account and the name it is shown with, all with a copy.
    fn listed(&self) -> [(String, String); 2] {
        let accounts = self.service.read_accounts(&*self.ctx).unwrap();
        assert!(accounts.iter().all(|account| account.snapshot_saved));
        let names = accounts.into_iter().map(|a| (a.account_id, a.label));
        let mut names: Vec<_> = names.collect();
        names.sort();
        names.try_into().unwrap()
    }

    /// Ada, signed in before accshift came, then Bob, added with "+".
    fn with_two_accounts(self) -> Self {
        self.write(&session(ADA, "ada", "ada 1"));
        let ada = self.begin();
        assert_eq!(
            (ada.state.as_str(), ada.account_id.as_str()),
            ("ready", ADA)
        );
        assert_eq!(self.live(), Some(session(ADA, "ada", "ada 1")));

        let setup = self.begin();
        assert_eq!(setup.state, "waiting_for_client");
        assert_eq!(self.live(), None);
        self.write(&session(BOB, "bob", "bob 1"));
        let bob = self
            .service
            .get_setup_status(self.ctx.clone(), &setup.setup_id);
        let bob = bob.unwrap();
        assert_eq!(
            (bob.state.as_str(), bob.account_id.as_str()),
            ("ready", BOB)
        );
        assert_eq!(self.listed(), named());
        self
    }
}

fn named() -> [(String, String); 2] {
    [(ADA, "ada@example.com"), (BOB, "bob@example.com")].map(|(id, name)| (id.into(), name.into()))
}

/// The app writes its tokens again while it runs, and the old ones stop working.
#[test]
fn accounts_come_back_in_turn_with_the_tokens_the_app_renewed() {
    let pc = machine("turns", DescriptorOrigin::Embedded).with_two_accounts();
    pc.write(&session(BOB, "bob", "bob 2"));
    pc.switch(ADA);
    assert_eq!(pc.live(), Some(session(ADA, "ada", "ada 1")));
    pc.write(&session(ADA, "ada", "ada 2"));
    pc.switch(BOB);
    assert_eq!(pc.live(), Some(session(BOB, "bob", "bob 2")));
    pc.switch(ADA);
    assert_eq!(pc.live(), Some(session(ADA, "ada", "ada 2")));
}

/// Whoever added ChatGPT with a descriptor of their own keeps their accounts
/// once it is shipped: that file is skipped, and they are listed under its id.
#[test]
fn accounts_added_with_a_personal_descriptor_are_kept() {
    let personal = DescriptorOrigin::User(PathBuf::from("chatgpt.json"));
    let mut pc = machine("personal", personal).with_two_accounts();
    config_bridge::set_label(&*pc.ctx, "chatgpt", ADA, "Work").unwrap();

    pc.service = on(&pc.root, harmless(shipped()), DescriptorOrigin::Embedded);
    let mut kept = named();
    kept[0].1 = "Work".into();
    assert_eq!(pc.listed(), kept);
    let current = pc.service.current_account_id(&*pc.ctx);
    assert_eq!(current.as_deref(), Some(BOB));
    pc.switch(ADA);
    assert_eq!(pc.live(), Some(session(ADA, "ada", "ada 1")));
    pc.switch(BOB);
    assert_eq!(pc.live(), Some(session(BOB, "bob", "bob 1")));
}

/// The `codex` command can sign in with a key, which says nothing of whose it
/// is, and which no copy here holds.
#[test]
fn a_session_with_no_account_is_never_erased() {
    let pc = machine("key", DescriptorOrigin::Embedded).with_two_accounts();
    let key = serde_json::json!({ "OPENAI_API_KEY": "not a real key" });
    pc.write(&key);
    let begun = pc.service.begin_setup(pc.ctx.clone(), Value::Null);
    let errors = [
        begun.unwrap_err().message,
        pc.service.switch(&*pc.ctx, ADA).unwrap_err(),
    ];
    for error in errors {
        let named = crate::platforms::descriptor::unnamed_sign_in(&error);
        assert_eq!(named, Some("ChatGPT"), "{error}");
    }
    assert_eq!(pc.live(), Some(key));
}

/// The `codex` command shares the session and is never closed.
#[test]
fn only_the_app_of_the_package_is_closed_then_started_again() {
    let pc = machine("plan", DescriptorOrigin::Embedded).with_two_accounts();
    let service = on(&pc.root, shipped(), DescriptorOrigin::Embedded);
    let plan = service.plan_switch(&*pc.ctx, ADA).unwrap();
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    let steps = |action| plan.steps.iter().filter(move |s| s.action == action);
    let closed: Vec<_> = steps(PlanAction::Close).collect();
    assert_eq!(closed.len(), 1, "{closed:?}");
    assert_eq!(closed[0].target, "ChatGPT.exe");
    let package = "OpenAI.Codex_1.0.0.0_x64__2p2nqsd0c76g0";
    assert!(closed[0].note.contains(package), "{}", closed[0].note);
    assert_eq!(steps(PlanAction::Restore).count(), 1);
    assert_eq!(steps(PlanAction::Launch).count(), 1);
}

/// The older app, "ChatGPT Classic", is another package with its own sign-in.
#[test]
fn only_the_app_that_uses_this_sign_in_counts_as_installed() {
    let pc = machine("classic", DescriptorOrigin::Embedded);
    assert!(pc.service.is_installed(pc.ctx.clone()));
    let classic = pc
        .root
        .join("OpenAI.ChatGPT-Desktop_1.0.0.0_x64__2p2nqsd0c76g0");
    fs::create_dir_all(classic.join("app")).unwrap();
    fs::write(classic.join("app/ChatGPT.exe"), "exe").unwrap();
    fake::install(&[("OpenAI.ChatGPT-Desktop_2p2nqsd0c76g0!ChatGPT", classic)]);
    assert!(!pc.service.is_installed(pc.ctx.clone()));
}
