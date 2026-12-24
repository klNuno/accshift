//! JSON and byte files written atomically, read back with the `.bak` fallback.

#[allow(unused_imports)]
use super::*;

/// Ceiling for JSON stores read into memory. The largest legitimate store
/// (profile caches) stays well under 1 MB; anything bigger is corrupt or
/// hostile.
pub(super) const MAX_JSON_STORE_BYTES: u64 = 32 * 1024 * 1024;

/// Why a JSON file could not be served.
#[derive(Debug)]
pub(super) enum JsonReadError {
    /// The file is there but neither it nor its `.bak` is this JSON, or it is
    /// over the size ceiling. Reading it again cannot help.
    Corrupt(String),
    /// The OS refused the read (locked, permissions, I/O). The content may be
    /// perfectly good.
    Unreadable(String),
}

impl JsonReadError {
    pub(super) fn into_message(self) -> String {
        match self {
            JsonReadError::Corrupt(message) | JsonReadError::Unreadable(message) => message,
        }
    }
}

pub fn read_json_if_exists<T>(path: &Path) -> Result<Option<T>, String>
where
    T: DeserializeOwned,
{
    read_json_classified(path).map_err(JsonReadError::into_message)
}

/// [`read_json_if_exists`], telling a corrupt file from an unreadable one.
pub(super) fn read_json_classified<T>(path: &Path) -> Result<Option<T>, JsonReadError>
where
    T: DeserializeOwned,
{
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() > MAX_JSON_STORE_BYTES {
            return Err(JsonReadError::Corrupt(format!(
                "Refusing to read {}: file is {} bytes (limit {MAX_JSON_STORE_BYTES})",
                path.display(),
                meta.len()
            )));
        }
    }
    let primary: Result<Option<T>, JsonReadError> = match fs::read_to_string(path) {
        Ok(data) => match serde_json::from_str::<T>(&data) {
            Ok(value) => return Ok(Some(value)),
            Err(e) => Err(JsonReadError::Corrupt(format!(
                "Could not parse JSON {}: {e}",
                path.display()
            ))),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // Bytes that are not UTF-8 are not JSON either.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err(JsonReadError::Corrupt(
            format!("Could not parse JSON {}: {e}", path.display()),
        )),
        // A locked or unreadable primary may be perfectly good: an older .bak
        // served here would be written back by the next save as a rollback.
        Err(e) => {
            return Err(JsonReadError::Unreadable(format!(
                "Could not read file {}: {e}",
                path.display()
            )))
        }
    };

    // Primary file missing or corrupt: a write_bytes_atomic fallback that
    // crashed mid-replace leaves a valid .bak behind. Serve it, but leave the
    // primary alone: the next write replaces it, and a read path that copies
    // files around races every other reader.
    let bak_path = backup_path(path);
    if bak_path != path {
        if let Ok(data) = fs::read_to_string(&bak_path) {
            if let Ok(value) = serde_json::from_str::<T>(&data) {
                return Ok(Some(value));
            }
        }
    }

    primary
}

/// Where the copy-over fallback keeps the original. accshift's JSON stores
/// use `<stem>.bak`, the name every release has read back. Any other file
/// belongs to a launcher (`loginusers.vdf`, `registry.vdf`,
/// `Battle.net.config`), where `<stem>.bak` may be the user's own copy: those
/// get a name nobody else writes, so neither the fallback nor the cleanup
/// after a clean rename can touch it.
pub(super) fn backup_path(path: &Path) -> std::path::PathBuf {
    if path.extension().is_some_and(|ext| ext == "json") {
        return path.with_extension("bak");
    }
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("file"));
    name.push(".accshift-bak");
    path.with_file_name(name)
}

/// Temp-file sibling unique to this process and this call, so a concurrent
/// GUI and CLI, or two writes of one target, never share a temp file. Its
/// name is short and does not grow with the target's: a target whose name
/// is as long as a file name can be still gets one. No loader reads `.tmp`.
pub(super) fn unique_tmp_path(path: &Path) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    path.with_file_name(format!(".accshift-{}-{n}.tmp", std::process::id()))
}

