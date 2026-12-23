//! The game a stop of Steam would close, read before Steam is touched.
//!
//! Steam publishes the running game's app id in its registry key and can
//! leave it there after a crash. The id counts only while Steam runs and a
//! process of the game's install folder is alive, so a stale one never
//! blocks a switch.

use std::path::Path;

#[cfg(any(windows, test))]
use super::games::load_library_paths;
use crate::error::AppError;
#[cfg(any(windows, test))]
use crate::platforms::steam::vdf::vdf_tokenize_line;

/// Refuses with the game's name while one runs, unless the caller was told
/// to close it. Called before anything is stopped or written.
pub(in crate::platforms::steam) fn refuse_running_game(
    steam_path: &Path,
    close_game: bool,
) -> Result<(), AppError> {
    if close_game {
        return Ok(());
    }
    match running_game(steam_path) {
        Some(game) => Err(AppError::SteamGameRunning(game)),
        None => Ok(()),
    }
}

#[cfg(windows)]
fn running_game(steam_path: &Path) -> Option<String> {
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

// `registry.vdf` has the same key on Linux and macOS, but nothing shows that
// Steam keeps it current there.
#[cfg(not(windows))]
fn running_game(_steam_path: &Path) -> Option<String> {
    None
}

/// The name of the installed game `app_id` when one of the `live`
/// executables runs from its folder.
#[cfg(any(windows, test))]
fn live_game(steam_path: &Path, app_id: u32, live: &[&Path]) -> Option<String> {
    let manifest_name = format!("appmanifest_{app_id}.acf");
    load_library_paths(steam_path).iter().find_map(|library| {
        let steamapps = library.join("steamapps");
        let manifest = std::fs::read_to_string(steamapps.join(&manifest_name)).ok()?;
        let folder = manifest_value(&manifest, "installdir")?;
        let folder = steamapps.join("common").join(folder);
        // The library can sit behind a junction the process path resolves.
        let roots = [Some(folder.clone()), folder.canonicalize().ok()];
        let roots: Vec<String> = roots.iter().flatten().map(|r| folded(r) + "\\").collect();
        let runs = live.iter().any(|exe| {
            let exe = folded(exe);
            roots.iter().any(|root| exe.starts_with(root))
        });
        runs.then(|| manifest_value(&manifest, "name").unwrap_or_else(|| app_id.to_string()))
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

    #[test]
    fn a_live_process_of_the_game_folder_names_the_game() {
        let (root, game) = steam("running-game");
        let exe = game.join("game/bin/win64/cs2.exe");
        let shouted = PathBuf::from(exe.to_string_lossy().to_uppercase());
        for exe in [&exe, &shouted] {
            assert_eq!(
                live_game(&root, 730, &[Path::new("/other/app.exe"), exe]).as_deref(),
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
        assert_eq!(live_game(&root, 730, &[&neighbour]), None);
        assert_eq!(live_game(&root, 730, &[]), None);
        // An app with no manifest: nothing can tell whether it still runs.
        assert_eq!(live_game(&root, 570, &[&game.join("cs2.exe")]), None);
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

    #[test]
    fn a_caller_told_to_close_the_game_is_not_asked_again() {
        assert!(refuse_running_game(Path::new("/nowhere"), true).is_ok());
    }
}
