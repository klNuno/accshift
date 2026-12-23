//! The shipped Rockstar descriptor: a folder of profiles and the browser
//! cookies, which end the saved session when they belong to two accounts.
#![cfg(windows)]

use super::*;
use crate::platforms::descriptor::load_embedded;

const ONE: &str = "0a1b2c3d";
const TWO: &str = "f0e1d2c3";

struct Machine {
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    _config: std::sync::MutexGuard<'static, ()>,
}

fn machine(tag: &str) -> Machine {
    let _config = config_guard();
    let root = scratch(tag);
    let mut rockstar = load_embedded()
        .0
        .into_iter()
        .find(|descriptor| descriptor.id == "rockstar")
        .unwrap();
    for profile in rockstar.os.values_mut() {
        // Never the launcher of the machine that runs the tests.
        profile.close = Default::default();
        profile.launch = None;
    }
    let at = |name: &str| root.join(name).display().to_string();
    let service = DescriptorService::new(rockstar, DescriptorOrigin::Embedded)
        .with_environment([("LOCALAPPDATA", at("local")), ("Documents", at("moved"))]);
    Machine {
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service,
        root,
        _config,
    }
}

impl Machine {
    fn profiles(&self) -> PathBuf {
        self.root.join("moved/Rockstar Games/Social Club/Profiles")
    }

    fn browser(&self, name: &str) -> PathBuf {
        self.root
            .join("local/Rockstar Games/Social Club/Launcher/Renderer/Default/Network")
            .join(name)
    }

    fn sign_in(&self, id: &str) {
        let sign_in = self.profiles().join(id.to_uppercase()).join("profile.dat");
        fs::create_dir_all(sign_in.parent().unwrap()).unwrap();
        fs::write(sign_in, format!("sign-in of {id}")).unwrap();
        let mut names = 1_u32.to_be_bytes().to_vec();
        names.extend(u32::from_str_radix(id, 16).unwrap().to_be_bytes());
        fs::write(self.profiles().join("autosignin.dat"), names).unwrap();
        fs::create_dir_all(self.browser("")).unwrap();
        fs::write(self.browser("Cookies"), format!("cookies of {id}")).unwrap();
    }

    /// Whose cookies the browser holds.
    fn cookies(&self) -> Option<String> {
        let text = fs::read_to_string(self.browser("Cookies")).ok()?;
        text.strip_prefix("cookies of ").map(String::from)
    }

    /// The accounts with a profile folder.
    fn folders(&self) -> Vec<String> {
        let entries = fs::read_dir(self.profiles()).into_iter().flatten();
        entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
            .collect()
    }

    fn current(&self) -> Option<String> {
        self.service.current_account_id(&*self.ctx)
    }

    fn begin(&self) -> SetupStatus {
        self.service
            .begin_setup(self.ctx.clone(), Value::Null)
            .unwrap()
    }

    /// `ONE` then `TWO` added, `TWO` signed in.
    fn with_two_accounts(self) -> Self {
        self.sign_in(ONE);
        let setup = self.begin();
        self.sign_in(TWO);
        let status = self
            .service
            .get_setup_status(self.ctx.clone(), &setup.setup_id)
            .unwrap();
        assert_eq!(
            (status.state.as_str(), status.account_id.as_str()),
            ("ready", TWO)
        );
        self
    }
}

#[test]
fn accounts_come_back_in_turn_with_their_own_cookies() {
    let rockstar = machine("rockstar-turns").with_two_accounts();
    for id in [ONE, TWO, ONE, TWO] {
        rockstar.service.switch(&*rockstar.ctx, id).unwrap();
        assert_eq!(rockstar.current().as_deref(), Some(id));
        assert_eq!(rockstar.folders(), [id], "the folders are merged");
        assert_eq!(rockstar.cookies().as_deref(), Some(id));
    }
}

/// Those of the account that leaves would sign it in again.
#[test]
fn an_account_captured_without_cookies_comes_back_without_any() {
    let rockstar = machine("rockstar-no-cookies").with_two_accounts();
    rockstar.service.switch(&*rockstar.ctx, ONE).unwrap();
    fs::remove_file(rockstar.browser("Cookies")).unwrap();
    rockstar.service.switch(&*rockstar.ctx, TWO).unwrap();
    // What a browser stopped in the middle of a write leaves, and would apply
    // to the next cookies it finds.
    fs::write(rockstar.browser("Cookies-journal"), "half a write").unwrap();

    rockstar.service.switch(&*rockstar.ctx, ONE).unwrap();
    assert_eq!(rockstar.folders(), [ONE]);
    assert!(!rockstar.browser("Cookies").exists());
    assert!(!rockstar.browser("Cookies-journal").exists());
}

