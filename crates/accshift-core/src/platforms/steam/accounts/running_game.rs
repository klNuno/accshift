//! The game a stop of Steam would close, read before Steam is touched, and
//! ended before Steam once the user agreed to quit it.
//!
//! Steam publishes the running game's app id in its registry key and can
//! leave it there after a crash. The id counts only while Steam runs and a
//! process of the game's install folder is alive, so a stale one never
//! blocks a switch.

#[cfg(any(windows, test))]
use crate::platforms::steam::switch_params::CloseGame;
use std::path::Component;
use std::path::Path;

#[cfg(any(windows, test))]
use super::games::load_library_paths;
use crate::error::AppError;
#[cfg(any(windows, test))]
use crate::os;
#[cfg(any(windows, test))]
use crate::platforms::steam::vdf::vdf_tokenize_line;

/// How long a game has to save and close by itself.
#[cfg(windows)]
const GAME_CLOSE_WAIT_MS: u32 = 15_000;
/// How long a killed game has to be gone.
#[cfg(windows)]
const GAME_EXIT_WAIT_MS: u32 = 5_000;

/// Refuses with the game's name while one runs that `close_game` does not
/// allow to end. Ends nothing.
#[cfg(windows)]
pub(in crate::platforms::steam) fn refuse_running_game(
    steam_path: &Path,
    close_game: &CloseGame,
) -> Result<(), AppError> {
    refuse(running_game(steam_path).as_ref(), close_game)
}

/// The first step of a Steam stop: refuses like [`refuse_running_game`], or
/// ends the game when the user agreed to it.
#[cfg(windows)]
pub(super) fn settle_running_game(
    steam_path: &Path,
    close_game: &CloseGame,
) -> Result<(), AppError> {
    settle(running_game(steam_path), close_game)
}

// `registry.vdf` has the same key on Linux and macOS, but nothing shows that
// Steam keeps it current there.
#[cfg(not(windows))]
pub(in crate::platforms::steam) fn refuse_running_game(
    _steam_path: &Path,
    _close_game: &CloseGame,
) -> Result<(), AppError> {
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn settle_running_game(
    _steam_path: &Path,
    _close_game: &CloseGame,
) -> Result<(), AppError> {
    Ok(())
}

#[cfg(any(windows, test))]
fn refuse(game: Option<&LiveGame>, close_game: &CloseGame) -> Result<(), AppError> {
    match game {
        Some(game) if !close_game.allows(&game.name) => {
            Err(AppError::SteamGameRunning(game.name.clone()))
        }
        _ => Ok(()),
    }
}

#[cfg(windows)]
fn settle(game: Option<LiveGame>, close_game: &CloseGame) -> Result<(), AppError> {
    refuse(game.as_ref(), close_game)?;
    if let Some(game) = game {
        // One that survives does not block: Steam is stopped over it.
        os::end_own_processes(|exe| game.owns(exe), GAME_CLOSE_WAIT_MS, GAME_EXIT_WAIT_MS);
    }
    Ok(())
}

#[cfg(windows)]
fn running_game(steam_path: &Path) -> Option<LiveGame> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};

    let app_id: u32 = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam")
        .ok()?
        .get_value("RunningAppID")
        .ok()?;
    if app_id == 0 || !super::is_steam_running() {
        return None;
    }
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    let live: Vec<&Path> = system
        .processes()
        .values()
        .filter_map(|process| process.exe())
        .collect();
    live_game(steam_path, app_id, &live)
}

/// A game that runs, and the spellings of its install folder.
#[cfg(any(windows, test))]
struct LiveGame {
    name: String,
    roots: Vec<String>,
}

#[cfg(any(windows, test))]
impl LiveGame {
    /// Whether `exe` runs from the game's folder and is not Steam's own.
    fn owns(&self, exe: &Path) -> bool {
        let steam = [
            os::steam_process_name(),
            os::steam_web_helper_process_name(),
        ];
        let exe = folded(exe);
        let file = exe.rsplit('\\').next().unwrap_or_default();
        if steam.iter().any(|name| name.eq_ignore_ascii_case(file)) {
            return false;
        }
        self.roots.iter().any(|root| exe.starts_with(root))
    }
}

