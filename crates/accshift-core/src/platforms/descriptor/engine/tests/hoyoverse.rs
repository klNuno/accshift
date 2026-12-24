//! The four shipped HoYoverse games: one store in the game's own folder, which
//! is never empty, names nobody, and may be read only.
#![cfg(windows)]

use super::*;
use crate::platforms::descriptor::{
    launcher_still_running, load_embedded, never_started, write_refused,
};

/// As the store is laid out: a folder named by a hash, then two files.
const STORE: &str = "0123456789abcdef0123456789abcdef/HYPass_2";
const GAME: &str = "nothing-here.exe";

struct Machine {
    /// Before `root`, which cannot be deleted while a folder is read only.
    locked: Option<Locked>,
    root: crate::test_fs::TempDir,
    ctx: AppCtx,
    service: DescriptorService,
    _config: std::sync::MutexGuard<'static, ()>,
}

fn descriptor(id: &str) -> Descriptor {
    let (loaded, errors) = load_embedded();
    assert!(errors.is_empty(), "{errors:?}");
    loaded.into_iter().find(|found| found.id == id).unwrap()
}

fn machine(tag: &str) -> Machine {
    machine_from(tag, DescriptorOrigin::Embedded)
}

fn machine_from(tag: &str, origin: DescriptorOrigin) -> Machine {
    let _config = config_guard();
    let root = scratch(tag);
    let mut game = descriptor("petitplanet");
    for profile in game.os.values_mut() {
        // Never the game of the machine that runs the tests, nor its folder.
        profile.close.processes = vec![GAME.to_string()];
        profile.launch = None;
        profile.setup.settle_ms = 0;
        let executable = profile.executable.as_mut().unwrap();
        executable
            .candidates
            .retain(|place| matches!(place, ExecutableCandidate::Path { .. }));
    }
    let service = DescriptorService::new(game, origin)
        .with_environment([("ProgramFiles", root.join("programs").display().to_string())]);
    let machine = Machine {
        locked: None,
        ctx: Arc::new(TempCtx { root: root.clone() }),
        service,
        root,
        _config,
    };
    fs::create_dir_all(machine.game()).unwrap();
    fs::write(machine.game().join("PetitPlanet.exe"), "a game").unwrap();
    machine
}

impl Machine {
    fn game(&self) -> PathBuf {
        self.root
            .join("programs/HoYoPlay/games/Petit Planet Game")
            .components()
            .collect()
    }

    fn caches(&self) -> PathBuf {
        self.game().join("PetitPlanet_Data").join("SDKCaches")
    }

    fn store(&self) -> PathBuf {
        self.caches().join("HoYoPass").join(STORE)
    }

    fn write_store(&self, content: &[u8], size: usize) {
        let mut bytes = content.to_vec();
        bytes.resize(size, 0);
        fs::create_dir_all(self.store().parent().unwrap()).unwrap();
        fs::write(self.store(), bytes).unwrap();
        fs::write(self.store().with_extension("crc"), [7; 4096]).unwrap();
    }

    fn sign_in(&self, who: &str) {
        self.write_store(who.as_bytes(), 8192);
    }

    /// What the game leaves when nobody ever signed in.
    fn signed_out(&self) {
        self.write_store(b"nobody", 4096);
    }

    /// Whose session the store holds.
    fn who(&self) -> String {
        let bytes = fs::read(self.store()).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .to_string()
    }

    fn begin(&self) -> Result<SetupStatus, String> {
        self.service.begin(&*self.ctx)
    }

    fn poll(&self, setup: &SetupStatus) -> SetupStatus {
        self.service
            .setup_status(&*self.ctx, &setup.setup_id)
            .unwrap()
    }

    fn accounts(&self) -> usize {
        config_bridge::accounts(&*self.ctx, "petitplanet").len()
    }

    fn switch(&self, id: &str) -> Result<(), String> {
        self.service.switch(&*self.ctx, id)
    }

    /// Anna, found signed in, then Ben, who signs in. Ben stays.
    fn with_two_accounts(&self) -> (String, String) {
        self.sign_in("Anna");
        let anna = self.begin().unwrap();
        assert_eq!(anna.state, "ready");
        let setup = self.begin().unwrap();
        self.sign_in("Ben");
        let ben = self.poll(&setup);
        assert_eq!(ben.state, "ready");
        (anna.account_id, ben.account_id)
    }

    fn lock(&mut self) {
        self.locked = Some(Locked::new(self.game()));
    }

    /// Windows gives the right, as it would once the user accepts: the same
    /// command, which the owner of a folder needs no administrator for.
    fn accept(&self) {
        *self.service.probes.grant.lock().unwrap() = Some(Box::new(give_write_access));
    }