/// Whether `name` is one [`unique_tmp_path`] gives.
fn is_tmp_name(name: &str) -> bool {
    let numbers = name
        .strip_prefix(".accshift-")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .and_then(|rest| rest.split_once('-'));
    numbers.is_some_and(|(process, n)| {
        [process, n]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// A temp file younger than this may belong to a write that goes on.
const STALE_TMP_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Deletes the temp files that writes cut short left in the app's own folders,
/// the saved sessions included, and returns how many. Each holds a whole copy
/// of the file it was to replace.
pub fn remove_stale_temp_files(app_handle: &dyn AppContext) -> usize {
    let mut folders = client_store_folders(app_handle);
    if let Ok(root) = app_data_root(app_handle) {
        folders.push(root.join("state"));
    }
    if let Ok(root) = app_local_data_root(app_handle) {
        folders.extend([root.join("state"), root.join("platforms")]);
    }
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            // Of the entry itself: a link is not followed.
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() && !crate::fs_utils::is_reparse_point(&entry) {
                folders.push(entry.path());
            }
            let age = metadata
                .modified()
                .ok()
                .and_then(|written| now.duration_since(written).ok());
            if metadata.is_file()
                && entry.file_name().to_str().is_some_and(is_tmp_name)
                && age.is_some_and(|age| age >= STALE_TMP_AGE)
                && fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
    }
    removed
}

/// Writes `bytes` to a new temp file next to `path`, synced.
fn stage_tmp(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<std::path::PathBuf, String> {
    let tmp_path = unique_tmp_path(path);
    let written = temp_blocked(path).and_then(|()| write_synced(&tmp_path, bytes, mode));
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Could not write temp file {}: {e}",
            tmp_path.display()
        ));
    }
    Ok(tmp_path)
}

/// The targets whose temp file a test blocked. Shared by every thread: a
/// load writes its stores from several. Each test blocks its own paths.
#[cfg(test)]
static TEMP_BLOCKED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Test seam: an error when a test blocked the temp file of `path`.
fn temp_blocked(path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if TEMP_BLOCKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|p| p == path)
    {
        return Err(std::io::Error::other("temp file blocked by a test"));
    }
    let _ = path;
    Ok(())
}

/// Test seam: no write of `path` can create its temp file
/// until the guard drops, so the write fails before it could touch `path`.
#[cfg(test)]
#[must_use]
pub(crate) fn block_temp_file(path: &Path) -> TempBlock {
    TEMP_BLOCKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(path.to_path_buf());
    TempBlock(path.to_path_buf())
}

#[cfg(test)]
pub(crate) struct TempBlock(std::path::PathBuf);

#[cfg(test)]
impl Drop for TempBlock {
    fn drop(&mut self) {
        TEMP_BLOCKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|p| *p != self.0);
    }
}

/// Write `bytes` to `path` via temp file + rename. On Windows the rename can
/// fail transiently (antivirus, file indexing); retry briefly, then fall back
/// to copy-over-existing with a .bak of the original. The fallback never
/// deletes the original before the new content lands, and `read_json_if_exists`
/// recovers from the .bak if a crash interrupts the copy.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_with_fallback(path, bytes, mode_of(path))
}

/// [`write_bytes_atomic`] for a file prepared to take the place of `live`: it
/// has the mode of `live` from its creation, or is the owner's alone when
/// there is no `live`.
pub fn write_bytes_in_place_of(path: &Path, live: &Path, bytes: &[u8]) -> Result<(), String> {
    write_with_fallback(path, bytes, mode_of(live).or(Some(0o600)))
}

fn write_with_fallback(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
    }

    let tmp_path = stage_tmp(path, bytes, mode)?;
    let bak_path = backup_path(path);
    if rename_with_retry(&tmp_path, path).is_ok() {
        sync_parent_dir(path);
        // A .bak left by an earlier failed copy-over now holds an older
        // version than the primary. Drop it so a later read cannot serve it.
        if bak_path != path {
            let _ = fs::remove_file(&bak_path);
        }
        return Ok(());
    }

    if path.exists() {
        let _ = fs::copy(path, &bak_path);
    }
    finalize_copy_over(&tmp_path, path, &bak_path)
}