/// The installed game `app_id` when one of the `live` executables runs from
/// its folder.
#[cfg(any(windows, test))]
fn live_game(steam_path: &Path, app_id: u32, live: &[&Path]) -> Option<LiveGame> {
    let manifest_name = format!("appmanifest_{app_id}.acf");
    load_library_paths(steam_path).iter().find_map(|library| {
        let steamapps = library.join("steamapps");
        let manifest = std::fs::read_to_string(steamapps.join(&manifest_name)).ok()?;
        let folder = manifest_value(&manifest, "installdir")?;
        // Only a folder below `common` is a game's.
        let below = |part| matches!(part, Component::Normal(_));
        if !Path::new(&folder).components().all(below) {
            return None;
        }
        let folder = steamapps.join("common").join(folder);
        // The library can sit behind a junction the process path resolves.
        let roots = [Some(folder.clone()), folder.canonicalize().ok()];
        let game = LiveGame {
            name: manifest_value(&manifest, "name").unwrap_or_else(|| app_id.to_string()),
            roots: roots.iter().flatten().map(|r| folded(r) + "\\").collect(),
        };
        live.iter().any(|exe| game.owns(exe)).then_some(game)
    })
}

/// A non-empty value of an app manifest, the first one of that key.
#[cfg(any(windows, test))]
fn manifest_value(manifest: &str, key: &str) -> Option<String> {
    manifest.lines().find_map(|line| {
        let mut tokens = vdf_tokenize_line(line.trim()).into_iter();
        let found = tokens.next()?.eq_ignore_ascii_case(key);
        tokens.next().filter(|value| found && !value.is_empty())
    })
}

