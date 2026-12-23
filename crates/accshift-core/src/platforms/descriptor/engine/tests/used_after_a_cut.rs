//! A restore was cut, then someone signed in inside the launcher before
//! accshift ran again: nobody knows whose session is live.
#![cfg(windows)]

use super::super::snapshot::DECRYPTED;
use super::interrupted::{cut_switch, leftovers};
use super::*;

/// A platform whose session is several items, and the way its launcher writes
/// them. `ids` are the outgoing account, the incoming one and one nobody
/// tracks.
struct Launcher {
    platform: &'static str,
    ids: [&'static str; 3],
    service: fn(&Path) -> DescriptorService,
    /// The items a file holds, live then in a capture.
    files: &'static [(&'static str, &'static str)],
    /// The launcher's own registry value names the account.
    registry: bool,
    /// Writes one file for an account.
    write: fn(&Path, &str, &str),
}

fn write_text(path: &Path, _id: &str, text: &str) {
    fs::write(path, text).unwrap();
}

fn write_discord(path: &Path, id: &str, text: &str) {
    if path.extension().is_some_and(|extension| extension == "log") {
        let store = super::super::super::hooks::discord::fake_log_bytes(id, Some(text));
        fs::write(path, store).unwrap();
    } else {
        fs::write(path, text).unwrap();
    }
}

fn discord(live: &Path) -> DescriptorService {
    let text = live.display().to_string().replace('\\', "/");
    let json = hook_fixture(live).replace(
        r#""state": {"#,
        &format!(
            r#""state": {{ "files": [{{ "live": "{text}/settings.json", "snapshot": "settings.json", "snapshotMarker": true, "clearOnSetup": true }}],"#
        ),
    );
    embedded(&json)
}

fn embedded(json: &str) -> DescriptorService {
    DescriptorService::new(
        Descriptor::parse("test", json).unwrap(),
        DescriptorOrigin::Embedded,
    )
}

const SESSION: (&str, &str) = ("session.json", "session.json");
const TOKEN: (&str, &str) = ("auth/nested/token.bin", "auth/nested/token.bin");

const LAUNCHERS: [Launcher; 4] = [
    Launcher {
        platform: "gog",
        ids: ["aaaa1111", "bbbb2222", "cccc3333"],
        service: super::service,
        files: &[SESSION, TOKEN],
        registry: false,
        write: write_text,
    },
    Launcher {
        platform: "gog",
        ids: ["aaaa1111", "bbbb2222", "cccc3333"],
        service: super::interrupted::service,
        files: &[SESSION, TOKEN],
        registry: true,
        write: write_text,
    },
    Launcher {
        platform: "discord",
        ids: [SNOWFLAKE, "111111111111111111", "222222222222222222"],
        service: discord,
        files: &[
            ("settings.json", "settings.json"),
            (
                "Local Storage/leveldb/000003.log",
                "local_storage_leveldb/000003.log",
            ),
        ],
        registry: false,
        write: write_discord,
    },
    Launcher {
        platform: "ubisoft",
        ids: [UUID_ONE, UUID_TWO, "00000000-9999-1111-2222-333344445555"],
        service: log_service,
        files: &[
            ("user.dat", "user.dat"),
            ("Config/Windows/settings.ini", "settings.ini"),
        ],
        registry: false,
        write: write_text,
    },
];

struct Machine {
    launcher: &'static Launcher,
    service: DescriptorService,
    ctx: TempCtx<crate::test_fs::TempDir>,
    live: PathBuf,
    _registry: reg::fake::Installed,
}

impl Machine {
    /// The first account signed in, the second captured and tracked.
    fn new(launcher: &'static Launcher) -> Self {
        let root = scratch("used-after-a-cut");
        let live = root.join("live");
        let mut service = (launcher.service)(&live);
        // Looking for a launcher to close takes most of the time of a switch.
        for profile in service.descriptor.os.values_mut() {
            profile.close.processes.clear();
        }
        let machine = Self {
            launcher,
            service,
            ctx: TempCtx { root },
            live,
            _registry: reg::fake::install(),
        };
        let [outgoing, incoming, _] = launcher.ids;
        machine.sign_in(incoming, "good", None);
        machine
            .service
            .save_snapshot(&machine.ctx, incoming)
            .unwrap();
        machine.sign_in(outgoing, "good", None);
        for id in [outgoing, incoming] {
            config_bridge::touch_account(&machine.ctx, launcher.platform, id, 1).unwrap();
        }
        if machine.tracked_by_config() {
            config_bridge::set_current_account(&machine.ctx, launcher.platform, outgoing).unwrap();
        }
        machine
    }