/// Writes `bytes` to `path` through a synced temp file renamed over it, with
/// the brief retry of [`write_bytes_atomic`] but no copy-over fallback. When
/// the rename still fails, the temp file is removed and the error returned:
/// `path` keeps every old byte, and no `.bak` is left beside it. For a file
/// read by a loader that knows nothing of the `.bak` recovery copy.
pub fn write_bytes_replacing(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
    }
    let tmp_path = stage_tmp(path, bytes, mode_of(path))?;
    match rename_with_retry(&tmp_path, path) {
        Ok(()) => {
            sync_parent_dir(path);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            Err(format!("Could not replace {}: {e}", path.display()))
        }
    }
}

/// Renames `tmp_path` over `path`, which it replaces on every OS. On Windows
/// the rename can fail transiently (antivirus, file indexing): it is retried
/// briefly before the error is returned.
fn rename_with_retry(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
    let mut result = rename_over(tmp_path, path);
    for delay_ms in [50, 100, 200] {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        result = rename_over(tmp_path, path);
    }
    result
}

fn rename_over(tmp_path: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if RENAME_FAILS.with(std::cell::Cell::get) {
        return Err(std::io::Error::other("rename forced to fail by a test"));
    }
    fs::rename(tmp_path, path)
}

#[cfg(test)]
thread_local! {
    static RENAME_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Test seam: every rename into place on this thread fails while `on`.
#[cfg(test)]
pub(crate) fn force_rename_failures(on: bool) {
    RENAME_FAILS.with(|fails| fails.set(on));
}

/// The permission bits of the file at `path`. A rename replaces a file and with
/// it its mode: a launcher's owner-only session file must stay owner-only.
#[cfg(unix)]
fn mode_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path).ok()?;
    Some(meta.permissions().mode() & 0o7777)
}

/// Windows has no mode: the folder says who may read a file.
#[cfg(not(unix))]
fn mode_of(_: &Path) -> Option<u32> {
    None
}

/// Write and flush to disk before the caller renames the file into place.
/// Without the flush, a power cut after the rename can leave the new name
/// pointing at empty or zeroed data on NTFS and ext4.
/// The file has `mode` before it holds a byte, on the systems that have one.
fn write_synced(path: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    }
    let mut file = options.open(path)?;
    // The umask took bits off.
    #[cfg(unix)]
    if let Some(mode) = mode {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        let _ = file.set_permissions(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Flushes the directory entry the rename just changed. Without it, ext4 and
/// APFS can lose the rename on a power cut and bring back the old file, or
/// no file at all on a first write. Best effort: the content is already
/// durable, and Windows has no directory handle to flush (NTFS journals the
/// rename itself).
fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Copies `tmp_path` over `path` to finish the write when the rename
/// fallback above triggered. Once the copy lands, `path` already holds the
/// new content durably, so cleaning up the leftover `.bak` is best-effort
/// and must never turn an otherwise-successful write into a reported
/// failure: a stray `.bak` is already handled safely by
/// `read_json_if_exists`'s recovery logic.
pub(super) fn finalize_copy_over(
    tmp_path: &Path,
    path: &Path,
    bak_path: &Path,
) -> Result<(), String> {
    match fs::copy(tmp_path, path) {
        Ok(_) => {
            let _ = fs::remove_file(tmp_path);
            let _ = fs::remove_file(bak_path);
            Ok(())
        }
        Err(e) => {
            // Keep the .bak on disk: the next read recovers from it.
            let _ = fs::remove_file(tmp_path);
            Err(format!("Could not finalize file {}: {e}", path.display()))
        }
    }
}

pub fn write_json_atomic<T>(path: &Path, value: &T) -> Result<(), String>
where
    T: Serialize,
{
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| format!("Could not serialize JSON {}: {e}", path.display()))?;
    write_bytes_atomic(path, json.as_bytes())
}

/// Like [`write_json_atomic`], but leaves the file alone when it already holds
/// exactly these bytes. Returns whether it wrote.
pub fn write_json_if_changed<T>(path: &Path, value: &T) -> Result<bool, String>
where
    T: Serialize,
{
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| format!("Could not serialize JSON {}: {e}", path.display()))?;
    if fs::read(path).is_ok_and(|current| current == json.as_bytes()) {
        return Ok(false);
    }
    write_bytes_atomic(path, json.as_bytes())?;
    Ok(true)
}
