//! The shipped EA descriptor against an app that takes each session once and
//! names its account beside it, only after it has started.
#![cfg(windows)]

use std::cell::RefCell;

use super::*;
use crate::platforms::descriptor::load_embedded;

const ONE: &str = "1000000000001";
const TWO: &str = "1000000000002";
const THREE: &str = "1000000000003";
const FOUR: &str = "1000000000004";

struct Machine {
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    /// The sessions the maker's server has already taken.
    used: RefCell<HashSet<String>>,
    issued: std::cell::Cell<usize>,
    /// How far ahead the clock of the app is.
    ahead: std::cell::Cell<Duration>,
    _config: std::sync::MutexGuard<'static, ()>,
}

fn machine(tag: &str) -> Machine {
    machine_with(tag, |profile| profile.launch = None)
}

fn machine_with(tag: &str, change: impl Fn(&mut OsProfile)) -> Machine {
    let _config = config_guard();
    let root = scratch(tag);
    let mut ea = load_embedded()
        .0
        .into_iter()
        .find(|descriptor| descriptor.id == "ea")
        .unwrap();
    for profile in ea.os.values_mut() {
        // Never the launcher of the machine that runs the tests.
        profile.close.processes.clear();
        profile.executable.as_mut().unwrap().candidates.clear();
        change(profile);
    }
    let service = DescriptorService::new(ea, DescriptorOrigin::Embedded)
        .with_environment([("LOCALAPPDATA", root.join("local").display().to_string())]);
    Machine {
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service,
        root,
        used: RefCell::default(),
        issued: Default::default(),
        ahead: Default::default(),
        _config,
    }
}

impl Machine {
    fn at(&self, name: &str) -> PathBuf {
        self.root
            .join("local/Electronic Arts/EA Desktop")
            .join(name)
    }

    fn cookie(&self) -> Option<String> {
        fs::read_to_string(self.at("cookie.ini")).ok()
    }

    fn write(&self, name: &str, text: String) {
        fs::create_dir_all(self.at("")).unwrap();
        fs::write(self.at(name), text).unwrap();
        let file = fs::File::options().write(true).open(self.at(name)).unwrap();
        file.set_modified(SystemTime::now() + self.ahead.get())
            .unwrap();
    }

    /// Lets an hour go by for what the app writes next.
    fn wait_an_hour(&self) {
        self.ahead.set(self.ahead.get() + Duration::from_secs(3600));
    }

    /// The server hands `id` a session, as after a password or a start.
    fn new_session(&self, id: &str) {
        self.issued.set(self.issued.get() + 1);
        self.write("cookie.ini", format!("{id} {}", self.issued.get()));
    }

    /// The app writes the settings of the account it runs on.
    fn name_account(&self, id: &str) {
        std::thread::sleep(Duration::from_millis(5));
        let text = format!("user.downloads=D:/{id}\r\nuser.userid={id}\r\n");
        self.write(&format!("user_{}.ini", &id[6..]), text);
    }

    fn sign_in(&self, id: &str) {
        self.new_session(id);
        self.name_account(id);
    }

    /// Starts the app. `None` when it shows the sign-in form.
    fn start(&self) -> Option<String> {
        fs::write(self.at("user_unknown.ini"), "user.language=fr_FR\r\n").unwrap();
        let session = self.cookie()?;
        if !self.used.borrow_mut().insert(session.clone()) {
            fs::remove_file(self.at("cookie.ini")).unwrap();
            return None;
        }
        let id = session.split(' ').next().unwrap().to_string();
        self.sign_in(&id);
        Some(id)
    }

    fn current(&self) -> Option<String> {
        self.service.current_account_id(&*self.ctx)
    }

    fn switch(&self, id: &str) -> Result<(), String> {
        self.service.switch(&*self.ctx, id)
    }

    /// The session the account's capture holds.
    fn captured(&self, id: &str) -> Option<String> {
        let dir = self.service.snapshot_root(&*self.ctx, id).unwrap();
        let bytes = snapshot_crypto::read_decrypted_bytes(&dir.join("cookie.ini")).ok()?;
        Some(String::from_utf8(bytes).unwrap())
    }