    fn tracked_by_config(&self) -> bool {
        self.service.profile().unwrap().identity.current == CurrentSource::Config
    }

    /// How many items the session is made of.
    fn items(&self) -> usize {
        self.launcher.files.len() + usize::from(self.launcher.registry)
    }

    /// The launcher writes the session of `id`, a while later: every item, or
    /// `only` one. Two texts of the same length, so only the date tells.
    fn sign_in(&self, id: &str, text: &str, only: Option<usize>) {
        let later = SystemTime::now() + Duration::from_secs(5);
        for (index, (file, _)) in self.launcher.files.iter().enumerate() {
            if only.is_none_or(|only| only == index) {
                let path = self.live.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                (self.launcher.write)(&path, id, &format!("{text} {id}"));
                let written = fs::OpenOptions::new().write(true).open(&path).unwrap();
                written.set_modified(later).unwrap();
            }
        }
        if self.launcher.registry && only.is_none_or(|only| only == self.launcher.files.len()) {
            reg::fake::set(RegistryHive::CurrentUser, TEST_KEY, "userId", id);
        }
        if self.launcher.platform == "ubisoft" {
            let log = self.live.join("logs").join("launcher_log.txt");
            fs::create_dir_all(log.parent().unwrap()).unwrap();
            let before = fs::read_to_string(&log).unwrap_or_default();
            let line = format!("[00:01] AccountStartupUser.cpp - User: {id} logged in\n");
            fs::write(&log, before + &line).unwrap();
        }
    }

    /// Whether every file at `root` is the one the launcher wrote for `id`.
    fn holds(&self, root: &Path, live: bool, id: &str, text: &str) -> bool {
        self.launcher.files.iter().all(|(file, snapshot)| {
            let found = read_decrypted_bytes(&root.join(if live { file } else { snapshot }));
            let expected = self.ctx.root.join("expected.log");
            let extension = Path::new(file).extension().unwrap();
            let expected = expected.with_extension(extension);
            (self.launcher.write)(&expected, id, &format!("{text} {id}"));
            found.is_ok_and(|found| found == fs::read(&expected).unwrap())
        })
    }

    fn live_is(&self, id: &str, text: &str) -> bool {
        self.holds(&self.live, true, id, text)
            && (!self.launcher.registry
                || self.service.read_identity(&self.ctx).as_deref() == Some(id))
    }

    fn capture_is(&self, id: &str, text: &str) -> bool {
        let capture = self.service.snapshot_root(&self.ctx, id).unwrap();
        self.holds(&capture, false, id, text)
    }

    /// Before anything was written down, before each item, before the account
    /// is recorded, before the restore is marked done.
    fn cuts(&self) -> Vec<usize> {
        std::iter::once(DECRYPTED)
            .chain(0..=self.items() + 1)
            .collect()
    }

