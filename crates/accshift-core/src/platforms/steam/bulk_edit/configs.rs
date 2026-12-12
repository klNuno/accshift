//! Copy recognized game preferences, never replace a recipient's game directory.
//! The caller holds the same operation lock as other Steam writes.
use super::{BulkEditFailure, BulkEditResult, CopyableGame, NON_GAME_APP_IDS};
use crate::error::PlatformError;
use crate::platforms::steam::{accounts, resolve_steam_path, validate_steam_id};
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

// A directory junction can redirect several recipients to the same folder.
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
    directory(&steam.join("userdata")).map_err(|e| e.to_string())?;
    directory(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

fn files(
    root: &Path,
    relative: &Path,
    paths: &mut Vec<PathBuf>,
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
                files(root, &path, paths, first_only)?;
            }
        } else if kind.is_file() && preference(&path) {
            paths.push(path);
        }
        if first_only && !paths.is_empty() {
            break;
        }
    }
    Ok(())
}

pub fn games(ctx: AppCtx, source: &str) -> Result<Vec<CopyableGame>, PlatformError> {
    let steam = resolve_steam_path(&ctx)?;
    let root = account_root(&steam, source)?;
    let mut games = accounts::get_copyable_games(&steam, source)?;
    games.retain(|game| {
        let mut found = Vec::new();
        files(&root.join(&game.app_id), Path::new(""), &mut found, true).is_ok()
            && !found.is_empty()
    });
    Ok(games)
}

fn write_configs(root: &Path, configs: &[(PathBuf, Vec<u8>)]) -> Result<(), String> {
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
    for (relative, bytes) in configs {
        crate::storage::write_bytes_replacing(&root.join(relative), bytes)?;
    }
    Ok(())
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
    let mut paths = Vec::new();
    files(&root, Path::new(""), &mut paths, false).map_err(|e| e.to_string())?;
    if paths.is_empty() {
        return Err("No settings found".into());
    }
    let mut configs = Vec::new();
    for path in paths {
        let bytes = fs::read(root.join(&path)).map_err(|e| e.to_string())?;
        configs.push((path, bytes));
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
            write_configs(&target, &configs)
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