    fn listed(&self) -> Vec<String> {
        let mut ids: Vec<_> = config_bridge::accounts(&*self.ctx, "ea")
            .into_iter()
            .map(|account| account.account_id)
            .collect();
        ids.sort();
        ids
    }

    fn begin(&self) -> SetupStatus {
        self.service
            .begin_setup(self.ctx.clone(), Value::Null)
            .unwrap()
    }

    fn poll(&self, setup: &SetupStatus) -> SetupStatus {
        self.service
            .get_setup_status(self.ctx.clone(), &setup.setup_id)
            .unwrap()
    }

    /// `ONE` then `TWO` added, `TWO` signed in.
    fn with_two_accounts(self) -> Self {
        self.sign_in(ONE);
        assert_eq!(self.begin().account_id, ONE, "the live session is adopted");
        assert_eq!(self.start().as_deref(), Some(ONE));
        let setup = self.begin();
        assert_eq!(self.poll(&setup).state, "waiting_for_client");
        self.sign_in(TWO);
        assert_eq!(self.poll(&setup).account_id, TWO);
        assert_eq!(self.start().as_deref(), Some(TWO));
        self
    }
}

/// Every session is good for one start, so the one captured when an account
/// was last left is the only one that still opens.
#[test]
fn accounts_come_back_in_turn_on_the_session_they_were_left_with() {
    let ea = machine("ea-turns").with_two_accounts();
    for id in [ONE, TWO, ONE, TWO] {
        ea.switch(id).unwrap();
        assert_eq!(ea.current().as_deref(), Some(id), "before the app starts");
        assert_eq!(ea.start().as_deref(), Some(id), "the session is refused");
        assert_eq!(ea.current().as_deref(), Some(id), "after it has started");
    }
    assert_eq!(ea.listed(), [ONE, TWO]);
}

/// The app replaced the session since the account was captured.
#[test]
fn the_account_that_leaves_is_always_captured_again() {
    let ea = machine("ea-leaves").with_two_accounts();
    let left = ea.cookie();
    ea.switch(ONE).unwrap();
    assert_eq!(ea.captured(TWO), left, "on a switch");

    ea.start().unwrap();
    let left = ea.cookie();
    let setup = ea.begin();
    assert_eq!(ea.captured(ONE), left, "on an add");
    assert_eq!(ea.cookie(), None, "the add starts from the sign-in form");
    ea.sign_in(THREE);
    assert_eq!(ea.poll(&setup).account_id, THREE);

    // Signed in from the app, and listed nowhere.
    ea.sign_in(FOUR);
    let left = ea.cookie();
    assert_eq!(ea.begin().account_id, FOUR);
    assert_eq!(ea.captured(FOUR), left, "on an adoption");
}

/// Until the app starts, the newest settings are the ones of the account that
/// left.
#[test]
fn a_session_the_app_has_not_opened_yet_stays_under_its_own_account() {
    let ea = machine("ea-unopened").with_two_accounts();
    ea.sign_in(THREE);
    ea.switch(ONE).unwrap();
    let (first, third) = (ea.captured(ONE), ea.captured(THREE));

    ea.switch(TWO).unwrap();
    assert_eq!(ea.captured(ONE), first);
    assert_eq!(ea.captured(THREE), third, "taken over by another account");

    let second = ea.captured(TWO);
    ea.begin();
    assert_eq!(ea.captured(TWO), second);
    assert_eq!(ea.captured(THREE), third, "taken over by another account");
    assert_eq!(ea.current(), None, "nobody is signed in during an add");
    assert_eq!(ea.listed(), [ONE, TWO, THREE]);
}