    /// Leaves what was signed in to since the cut for `id`. With no id to tell
    /// whose it is, that waits until the user signs out.
    fn leave_for(&self, id: &str, case: &str) {
        if case.starts_with("synthetic") {
            let there = || {
                let files = self.launcher.files.iter();
                let read = files.map(|(file, _)| fs::read(self.live.join(file)).ok());
                read.collect::<Vec<_>>()
            };
            let before = there();
            let error = self.service.switch(&self.ctx, id).err();
            let said = error.as_deref().and_then(unnamed_session);
            assert_eq!(said, Some("Test Launcher"), "{case}: {error:?}");
            assert!(there() == before, "{case}: the session changed");
            for (file, _) in self.launcher.files {
                fs::remove_file(self.live.join(file)).unwrap();
            }
        }
        self.service.switch(&self.ctx, id).unwrap();
    }

    fn named(&self) -> Option<String> {
        self.service.current_account_id(&self.ctx)
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.ctx.root);
    }
}

/// Every platform, every cut, with the startup pass or straight into the next
/// switch.
fn each_cut(check: impl Fn(Machine, bool, &str)) {
    let _config = config_guard();
    for (index, launcher) in LAUNCHERS.iter().enumerate() {
        for cut in Machine::new(launcher).cuts() {
            for startup in [true, false] {
                let machine = Machine::new(launcher);
                cut_switch(&machine.service, &machine.ctx, launcher.ids[1], cut);
                let platform = ["synthetic", "registry", "marker", "log"][index];
                check(
                    machine,
                    startup,
                    &format!("{platform} cut at {cut}, startup pass {startup}"),
                );
            }
        }
    }
}

// Regression: the undo put half of the outgoing session back beside the new
// one, named the outgoing account, and the next switch stored that mix over
// its good capture.
#[test]
fn a_session_signed_in_to_after_a_cut_replaces_no_good_capture() {
    each_cut(|machine, startup, case| {
        let [outgoing, incoming, _] = machine.launcher.ids;
        machine.sign_in(incoming, "next", None);
        if startup {
            machine.service.settle_at_startup(&machine.ctx).unwrap();
            assert!(machine.live_is(incoming, "next"), "{case}");
            assert_eq!(machine.named(), None, "{case}");
            assert_eq!(leftovers(&machine.live), Vec::<String>::new(), "{case}");
        }

        machine.leave_for(outgoing, case);
        assert!(machine.capture_is(outgoing, "good"), "{case}");
        assert!(machine.capture_is(incoming, "good"), "{case}");
        assert!(machine.live_is(outgoing, "good"), "{case}");
        assert_eq!(machine.named().as_deref(), Some(outgoing), "{case}");
        assert_eq!(leftovers(&machine.live), Vec::<String>::new(), "{case}");
    });
}

#[test]
fn a_session_half_rewritten_after_a_cut_replaces_no_good_capture() {
    for only in 0..3 {
        each_cut(|machine, startup, case| {
            if only >= machine.items() {
                return;
            }
            let [outgoing, incoming, _] = machine.launcher.ids;
            machine.sign_in(incoming, "next", Some(only));
            if startup {
                machine.service.settle_at_startup(&machine.ctx).unwrap();
            }
            let case = format!("{case}, item {only} rewritten");
            machine.leave_for(outgoing, &case);
            assert!(machine.capture_is(outgoing, "good"), "{case}");
            assert!(machine.capture_is(incoming, "good"), "{case}");
            assert!(machine.live_is(outgoing, "good"), "{case}");
        });
    }
}

#[test]
fn an_account_first_signed_in_to_after_a_cut_is_still_captured() {
    each_cut(|machine, startup, case| {
        let [outgoing, incoming, unknown] = machine.launcher.ids;
        machine.sign_in(unknown, "next", None);
        if startup {
            machine.service.settle_at_startup(&machine.ctx).unwrap();
        }
        machine.leave_for(outgoing, case);
        assert!(machine.capture_is(outgoing, "good"), "{case}");
        assert!(machine.capture_is(incoming, "good"), "{case}");
        // An opaque session names nobody to store it for.
        let named = !case.starts_with("synthetic");
        assert_eq!(machine.capture_is(unknown, "next"), named, "{case}");
    });
}

