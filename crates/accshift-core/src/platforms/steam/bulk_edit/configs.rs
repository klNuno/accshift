//! Copy recognized game preferences, never replace a recipient's game directory.
//! Two copies share the reader and the writer: one game to many accounts
//! ([`copy`]), and one game to one account ([`copy_one`]), which takes more files.
//! The caller holds the same operation lock as other Steam writes.
use super::{get_account_games, BulkEditFailure, BulkEditResult, CopyableGame, NON_GAME_APP_IDS};
use crate::error::{AppError, PlatformError};
use crate::platforms::steam::accounts::{self, GameSettingsCopy};
use crate::platforms::steam::{resolve_steam_path, validate_steam_id};
use crate::AppCtx;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

fn preference(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    let Some((base, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if base.starts_with("save") || base.starts_with("slot") {
        return false;
    }
    matches!(ext, "cfg" | "vcfg")
        || matches!(
            base,
            "settings"
                | "gameusersettings"
                | "input"
                | "engine"
                | "user"
                | "game"
                | "config"
                | "options"
                | "preferences"
                | "video"
                | "cs2_video"
                | "controls"
                | "keybindings"
                | "graphics"
        ) && matches!(
            ext,
            "ini" | "json" | "xml" | "vdf" | "txt" | "toml" | "yaml" | "yml"
        )
}

/// Folders games keep their settings in, whatever the files are called.
const SETTINGS_FOLDERS: [&str; 4] = ["cfg", "config", "settings", "preferences"];

/// How the name of a save starts.
const SAVE_PREFIXES: [&str; 4] = ["save", "slot", "autosave", "quicksave"];

/// The extensions of a save, also under another one (`game.sav.bak`).
const SAVE_EXTENSIONS: [&str; 4] = ["sav", "save", "savegame", "sl2"];

/// What [`copy_one`] takes, by path from the game's folder: every
/// [`preference`], and any other file under a settings folder that nothing
/// in its path calls a save. Never the index Steam Cloud keeps of the folder.
fn setting(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if name == "remotecache.vdf"
        || SAVE_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || name
            .split('.')
            .skip(1)
            .any(|ext| SAVE_EXTENSIONS.contains(&ext))
    {
        return false;
    }
    let says_save = path.iter().any(|part| {
        let part = part.to_string_lossy().to_ascii_lowercase();
        part.contains("save")
    });
    preference(path)
        || !says_save
            && path.parent().is_some_and(|folders| {
                folders.iter().any(|folder| {
                    SETTINGS_FOLDERS
                        .iter()
                        .any(|name| folder.eq_ignore_ascii_case(name))
                })
            })
}

// A directory junction can redirect several recipients to the same folder.
// Not checked on `userdata` itself: players move it whole to another disk.
fn directory(path: &Path) -> io::Result<()> {
    let info = match fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("Linked folder"));
        }
    }
    if !info.is_dir() {
        return Err(io::Error::other("Expected a game folder"));
    }
    Ok(())
}

fn account_root(steam: &Path, id: &str) -> Result<PathBuf, String> {
    validate_steam_id(id)?;
    let path = accounts::steam_user_data_path(steam, id)?;
    directory(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

fn files(
    root: &Path,
    relative: &Path,
    paths: &mut Vec<PathBuf>,
    keep: fn(&Path) -> bool,
    first_only: bool,
) -> io::Result<()> {
    let folder = if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    };
    directory(&folder)?;
    for item in fs::read_dir(folder)? {
        let item = item?;
        let kind = item.file_type()?;
        if kind.is_symlink() || crate::fs_utils::is_reparse_point(&item) {
            continue;
        }
        let path = relative.join(item.file_name());
        if kind.is_dir() {
            let folder = item.file_name().to_string_lossy().to_ascii_lowercase();
            if !folder.starts_with("save") && !folder.starts_with("slot") {
                files(root, &path, paths, keep, first_only)?;
            }
        } else if kind.is_file() && keep(&path) {
            paths.push(path);
        }
        if first_only && !paths.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Whether the game folder `root` holds a file that `keep` takes.
fn has_files(root: &Path, keep: fn(&Path) -> bool) -> bool {
    let mut found = Vec::new();
    files(root, Path::new(""), &mut found, keep, true).is_ok() && !found.is_empty()
}

/// Every file of the game folder `root` that `keep` takes, by path, with its
/// bytes.
fn read_configs(root: &Path, keep: fn(&Path) -> bool) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
    let mut paths = Vec::new();
    files(root, Path::new(""), &mut paths, keep, false).map_err(|e| e.to_string())?;
    paths.sort();
    let mut configs = Vec::new();
    for path in paths {
        let bytes = fs::read(root.join(&path)).map_err(|e| e.to_string())?;
        configs.push((path, bytes));
    }
    Ok(configs)
}

pub fn games(ctx: AppCtx, source: &str) -> Result<Vec<CopyableGame>, PlatformError> {
    let steam = resolve_steam_path(&ctx)?;
    let root = account_root(&steam, source)?;
    let mut games = get_account_games(&steam, source)?;
    games.retain(|game| has_files(&root.join(&game.app_id), preference));
    Ok(games)
}

/// The games of `source` that [`copy_one`] has something to copy for.
pub(in crate::platforms::steam) fn games_with_settings(
    steam: &Path,
    source: &str,
) -> Result<Vec<CopyableGame>, AppError> {
    let root = account_root(steam, source).map_err(AppError::FileRead)?;
    let mut games = get_account_games(steam, source)?;
    games.retain(|game| has_files(&root.join(&game.app_id), setting));
    Ok(games)
}

/// Refuses a recipient folder the files of `configs` cannot safely land in.
fn check_recipient(root: &Path, configs: &[(PathBuf, Vec<u8>)]) -> Result<(), String> {
    directory(root).map_err(|e| e.to_string())?;
    for (relative, _) in configs {
        let mut folder = root.to_path_buf();
        if let Some(parent) = relative.parent() {
            for part in parent {
                folder.push(part);
                directory(&folder).map_err(|e| e.to_string())?;
            }
        }
        match fs::symlink_metadata(root.join(relative)) {
            Ok(m) if m.is_file() => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err("Cannot replace the settings file".into()),
        }
    }
    Ok(())
}

/// Replaces the settings file `path`. One the player made read-only to keep
/// its settings, which Windows refuses to replace, stays read-only.
// The lint is about Unix, where this makes a file world writable.
#[cfg_attr(windows, allow(clippy::permissions_set_readonly_false))]
fn replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(windows)]
    if let Ok(info) = fs::metadata(path) {
        let read_only = info.permissions();
        if read_only.readonly() {
            let mut writable = read_only.clone();
            writable.set_readonly(false);
            fs::set_permissions(path, writable).map_err(|e| e.to_string())?;
            let written = crate::storage::write_bytes_replacing(path, bytes);
            let _ = fs::set_permissions(path, read_only);
            return written;
        }
    }
    crate::storage::write_bytes_replacing(path, bytes)
}