/// A path as text two spellings of it share: Windows ignores the case.
#[cfg(any(windows, test))]
fn folded(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    text.trim_start_matches(r"\\?\").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A Steam folder with one game in a second library.
    fn steam(tag: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("accshift-{tag}-{}", std::process::id()));
        let library = root.join("Games");
        let steamapps = library.join("steamapps");
        std::fs::create_dir_all(root.join("steamapps")).unwrap();
        std::fs::create_dir_all(&steamapps).unwrap();
        std::fs::write(
            root.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                library.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        std::fs::write(
            steamapps.join("appmanifest_730.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n\t\"name\"\t\t\"Counter-Strike 2\"\n\
             \t\"installdir\"\t\t\"Counter-Strike Global Offensive\"\n}\n",
        )
        .unwrap();
        let game = steamapps.join("common/Counter-Strike Global Offensive");
        (root, game)
    }

    fn name(game: Option<LiveGame>) -> Option<String> {
        game.map(|game| game.name)
    }

    #[test]
    fn a_live_process_of_the_game_folder_names_the_game() {
        let (root, game) = steam("running-game");
        let exe = game.join("game/bin/win64/cs2.exe");
        let shouted = PathBuf::from(exe.to_string_lossy().to_uppercase());
        for exe in [&exe, &shouted] {
            assert_eq!(
                name(live_game(&root, 730, &[Path::new("/other/app.exe"), exe])).as_deref(),
                Some("Counter-Strike 2"),
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_stale_id_names_no_game() {
        let (root, game) = steam("stale-game");
        let neighbour = PathBuf::from(format!("{} Beta/cs2.exe", game.display()));
        // The game's process is gone, only a folder with a close name runs.
        assert_eq!(name(live_game(&root, 730, &[&neighbour])), None);
        assert_eq!(name(live_game(&root, 730, &[])), None);
        // An app with no manifest: nothing can tell whether it still runs.
        assert_eq!(name(live_game(&root, 570, &[&game.join("cs2.exe")])), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_error_carries_the_name_the_app_shows() {
        let error = crate::error::PlatformError::from(AppError::SteamGameRunning("Rust: 2".into()));
        assert_eq!(
            super::super::super::running_game_name(&error.message),
            Some("Rust: 2")
        );
    }

    // Regression: a yes about one game ended another started since.
    #[test]
    fn a_yes_holds_for_the_game_it_was_about() {
        let game = |name: &str| LiveGame {
            name: name.into(),
            roots: Vec::new(),
        };
        let yes = CloseGame::Only("Portal 2".into());
        assert!(refuse(Some(&game("Portal 2")), &yes).is_ok());
        assert!(matches!(
            refuse(Some(&game("Hades")), &yes),
            Err(AppError::SteamGameRunning(name)) if name == "Hades"
        ));
        assert!(refuse(Some(&game("Hades")), &CloseGame::Any(true)).is_ok());
        assert!(refuse(Some(&game("Hades")), &CloseGame::NO).is_err());
        assert!(refuse(None, &CloseGame::NO).is_ok());
    }

    // What runs in the game's folder is ended after a yes, so nothing else may
    // pass for the game.
    #[test]
    fn steam_and_the_rest_of_the_library_never_pass_for_the_game() {
        let (root, game) = steam("not-the-game");
        let common = game.parent().unwrap();
        std::fs::create_dir_all(common).unwrap();
        for own in [
            os::steam_process_name(),
            os::steam_web_helper_process_name(),
        ] {
            assert_eq!(
                name(live_game(&root, 730, &[&game.join(own)])),
                None,
                "{own}"
            );
        }

        let manifest = common.with_file_name("appmanifest_730.acf");
        for folder in ["..", ".", "../common"] {
            std::fs::write(
                &manifest,
                format!("\"AppState\"\n{{\n\t\"installdir\"\t\t\"{folder}\"\n}}\n"),
            )
            .unwrap();
            let other = common.canonicalize().unwrap().join("Other/other.exe");
            assert_eq!(
                name(live_game(&root, 730, &[&other])),
                None,
                "installdir {folder}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    const STAY: &str = "accshift-stay-up";
    #[cfg(windows)]
    const WITH_A_WINDOW: &str = "accshift-with-a-window";
    #[cfg(windows)]
    const SAVED: i32 = 42;

    /// Not a test: the copies of this binary below run it alone and stay up
    /// until they are ended.
    #[test]
    fn stay_up() {
        #[cfg(windows)]
        if std::env::args().any(|arg| arg == WITH_A_WINDOW) {
            wait_for_the_cross();
            std::thread::sleep(std::time::Duration::from_millis(500));
            std::process::exit(SAVED);
        }
        if std::env::args().any(|arg| arg == STAY) {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }

    /// Holds a window nobody sees until it is asked to close.
    #[cfg(windows)]
    fn wait_for_the_cross() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, GetMessageW, IsWindow, MSG,
        };
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let none = std::ptr::null_mut();
        // SAFETY: a stock class, a null-terminated name, and a message loop on
        // the thread that made the window.
        unsafe {
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                none,
                none,
                none,
                std::ptr::null(),
            );
            assert!(!window.is_null());
            let ready = std::env::current_exe().unwrap().with_file_name("ready");
            std::fs::write(ready, "").unwrap();
            let mut message: MSG = std::mem::zeroed();
            while IsWindow(window) != 0 && GetMessageW(&mut message, none, 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
    }

    /// A harmless copy of this binary, running from `folder`.
    #[cfg(windows)]
    struct Copy(std::process::Child);

    #[cfg(windows)]
    impl Copy {
        fn run(folder: &Path, kind: &str) -> Self {
            std::fs::create_dir_all(folder).unwrap();
            let exe = folder.join("game.exe");
            std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
            let (_, module) = module_path!().split_once("::").unwrap();
            let mut command = os::hidden_command(&exe);
            command
                .args(["--exact", &format!("{module}::stay_up"), "--", kind])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            Self(command.spawn().unwrap())
        }

        fn is_up(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }

    #[cfg(windows)]
    impl Drop for Copy {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    // Regression: "Quit game" only stopped Steam and could leave the game up.
    #[cfg(windows)]
    #[test]
    fn a_yes_ends_the_game_and_nothing_else() {
        let (root, folder) = steam("quit-game");
        let mut game = Copy::run(&folder.join("bin"), STAY);
        let mut neighbour = Copy::run(&PathBuf::from(format!("{} Beta", folder.display())), STAY);
        let live = || live_game(&root, 730, &[&folder.join("bin/game.exe")]);

        assert!(matches!(
            settle(live(), &CloseGame::NO),
            Err(AppError::SteamGameRunning(name)) if name == "Counter-Strike 2"
        ));
        assert!(game.is_up(), "ended without a yes");

        settle(live(), &CloseGame::Any(true)).unwrap();
        assert!(!game.is_up(), "the game is still up");
        assert!(neighbour.is_up(), "another program was ended");

        drop((game, neighbour));
        std::fs::remove_dir_all(root).unwrap();
    }

    // A game killed at once loses what it saves on the way out.
    #[cfg(windows)]
    #[test]
    fn a_game_with_a_window_closes_by_itself() {
        let (root, folder) = steam("ask-game");
        let mut game = Copy::run(&folder, WITH_A_WINDOW);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !folder.join("ready").exists() {
            assert!(std::time::Instant::now() < deadline, "no window");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let live = live_game(&root, 730, &[&folder.join("game.exe")]).unwrap();
        // Its save outlasts the wait for a killed one.
        os::end_own_processes(|exe| live.owns(exe), GAME_CLOSE_WAIT_MS, 100);
        assert_eq!(game.0.wait().unwrap().code(), Some(SAVED));
        std::fs::remove_dir_all(root).unwrap();
    }
}