/// The registry platform, cut halfway then used, once the startup pass ran.
fn in_doubt() -> Machine {
    let machine = Machine::new(&LAUNCHERS[1]);
    let [_, incoming, _] = machine.launcher.ids;
    cut_switch(&machine.service, &machine.ctx, incoming, 1);
    machine.sign_in(incoming, "next", None);
    machine.service.settle_at_startup(&machine.ctx).unwrap();
    assert_eq!(machine.named(), None);
    machine
}

#[test]
fn the_doubt_outlives_a_restart_and_a_switch_that_fails() {
    let _config = config_guard();
    let machine = in_doubt();
    let [outgoing, incoming, _] = machine.launcher.ids;
    machine.service.settle_at_startup(&machine.ctx).unwrap();
    assert_eq!(machine.named(), None);

    reg::fake::fail_writes_to("userId");
    assert!(machine.service.switch(&machine.ctx, outgoing).is_err());
    assert!(machine.live_is(incoming, "next"));
    assert_eq!(machine.named(), None);
    reg::fake::fail_writes_to("");

    machine.service.switch(&machine.ctx, outgoing).unwrap();
    assert!(machine.capture_is(incoming, "good"));
}

// Regression: the capture was thrown away for holding no session, but it had
// already ended the doubt.
#[test]
fn a_capture_that_holds_no_session_leaves_the_doubt() {
    let _config = config_guard();
    let machine = in_doubt();
    let [_, _, unknown] = machine.launcher.ids;
    machine.sign_in(unknown, "next", None);
    for (file, _) in machine.launcher.files {
        fs::remove_file(machine.live.join(file)).unwrap();
    }
    machine
        .service
        .capture_current_account(&machine.ctx)
        .unwrap();
    let capture = machine.service.snapshot_root(&machine.ctx, unknown);
    assert!(!capture.unwrap().exists());
    assert_eq!(machine.named(), None);
}

#[test]
fn a_switch_that_goes_through_ends_the_doubt() {
    let _config = config_guard();
    let machine = in_doubt();
    let [outgoing, incoming, _] = machine.launcher.ids;
    machine.service.switch(&machine.ctx, outgoing).unwrap();
    assert!(!machine.service.journal_path(&machine.ctx).unwrap().exists());

    machine.sign_in(outgoing, "next", None);
    machine.service.switch(&machine.ctx, incoming).unwrap();
    assert!(machine.capture_is(outgoing, "next"));
}

#[test]
fn an_added_account_ends_the_doubt() {
    let _config = config_guard();
    let machine = in_doubt();
    let [outgoing, incoming, unknown] = machine.launcher.ids;
    let BeginOutcome::AwaitSignIn(_) = begin(&machine.service, &machine.ctx).unwrap() else {
        panic!("adopted an account that is already listed");
    };
    assert!(machine.capture_is(incoming, "good"));
    machine.sign_in(unknown, "good", None);
    assert_eq!(machine.named().as_deref(), Some(unknown));

    machine
        .service
        .save_snapshot(&machine.ctx, unknown)
        .unwrap();
    machine.sign_in(unknown, "next", None);
    machine.service.switch(&machine.ctx, outgoing).unwrap();
    assert!(machine.capture_is(unknown, "next"));
}

/// What a clear left behind is still nobody's whole session.
#[cfg(windows)]
#[test]
fn an_add_that_cannot_clear_the_session_keeps_the_doubt() {
    let _config = config_guard();
    let machine = in_doubt();
    let [outgoing, incoming, _] = machine.launcher.ids;
    let held = super::clearing::hold(&machine.live.join(TOKEN.0));
    let added = begin(&machine.service, &machine.ctx);
    drop(held);
    assert!(added.is_err());
    assert!(machine.service.live_in_doubt(&machine.ctx));

    machine.service.switch(&machine.ctx, outgoing).unwrap();
    assert!(machine.capture_is(incoming, "good"));
}