/// Writes `configs` into the game folder `root`, each file whole or not at
/// all. Stops at the first failure: how many files landed, and that failure.
fn write_configs(root: &Path, configs: &[(PathBuf, Vec<u8>)]) -> (usize, Result<(), String>) {
    if let Err(error) = check_recipient(root, configs) {
        return (0, Err(error));
    }
    for (written, (relative, bytes)) in configs.iter().enumerate() {
        if let Err(error) = replace(&root.join(relative), bytes) {
            return (written, Err(error));
        }
    }
    (configs.len(), Ok(()))
}

/// Merges the settings files of one game into another account's folder. An
/// error when nothing was written, a partial result when some files were.
pub(in crate::platforms::steam) fn copy_one(
    steam: &Path,
    source: &str,
    target: &str,
    game: &str,
) -> Result<GameSettingsCopy, String> {
    let configs = read_configs(&account_root(steam, source)?.join(game), setting)?;
    let target = account_root(steam, target)?.join(game);
    let (copied, outcome) = if configs.is_empty() {
        (0, Ok(()))
    } else {
        write_configs(&target, &configs)
    };
    match outcome {
        Err(error) if copied == 0 => Err(error),
        outcome => Ok(GameSettingsCopy {
            copied,
            total: configs.len(),
            error: outcome.err(),
        }),
    }
}

pub fn copy(
    ctx: AppCtx,
    source: &str,
    game: &str,
    targets: &[String],
) -> Result<BulkEditResult, PlatformError> {
    if game.is_empty()
        || !game.bytes().all(|b| b.is_ascii_digit())
        || NON_GAME_APP_IDS.contains(&game)
    {
        return Err("Invalid game".into());
    }
    let steam = resolve_steam_path(&ctx)?;
    let known: HashSet<_> = accounts::get_accounts(&steam)?
        .into_iter()
        .map(|a| a.steam_id)
        .collect();
    if !known.contains(source) {
        return Err("Source account is no longer available".into());
    }
    let root = account_root(&steam, source)?.join(game);
    let configs = read_configs(&root, preference)?;
    if configs.is_empty() {
        return Err("No settings found".into());
    }

    let mut result = BulkEditResult {
        succeeded: 0,
        failed: vec![],
    };
    let mut seen = HashSet::new();
    for id in targets {
        if id == source || !seen.insert(id) {
            continue;
        }
        let outcome = account_root(&steam, id).and_then(|target| {
            let target = target.join(game);
            if !known.contains(id) || target == root {
                return Err("Recipient unavailable".into());
            }
            write_configs(&target, &configs).1
        });
        match outcome {
            Ok(()) => result.succeeded += 1,
            Err(error) => result.failed.push(BulkEditFailure {
                steam_id: id.clone(),
                error,
            }),
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_a_preference_or_sits_in_a_settings_folder() {
        for path in [
            "570/remote/cfg/hero_grid_config.json",
            "730/local/cfg/cs2_user_keys_0_slot0.vcfg",
            "440/remote/cfg/config.cfg",
            "remote/GameUserSettings.ini",
            "remote/Config/bindings.dat",
            "local/Preferences/deep/layout",
            "settings/audio.bin",
        ] {
            assert!(setting(Path::new(path)), "{path}");
        }
        for path in [
            "remotecache.vdf",
            "cfg/remotecache.vdf",
            "remote/progress.dat",
            "remote/profile.json",
            "remote/configs/world.dat",
            "remote/cfg/Save1.json",
            "remote/cfg/slot0.cfg",
            "remote/cfg/autosave.json",
            "remote/cfg/quicksave.dat",
            "remote/config/career.SAV",
            "remote/config/career.sav.bak",
            "remote/config/ER0000.sl2",
            "remote/config/autosave/level1.dat",
            "remote/Config/QuickSave/level1.json",
            "remote/config/gamesave.dat",
            "remote/settings/world_save.json",
        ] {
            assert!(!setting(Path::new(path)), "{path}");
        }
        // The copy to many accounts keeps its narrower rule.
        assert!(!preference(Path::new("remote/cfg/hero_grid_config.json")));
    }
}