    fn asked(&self) -> Vec<PathBuf> {
        self.service.probes.asked.lock().unwrap().clone()
    }

    fn launches(&self) -> usize {
        self.service
            .probes
            .launches
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Every file and folder of the game and of accshift, but the logs.
    fn tree(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(folder: &Path, tree: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, tree);
                    tree.insert(path, None);
                } else if path.extension().is_none_or(|kind| kind != "log") {
                    let bytes = fs::read(&path).unwrap();
                    tree.insert(path, Some(bytes));
                }
            }
        }
        let mut tree = BTreeMap::new();
        walk(&self.root, &mut tree);
        tree
    }
}

fn give_write_access(folder: &Path) {
    let (program, args) = crate::os::write_access_command(folder).unwrap();
    run(&program, &args);
}

/// What the program answers.
fn run(program: &str, args: &[String]) -> String {
    let done = crate::os::hidden_command(program)
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
    String::from_utf8_lossy(&done.stdout).into_owned()
}

fn can_write(folder: &Path) -> bool {
    let probe = folder.join("written");
    let written = fs::write(&probe, "x").is_ok();
    let _ = fs::remove_file(probe);
    written
}

/// A folder where the user of the tests only reads, as under Program Files.
/// Theirs again at the end.
struct Locked(PathBuf);

impl Locked {
    fn new(folder: PathBuf) -> Self {
        let (program, args) = crate::os::write_access_command(&folder).unwrap();
        let read = args[2].replace(")M", ")RX");
        let inside = format!("{}\\*", args[0]);
        let icacls = |target: &str, options: &[&str]| {
            let args = std::iter::once(target)
                .chain(options.iter().copied())
                .map(str::to_string)
                .collect::<Vec<_>>();
            run(&program, &args)
        };
        // What the test made can have rights of its own, such as the
        // administrators', which outlive the inherited ones.
        icacls(&args[0], &["/reset", "/Q"]);
        icacls(&args[0], &["/inheritance:r", "/grant:r", &read, "/Q"]);
        icacls(&inside, &["/reset", "/T", "/L", "/Q"]);
        assert!(
            !can_write(&folder),
            "not read only: {}",
            icacls(&args[0], &[])
        );
        Self(folder)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        let (program, args) = crate::os::write_access_command(&self.0).unwrap();
        let reset = [args[0].clone(), "/reset".into(), "/T".into(), "/L".into()];
        let _ = crate::os::hidden_command(program).args(reset).output();
    }
}

#[test]
fn a_store_nobody_signed_in_to_is_no_account() {
    let game = machine("hoyo-signed-out");
    game.signed_out();
    let setup = game.begin().unwrap();
    assert_eq!(setup.state, "waiting_for_client", "adopted");
    assert_eq!(game.accounts(), 0);

    // The game writes the same one again as it opens.
    game.signed_out();
    assert_eq!(game.poll(&setup).state, "waiting_for_client");
    assert_eq!(game.accounts(), 0);

    game.sign_in("Anna");
    let added = game.poll(&setup);
    assert_eq!(added.state, "ready");
    assert_eq!(game.accounts(), 1);

    // Nor does it take the place of a session that was saved.
    game.signed_out();
    game.switch(&added.account_id).unwrap();
    assert_eq!(game.who(), "Anna");
}

#[test]
fn accounts_come_back_in_turn() {
    let game = machine("hoyo-turns");
    let (anna, ben) = game.with_two_accounts();
    assert_eq!(game.accounts(), 2);
    for (id, name) in [
        (&anna, "Anna"),
        (&ben, "Ben"),
        (&anna, "Anna"),
        (&ben, "Ben"),
    ] {
        game.switch(id).unwrap();
        assert_eq!(game.who(), name);
        assert!(game.store().with_extension("crc").exists());
        assert_eq!(
            game.service.current_account_id(&*game.ctx).as_ref(),
            Some(id)
        );
    }
    assert!(game.asked().is_empty(), "the folder was writable");
}

/// Windows may refuse to end a game that runs as administrator: the user then
/// closes it.
#[test]
fn an_add_saves_the_account_once_the_game_is_closed() {
    let game = machine("hoyo-open");
    let setup = game.begin().unwrap();
    *game.service.probes.open.lock().unwrap() = Some(GAME.to_string());
    game.signed_out();
    let waiting = game.poll(&setup);
    assert_eq!(
        (waiting.state.as_str(), waiting.error_message.as_str()),
        ("waiting_for_login", "")
    );

    game.sign_in("Anna");
    *game.service.probes.stuck.lock().unwrap() = vec![GAME.to_string()];
    let waiting = game.poll(&setup);
    assert_eq!(waiting.state, "waiting_for_login");
    assert_eq!(
        launcher_still_running(&waiting.error_message),
        Some(("Petit Planet", GAME))
    );
    assert_eq!(game.accounts(), 0);

    game.service.probes.stuck.lock().unwrap().clear();
    *game.service.probes.open.lock().unwrap() = None;
    let added = game.poll(&setup);
    assert_eq!(added.state, "ready");
    assert!(game.service.has_snapshot(&*game.ctx, &added.account_id));
}