#[test]
fn a_start_that_fails_leaves_the_session_to_its_account() {
    // No binary to be found.
    let ea = machine_with("ea-no-start", |_| {});
    ea.sign_in(ONE);
    ea.service.capture_current_account(&*ea.ctx).unwrap();
    ea.sign_in(TWO);
    let first = ea.captured(ONE);

    ea.switch(ONE).unwrap_err();
    assert_eq!(ea.current().as_deref(), Some(ONE));
    let second = ea.captured(TWO);
    ea.switch(TWO).unwrap_err();
    assert_eq!((ea.captured(ONE), ea.captured(TWO)), (first, second));
}

/// Between the new session and the settings, or after somebody else signed in.
#[test]
fn a_session_the_app_replaced_and_did_not_name_is_not_captured() {
    for opened in [false, true] {
        let ea = machine("ea-unnamed").with_two_accounts();
        ea.switch(ONE).unwrap();
        if opened {
            // The newest settings are then the ones of `ONE`.
            ea.start().unwrap();
            ea.wait_an_hour();
        }
        let before = [ONE, TWO].map(|id| ea.captured(id));
        ea.new_session(THREE);
        let live = ea.cookie();

        assert_eq!(ea.current(), None, "opened: {opened}");
        let error = ea.switch(TWO).unwrap_err();
        assert!(unnamed_yet(&error).is_some(), "{error}");
        assert_eq!(ea.cookie(), live, "the live session was replaced");
        assert_eq!([ONE, TWO].map(|id| ea.captured(id)), before);

        ea.name_account(THREE);
        ea.switch(TWO).unwrap();
        assert_eq!(ea.captured(THREE), live);
    }
}

/// The app was used before accshift ran again: the copy of the account it
/// opened is spent, and the live session is the only one left.
#[test]
fn a_session_used_after_a_cut_is_never_replaced_without_a_copy() {
    for step in 0..=2 {
        let ea = machine("ea-cut").with_two_accounts();
        super::interrupted::cut_switch(&ea.service, &*ea.ctx, ONE, step);
        let opened = ea.start().unwrap();
        let other = if opened == ONE { TWO } else { ONE };
        let live = ea.cookie();

        let error = ea.switch(other).unwrap_err();
        assert!(unnamed_yet(&error).is_some(), "{error}");
        assert_eq!(ea.cookie(), live, "replaced, cut at step {step}");

        // What a switch that failed does.
        assert_eq!(ea.start().as_ref(), Some(&opened));
        let live = ea.cookie();
        ea.switch(other).unwrap();
        assert_eq!(ea.captured(&opened), live, "step {step}");
        assert_eq!(ea.start().as_deref(), Some(other), "step {step}");
    }
}

/// Nothing tells it from the one of somebody else, until the app starts again.
#[test]
fn a_session_renewed_while_the_app_is_open_waits_for_its_next_start() {
    let ea = machine("ea-renewed").with_two_accounts();
    ea.wait_an_hour();
    ea.new_session(TWO);
    let error = ea.switch(ONE).unwrap_err();
    assert!(unnamed_yet(&error).is_some(), "{error}");

    // What a switch that failed does.
    assert_eq!(ea.start().as_deref(), Some(TWO));
    let live = ea.cookie();
    ea.switch(ONE).unwrap();
    assert_eq!(ea.captured(TWO), live);
}

/// The name of a process nobody has.
const NO_LAUNCHER: &str = "accshift-no-launcher.exe";

/// Runs since `started`, in Unix milliseconds.
fn running(started: u64) -> Machine {
    let ea = machine_with("ea-running", |profile| {
        profile.launch = None;
        profile.close.processes = vec![NO_LAUNCHER.to_string()];
    })
    .with_two_accounts();
    *ea.service.probes.started.lock().unwrap() = Some(started);
    ea
}

