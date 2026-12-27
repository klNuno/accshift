//! The storage manifest: every store and target with a fingerprint of what it holds.

#[allow(unused_imports)]
use super::*;
use crate::config::{local_config, portable_config, without_window, AppConfig};

pub fn build_storage_manifest(app_handle: &dyn AppContext) -> Result<StorageManifest, String> {
    let mut store_paths = Vec::with_capacity(CLIENT_STORES.len());
    for store in CLIENT_STORES {
        store_paths.push((store.id, client_store_path(app_handle, store.id)?));
    }
    build_storage_manifest_with_store_paths(app_handle, &store_paths)
}

/// Same manifest as `build_storage_manifest`, but reusing store paths the
/// caller already resolved: `client_store_path` walks the legacy tree and
/// allocates a dozen `PathBuf`s per store, so a snapshot load must not pay
/// for it twice.
pub(super) fn build_storage_manifest_with_store_paths(
    app_handle: &dyn AppContext,
    store_paths: &[(&str, PathBuf)],
) -> Result<StorageManifest, String> {
    let mut stores = BTreeMap::new();
    for (store_id, path) in store_paths {
        stores.insert((*store_id).to_string(), fingerprint_file(path)?);
    }
    for (target_id, target) in non_store_manifest_targets(app_handle)? {
        let fingerprint = match target {
            ManifestTarget::Config(path, part) => fingerprint_config(&path, part)?,
            ManifestTarget::Dir(path, depth) => fingerprint_dir(&path, depth)?,
        };
        stores.insert(target_id, fingerprint);
    }

    Ok(StorageManifest {
        schema_version: STORAGE_SCHEMA_VERSION,
        stores,
    })
}

pub(super) fn legacy_client_store_path(
    app_handle: &dyn AppContext,
    store_id: &str,
) -> Result<Option<PathBuf>, String> {
    let Some(layout) = client_store_layout(store_id) else {
        return Ok(None);
    };
    let Some(legacy) = layout.legacy else {
        return Ok(None);
    };
    let root = match layout.root {
        StoreRoot::Config => app_config_root(app_handle)?,
        StoreRoot::Cache => app_cache_root(app_handle)?,
    };

    Ok(Some(join_all(root, legacy)))
}

pub(super) fn non_store_manifest_targets(
    app_handle: &dyn AppContext,
) -> Result<Vec<(String, ManifestTarget)>, String> {
    let targets = vec![
        (
            TARGET_APP_CONFIG_PORTABLE.to_string(),
            ManifestTarget::Config(portable_config_path(app_handle)?, portable_config),
        ),
        (
            TARGET_APP_CONFIG_LOCAL.to_string(),
            ManifestTarget::Config(local_config_path(app_handle)?, local_config),
        ),
        (
            TARGET_CUSTOM_THEMES.to_string(),
            ManifestTarget::Dir(themes_dir(app_handle)?, 2),
        ),
        (
            TARGET_RIOT_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "riot")?, 1),
        ),
        (
            TARGET_UBISOFT_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "ubisoft")?, 1),
        ),
        (
            TARGET_EPIC_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "epic")?, 1),
        ),
        (
            TARGET_GOG_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "gog")?, 1),
        ),
        (
            TARGET_JAGEX_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "jagex")?, 1),
        ),
        (
            TARGET_DISCORD_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "discord")?, 1),
        ),
        (
            TARGET_EA_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "ea")?, 1),
        ),
        (
            TARGET_ROCKSTAR_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "rockstar")?, 1),
        ),
        (
            TARGET_CHATGPT_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "chatgpt")?, 1),
        ),
        (
            TARGET_CLAUDE_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "claude")?, 1),
        ),
        (
            TARGET_ANTIGRAVITY_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "antigravity")?, 1),
        ),
        (
            TARGET_GENSHIN_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "genshin")?, 1),
        ),
        (
            TARGET_STARRAIL_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "starrail")?, 1),
        ),
        (
            TARGET_ZENLESS_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "zenless")?, 1),
        ),
        (
            TARGET_PETITPLANET_SNAPSHOTS.to_string(),
            ManifestTarget::Dir(platform_snapshots_dir(app_handle, "petitplanet")?, 1),
        ),
    ];

    Ok(targets)
}

pub(super) fn fingerprint_file(path: &Path) -> Result<String, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("Could not read metadata {}: {e}", path.display())),
    };

    Ok(format!(
        "file:{}:{}",
        metadata.len(),
        modified_ms(&metadata)
    ))
}

/// What a config file says beside the window geometry, which this app saves
/// on every move and nobody has to reload for. It is compared as `part`, which
/// a save writes, so one that creates the file or puts it in order changes
/// nothing. A file that does not parse falls back to its size and time.
pub(super) fn fingerprint_config(
    path: &Path,
    part: fn(&AppConfig) -> AppConfig,
) -> Result<String, String> {
    let config = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<AppConfig>(&bytes).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(AppConfig::default()),
        Err(_) => None,
    };
    let Some(config) = config else {
        return fingerprint_file(path);
    };
    let kept = serde_json::to_vec(&without_window(part(&config)))
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    Ok(format!("config:{:016x}", fnv1a64(&kept)))
}

pub(super) fn fingerprint_dir(path: &Path, depth: usize) -> Result<String, String> {
    if !path.exists() {
        return Ok(String::new());
    }

    let mut entries = Vec::new();
    collect_dir_entries(path, path, depth, &mut entries)?;
    let joined = entries.join("|");
    Ok(format!(
        "dir:{}:{:016x}",
        entries.len(),
        fnv1a64(joined.as_bytes())
    ))
}

pub(super) fn collect_dir_entries(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(current)
        .map_err(|e| format!("Could not read directory {}: {e}", current.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Could not read directory entry {}: {e}", current.display()))?;

    entries.sort_by_cached_key(|entry| entry.file_name().to_string_lossy().into_owned());

    for entry in entries {
        let path = entry.path();
        let metadata = entry
            .metadata()
            .map_err(|e| format!("Could not read metadata {}: {e}", path.display()))?;
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let kind = if metadata.is_dir() { "d" } else { "f" };
        out.push(format!(
            "{kind}:{relative}:{}:{}",
            metadata.len(),
            modified_ms(&metadata)
        ));

        if metadata.is_dir() && depth > 0 {
            collect_dir_entries(root, &path, depth - 1, out)?;
        }
    }

    Ok(())
}

pub(super) fn modified_ms(metadata: &fs::Metadata) -> u128 {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

pub(super) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