/// Someone else signed in inside the game: accshift files that session under
/// the account it put there, and the one it replaces is kept.
#[test]
fn a_session_changed_inside_the_game_can_be_taken_back() {
    let game = machine("hoyo-previous");
    let (anna, ben) = game.with_two_accounts();
    game.switch(&anna).unwrap();
    game.sign_in("Carla");
    game.switch(&ben).unwrap();
    game.switch(&anna).unwrap();
    assert_eq!(game.who(), "Carla");

    // The game writes its store again each time it opens.
    game.write_store(b"Carla", 8200);
    game.service.restore_previous(&*game.ctx, &anna).unwrap();
    assert_eq!(game.who(), "Anna");
    game.write_store(b"Anna", 8200);
    game.switch(&ben).unwrap();
    game.switch(&anna).unwrap();
    assert_eq!(game.who(), "Anna");
}

/// A link, a persona or a terminal can switch while an add waits: the session it
/// puts in place is no new account.
#[test]
fn a_switch_during_an_add_ends_it() {
    let game = machine("hoyo-switch-during-add");
    let (anna, ben) = game.with_two_accounts();
    let setup = game.begin().unwrap();
    assert_eq!(setup.state, "waiting_for_client");
    game.switch(&anna).unwrap();

    // Open since that switch, and it stays so.
    *game.service.probes.open.lock().unwrap() = Some(GAME.to_string());
    *game.service.probes.stuck.lock().unwrap() = vec![GAME.to_string()];
    assert_eq!(game.poll(&setup).state, "failed");
    assert_eq!(game.accounts(), 2);
    assert_eq!(
        game.service.current_account_id(&*game.ctx).as_ref(),
        Some(&anna)
    );

    *game.service.probes.open.lock().unwrap() = None;
    game.service.probes.stuck.lock().unwrap().clear();
    game.switch(&ben).unwrap();
    assert_eq!(game.who(), "Ben");
}

#[test]
fn write_access_is_asked_for_once() {
    let mut game = machine("hoyo-granted");
    let (anna, ben) = game.with_two_accounts();
    game.lock();
    game.accept();
    for (id, name) in [(&anna, "Anna"), (&ben, "Ben")] {
        game.switch(id).unwrap();
        assert_eq!(game.who(), name);
    }
    let setup = game.begin().unwrap();
    assert_eq!(setup.account_id, "");
    assert!(!game.store().exists());
    assert_eq!(game.asked(), [game.caches()], "once, for that folder");
    assert!(!can_write(&game.game()), "the rest stays read only");
}

/// Refused, everything is as it was, and the game is not started: it would show
/// a prompt of its own.
#[test]
fn nothing_changes_when_write_access_is_refused() {
    let mut game = machine("hoyo-refused");
    let (anna, ben) = game.with_two_accounts();
    game.switch(&anna).unwrap();
    game.sign_in("Carla");
    game.switch(&ben).unwrap();
    game.switch(&anna).unwrap();
    game.lock();
    let (before, launches) = (game.tree(), game.launches());

    let refusals = [
        game.switch(&ben).unwrap_err(),
        game.begin().unwrap_err(),
        game.service
            .restore_previous(&*game.ctx, &anna)
            .unwrap_err(),
    ];
    for (at, error) in refusals.iter().enumerate() {
        assert_eq!(write_refused(error), Some("Petit Planet"), "{error}");
        assert_eq!(game.asked().len(), refusals.len(), "at {at}");
    }
    assert!(game.tree() == before, "something changed");
    assert_eq!(game.launches(), launches);

    game.accept();
    game.switch(&ben).unwrap();
    assert_eq!(game.who(), "Ben");
}

/// The prompt can stay open for long. The game writes its store while it runs.
#[test]
fn a_game_started_while_windows_asks_stops_the_switch() {
    let mut game = machine("hoyo-started-meanwhile");
    let (anna, _) = game.with_two_accounts();
    game.lock();
    let open = game.service.probes.stuck.clone();
    *game.service.probes.grant.lock().unwrap() = Some(Box::new(move |folder: &Path| {
        give_write_access(folder);
        *open.lock().unwrap() = vec![GAME.to_string()];
    }));

    let error = game.switch(&anna).unwrap_err();
    assert_eq!(
        launcher_still_running(&error),
        Some(("Petit Planet", GAME)),
        "{error}"
    );
    assert_eq!(game.who(), "Ben");
}