/// The server has taken the session the app opened, and the app has not
/// written the next one: closed there, it leaves a session nobody can open.
#[test]
fn an_app_that_opens_its_session_is_closed_once_it_has_the_next_one() {
    for (put_there, add) in [(true, false), (true, true), (false, false)] {
        let ea = running(now_unix_ms());
        if put_there {
            ea.switch(TWO).unwrap();
            ea.switch(ONE).unwrap();
        } else {
            // `ONE` since the last time the app ran.
            ea.switch(ONE).unwrap();
            ea.start().unwrap();
            for name in ["cookie.ini", "user_0000001.ini"] {
                let file = fs::File::options().write(true).open(ea.at(name)).unwrap();
                file.set_modified(SystemTime::now() - Duration::from_secs(3600))
                    .unwrap();
            }
        }
        *ea.service.probes.open.lock().unwrap() = Some(NO_LAUNCHER.to_string());
        let (session, settings) = (ea.at("cookie.ini"), ea.at("user_0000001.ini"));
        let app = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            fs::write(session, format!("{ONE} next")).unwrap();
            std::thread::sleep(Duration::from_millis(400));
            fs::write(settings, format!("user.userid={ONE}\r\n")).unwrap();
        });
        if add {
            ea.begin();
        } else {
            ea.switch(TWO).unwrap();
        }
        app.join().unwrap();
        let kept = ea.captured(ONE);
        assert_eq!(kept, Some(format!("{ONE} next")), "{put_there} {add}");
    }
}

/// With no network, it never gets the next one.
#[test]
fn an_app_open_for_long_is_closed_at_once() {
    let ea = running(now_unix_ms() - 3_600_000);
    ea.switch(ONE).unwrap();
    let file = fs::File::options()
        .write(true)
        .open(ea.at("cookie.ini"))
        .unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(7200))
        .unwrap();
    *ea.service.probes.open.lock().unwrap() = Some(NO_LAUNCHER.to_string());
    let asked = std::time::Instant::now();
    ea.switch(TWO).unwrap();
    assert!(asked.elapsed() < Duration::from_secs(10));
}

/// A session that could not be read when it was put in place, then is gone.
#[test]
fn a_switch_that_saw_no_session_names_nobody_later() {
    let ea = machine("unseen").with_two_accounts();
    config_bridge::set_last_switch(&*ea.ctx, "ea", ONE, now_unix_ms(), None, None).unwrap();
    fs::remove_file(ea.at("cookie.ini")).unwrap();
    assert_eq!(ea.current(), None);
}

/// It opens on the sign-in form, whatever the newest settings say.
#[test]
fn an_app_with_no_session_has_nobody_signed_in() {
    let ea = machine("ea-signed-out").with_two_accounts();
    fs::remove_file(ea.at("cookie.ini")).unwrap();
    assert_eq!(ea.current(), None);
    ea.switch(ONE).unwrap();
    assert_eq!(ea.start().as_deref(), Some(ONE));
}

#[test]
fn a_refused_session_gives_way_to_whoever_signs_in() {
    let ea = machine("ea-refused").with_two_accounts();
    ea.used
        .borrow_mut()
        .insert(ea.captured(ONE).expect("a capture"));
    ea.switch(ONE).unwrap();
    assert_eq!(ea.start(), None);
    assert_eq!(ea.current(), None);

    ea.sign_in(TWO);
    let live = ea.cookie();
    ea.switch(ONE).unwrap();
    assert_eq!(ea.captured(TWO), live);
}

/// The add is dropped and the user goes back to an account already there.
#[test]
fn an_account_signed_back_in_after_an_add_is_captured() {
    let ea = machine("ea-back").with_two_accounts();
    ea.begin();
    ea.sign_in(TWO);
    let live = ea.cookie();
    ea.switch(ONE).unwrap();
    assert_eq!(ea.captured(TWO), live);
}

/// They also hold what the user chose in the app, such as its folders.
#[test]
fn the_settings_of_the_accounts_are_never_touched() {
    let ea = machine("ea-settings").with_two_accounts();
    let settings = |ea: &Machine| {
        let mut files: Vec<_> = fs::read_dir(ea.at(""))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name() != "cookie.ini")
            .map(|entry| (entry.file_name(), fs::read(entry.path()).unwrap()))
            .collect();
        files.sort();
        files
    };
    let before = settings(&ea);
    assert_eq!(before.len(), 3);
    ea.switch(ONE).unwrap();
    ea.begin();
    assert_eq!(settings(&ea), before);
}