#[test]
fn an_add_starts_with_no_profile_and_no_cookies() {
    let rockstar = machine("rockstar-add").with_two_accounts();
    fs::write(rockstar.browser("Cookies-journal"), "half a write").unwrap();
    let status = rockstar.begin();
    assert_eq!(status.account_id, "", "the live session is not the new one");
    assert!(!rockstar.profiles().exists());
    assert!(!rockstar.browser("Cookies").exists());
    assert!(!rockstar.browser("Cookies-journal").exists());

    rockstar.service.switch(&*rockstar.ctx, TWO).unwrap();
    assert_eq!(rockstar.cookies().as_deref(), Some(TWO), "captured before");
}

/// The file says which account opens by itself before its sign-in is there.
#[test]
fn a_sign_in_that_is_not_written_yet_is_waited_for() {
    let rockstar = machine("rockstar-early");
    let setup = rockstar.begin();
    let poll = || {
        rockstar
            .service
            .get_setup_status(rockstar.ctx.clone(), &setup.setup_id)
            .unwrap()
            .state
    };
    rockstar.sign_in(ONE);
    let sign_in = rockstar.profiles().join("0A1B2C3D/profile.dat");
    fs::write(&sign_in, "").unwrap();
    assert_eq!(poll(), "waiting_for_client");
    fs::write(&sign_in, "sign-in").unwrap();
    assert_eq!(poll(), "ready");
}

/// An add that stopped on one item used to leave the others deleted.
#[test]
fn a_session_that_cannot_all_go_is_whole_again_after_the_add() {
    let rockstar = machine("rockstar-held").with_two_accounts();
    let sign_in = rockstar.profiles().join("F0E1D2C3/profile.dat");
    fs::write(rockstar.browser("Cookies-journal"), "half a write").unwrap();
    for held in [rockstar.browser("Cookies"), sign_in.clone()] {
        let lock = super::clearing::hold(&held);
        let begin = rockstar
            .service
            .begin_setup(rockstar.ctx.clone(), Value::Null);
        drop(lock);
        begin.unwrap_err();
        assert_eq!(rockstar.folders(), [TWO], "{} held", held.display());
        assert!(sign_in.is_file(), "{} held", held.display());
        assert_eq!(rockstar.cookies().as_deref(), Some(TWO));
        assert_eq!(rockstar.current().as_deref(), Some(TWO));
        let mut left: Vec<_> = fs::read_dir(rockstar.browser("")).unwrap().collect();
        left.extend(fs::read_dir(rockstar.profiles().parent().unwrap()).unwrap());
        assert_eq!(left.len(), 3, "a copy was left: {left:?}");
    }
    for id in [ONE, TWO] {
        rockstar.service.switch(&*rockstar.ctx, id).unwrap();
        assert_eq!(rockstar.cookies().as_deref(), Some(id));
    }
}

/// A sign-out in the launcher ends the copies kept here, so nothing may ask for
/// one.
#[test]
fn a_session_with_no_sign_in_asks_for_one_and_never_for_a_sign_out() {
    let rockstar = machine("rockstar-unnamed").with_two_accounts();
    let sign_in = rockstar.profiles().join("F0E1D2C3/profile.dat");
    fs::remove_file(&sign_in).unwrap();

    let begin = rockstar
        .service
        .begin_setup(rockstar.ctx.clone(), Value::Null);
    for error in [
        rockstar.service.switch(&*rockstar.ctx, ONE).unwrap_err(),
        begin.unwrap_err().message,
    ] {
        let named = crate::platforms::descriptor::unnamed_auto_sign_in(&error);
        assert_eq!(named, Some("Rockstar Games Launcher"), "{error}");
        assert!(error.contains("with \"Auto Sign In\" ticked"), "{error}");
        assert!(!error.to_lowercase().contains("sign out"), "{error}");
    }
    assert_eq!(rockstar.folders(), [TWO]);
    assert_eq!(rockstar.cookies().as_deref(), Some(TWO));

    rockstar.sign_in(TWO);
    rockstar.service.switch(&*rockstar.ctx, ONE).unwrap();
}

/// The names of the launcher itself are common ones.
#[test]
fn only_the_launcher_of_the_folder_is_closed() {
    let (loaded, _) = load_embedded();
    let rockstar = loaded.iter().find(|d| d.id == "rockstar").unwrap();
    let close = &rockstar.os.values().next().unwrap().close;
    assert_eq!(
        close.inside_install_dir,
        ["Launcher.exe", "LauncherPatcher.exe"]
    );
    for outside in ["SocialClubHelper.exe", "RockstarErrorHandler.exe"] {
        assert!(close.processes.iter().any(|name| name == outside));
    }
    assert!(!close.processes.iter().any(|n| n == "RockstarService.exe"));
}