/// Reading and saving a session take no right.
#[test]
fn an_account_found_signed_in_is_saved_without_asking() {
    let mut game = machine("hoyo-read-only");
    game.sign_in("Anna");
    game.lock();
    let added = game.begin().unwrap();
    assert_eq!(added.state, "ready");
    assert_eq!(game.accounts(), 1);
    assert!(game.asked().is_empty());
}

/// The right would be given where the link leads.
#[test]
fn write_access_is_never_asked_through_a_link() {
    for linked in ["", "PetitPlanet_Data", "PetitPlanet_Data/SDKCaches"] {
        let mut game = machine("hoyo-link");
        let (anna, _) = game.with_two_accounts();
        let place: PathBuf = game.game().join(linked).components().collect();
        let outside = game.root.join("outside");
        fs::rename(&place, &outside).unwrap();
        crate::test_fs::link_folder(&place, &outside);
        game.accept();
        game.locked = Some(Locked::new(outside.clone()));

        let error = game.switch(&anna).unwrap_err();
        assert!(error.contains("is a link"), "{linked}: {error}");
        assert!(game.asked().is_empty(), "{linked}");
        assert!(!can_write(&outside), "{linked}");
        assert_eq!(game.who(), "Ben", "{linked}");
    }
}

#[test]
fn a_game_that_never_made_its_folder_is_started_first() {
    let mut game = machine("hoyo-never-started");
    let (anna, _) = game.with_two_accounts();
    fs::remove_dir_all(game.caches()).unwrap();
    game.lock();
    game.accept();
    let error = game.switch(&anna).unwrap_err();
    assert_eq!(never_started(&error), Some("Petit Planet"), "{error}");
    assert!(game.asked().is_empty());

    // An add changes nothing there, and starts the game itself.
    let setup = game.begin().unwrap();
    assert_eq!(setup.state, "waiting_for_client");
    assert!(game.asked().is_empty());

    // Where the user may write, the switch makes the folder.
    game.locked = None;
    game.switch(&anna).unwrap();
    assert_eq!(game.who(), "Anna");
}

#[test]
fn a_descriptor_that_does_not_ship_never_leads_to_a_prompt() {
    let body = include_str!("../../descriptors/petitplanet.json");
    let refused = Descriptor::parse("mine.json", body).unwrap_err();
    assert_eq!(refused.field, "os.windows.state.writeAccess");

    // Nor one that would get past the loader.
    let mut game = machine_from("hoyo-user", DescriptorOrigin::User("mine.json".into()));
    let (anna, _) = game.with_two_accounts();
    game.lock();
    game.accept();
    let error = game.switch(&anna).unwrap_err();
    assert!(write_refused(&error).is_some(), "{error}");
    assert!(game.asked().is_empty());
}

/// Three of the games are described from the one that was tried: nothing but
/// what names them may differ.
#[test]
fn the_games_differ_by_their_names_only() {
    // id, name, short name, program, registry key, default folder.
    let table = [
        (
            include_str!("../../descriptors/genshin.json"),
            ["genshin", "Genshin Impact", "Genshin", "GenshinImpact"],
            ["hk4e_global", "Genshin Impact game"],
        ),
        (
            include_str!("../../descriptors/starrail.json"),
            ["starrail", "Honkai: Star Rail", "Star Rail", "StarRail"],
            ["hkrpg_global", "Star Rail Games"],
        ),
        (
            include_str!("../../descriptors/zenless.json"),
            ["zenless", "Zenless Zone Zero", "Zenless", "ZenlessZoneZero"],
            ["nap_global", "ZenlessZoneZero Game"],
        ),
        (
            include_str!("../../descriptors/petitplanet.json"),
            ["petitplanet", "Petit Planet", "Petit Planet", "PetitPlanet"],
            ["hyg_global", "Petit Planet Game"],
        ),
    ];
    let texts = table.map(|(body, [id, name, short, program], [key, folder])| {
        let mut text = body.replace("\r\n", "\n");
        for (what, with) in [
            (format!("\"id\": \"{id}\""), "ID"),
            (format!("\"name\": \"{name}\""), "NAME"),
            (format!("\"shortName\": \"{short}\""), "SHORT"),
            (format!("\\\\HYP\\\\1_0\\\\{key}\""), "KEY"),
            (format!("/HoYoPlay/games/{folder}/"), "FOLDER"),
            (format!("{program}_Data/SDKCaches"), "DATA"),
            (format!("{program}.exe"), "PROGRAM"),
        ] {
            assert!(text.contains(&what), "{id}: no {what}");
            text = text.replace(&what, with);
        }
        text
    });
    for text in &texts {
        assert_eq!(text, &texts[3]);
    }
}
