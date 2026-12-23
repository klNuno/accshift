//! Per-account snapshots: capture, restore staging and markers.

use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;
use crate::platforms::descriptor::schema::{DirItem, FileItem};

impl DescriptorService {
    /// Copies the live session into the account's snapshot, all of it or none:
    /// a capture that fails leaves the previous one whole, and nothing at all
    /// when the account had none.
    pub(super) fn save_snapshot(
        &self,
        app: &dyn AppContext,
        account_id: &str,
    ) -> Result<(), String> {
        let runtime = self.runtime(app)?;
        let cache_dir = self.snapshot_root(app, account_id)?;
        snapshot_crypto::replace_dir_with(&cache_dir, |staged| {
            fs::create_dir_all(staged)
                .map_err(|e| format!("Could not create auth cache dir: {e}"))?;
            for item in StateItem::all(&runtime.profile.state) {
                let dest = staged.join(item.snapshot());
                if !capture_item(&runtime, item, &dest)?
                    && !item.clear_snapshot_when_source_missing()
                {
                    // The launcher has not written this one yet. Dropping the
                    // earlier copy would restore as a signed-out session.
                    snapshot_crypto::duplicate_snapshot(&cache_dir.join(item.snapshot()), &dest)?;
                }
            }
            Ok(())
        })
    }

    /// The account's snapshot directory, or the error naming the way out when
    /// there is none. Checked before anything is closed or cleared.
    pub(super) fn require_snapshot(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
    ) -> Result<PathBuf, String> {
        let cache_dir = self.snapshot_root(app, account_id)?;
        // A folder holding none of what the descriptor marks as proof of a
        // session restores nothing: the launcher would come back on the
        // account that was already there.
        let restorable = if self.declares_snapshot_marker() {
            self.markers_have_content(&cache_dir)
        } else {
            cache_dir.exists()
        };
        if restorable {
            return Ok(cache_dir);
        }
        let hint = runtime.profile.setup.missing_snapshot_hint.trim();
        let mut message = format!("No auth snapshot found for account {account_id}.");
        if !hint.is_empty() {
            message.push(' ');
            message.push_str(hint);
        }
        Err(message)
    }

    /// Puts the account's snapshot in place of the live session, or leaves
    /// the live session as it was.
    ///
    /// Several files, folders and registry values are one credential set, so
    /// the restore runs in two phases. Everything is decrypted first, files
    /// and folders next to their live location and registry values into
    /// memory. Only then is the live state swapped, each step journaled, and
    /// a failed step undoes the ones before it.
    ///
    /// An item the snapshot does not hold is one the capture dropped because
    /// the account had none. When the descriptor clears it at capture, the
    /// live one belongs to the outgoing account and is removed.
    pub(super) fn restore_snapshot(
        &self,
        app: &dyn AppContext,
        account_id: &str,
    ) -> Result<(), String> {
        let runtime = self.runtime(app)?;
        let cache_dir = self.require_snapshot(app, &runtime, account_id)?;

        let mut steps = Vec::new();
        if let Err(error) = self.stage_restore(&runtime, &cache_dir, &mut steps) {
            discard_staging(&steps);
            return Err(error);
        }

        let mut journal = Vec::new();
        for step in &steps {
            if let Err(error) = apply_restore_step(step, &mut journal) {
                let mut message = error;
                for failure in roll_back(journal) {
                    message.push_str("; could not undo: ");
                    message.push_str(&failure);
                }
                discard_staging(&steps);
                return Err(message);
            }
        }
        for undo in journal {
            undo.forget_backup();
        }
        Ok(())
    }

    /// The first phase of a restore: decrypts everything, touches nothing
    /// live. Each staged item is pushed as soon as it exists, so a failure
    /// halfway can still clean up what came before it.
    pub(super) fn stage_restore(
        &self,
        runtime: &Runtime<'_>,
        cache_dir: &Path,
        steps: &mut Vec<RestoreStep>,
    ) -> Result<(), String> {
        for item in StateItem::all(&runtime.profile.state) {
            let source = cache_dir.join(item.snapshot());
            match item {
                StateItem::File(file) => {
                    stage_file(file, source, runtime.spec_path(&file.live)?, steps)?
                }
                StateItem::Value(value) => stage_value(value, &source, steps)?,
                StateItem::Dir(dir) => {
                    stage_dir(dir, source, runtime.spec_path(&dir.live)?, steps)?
                }
            }
        }
        Ok(())
    }

    /// Removes the launcher caches keyed to the account that just left. They
    /// are never captured: they hold no credential, only material the launcher
    /// rebuilds, and keeping them across a switch shows the previous account.
    pub(super) fn clear_caches(&self, app: &dyn AppContext) {
        let Ok(profile) = self.profile() else {
            return;
        };
        if profile.state.caches.is_empty() {
            return;
        }
        let Ok(runtime) = self.runtime(app) else {
            return;
        };
        for template in &profile.state.caches {
            if let Ok(path) = runtime.path(template) {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }

    /// Whether this account has anything worth restoring.
    #[cfg(all(test, windows))]
    pub(super) fn has_snapshot(&self, app: &dyn AppContext, account_id: &str) -> bool {
        self.snapshot_has_content(app, account_id)
    }

    /// Whether this account has anything worth restoring, under the
    /// platform's snapshots folder resolved once by the caller.
    pub(super) fn has_snapshot_in(&self, snapshots: Option<&Path>, account_id: &str) -> bool {
        snapshots.is_some_and(|dir| self.markers_have_content(&dir.join(account_id)))
    }

    pub(super) fn snapshot_has_content(&self, app: &dyn AppContext, account_id: &str) -> bool {
        self.snapshot_root(app, account_id)
            .is_ok_and(|cache_dir| self.markers_have_content(&cache_dir))
    }

    /// True when one of the declared markers holds something. A marker that
    /// exists but is empty means the launcher was closed before it wrote the
    /// session, and restoring it would land on the login screen.
    fn markers_have_content(&self, cache_dir: &Path) -> bool {
        self.markers_under(cache_dir)
            .iter()
            .any(|path| path_has_content(path, true))
    }

    /// Whether anything in the descriptor can answer the questions above.
    /// A descriptor declaring no marker never claims to hold a snapshot.
    pub(super) fn declares_snapshot_marker(&self) -> bool {
        self.profile()
            .map(|profile| StateItem::all(&profile.state).any(StateItem::snapshot_marker))
            .unwrap_or(false)
    }

    pub(super) fn markers_under(&self, cache_dir: &Path) -> Vec<PathBuf> {
        let Ok(profile) = self.profile() else {
            return Vec::new();
        };
        StateItem::all(&profile.state)
            .filter(|item| item.snapshot_marker())
            .map(|item| cache_dir.join(item.snapshot()))
            .collect()
    }

    /// Clears the live session so a fresh sign-in starts from the login screen.
    /// Only the setup path calls this; a switch restores over the live state
    /// instead.
    pub(super) fn clear_live_state(&self, app: &dyn AppContext) -> Result<(), String> {
        let runtime = self.runtime(app)?;
        let state = &runtime.profile.state;
        for item in StateItem::all(state).filter(|item| item.clear_on_setup()) {
            match item {
                StateItem::File(file) => {
                    let _ = fs::remove_file(runtime.spec_path(&file.live)?);
                }
                StateItem::Value(value) => reg::delete(value.root, &value.key, &value.value),
                StateItem::Dir(dir) => {
                    let _ = fs::remove_dir_all(runtime.spec_path(&dir.live)?);
                }
            }
        }
        for template in &runtime.profile.state.caches {
            if let Ok(path) = runtime.path(template) {
                let _ = fs::remove_dir_all(&path);
            }
        }
        Ok(())
    }

    /// Frees the keyring entries the snapshot files point at, then removes the
    /// account's snapshot directory.
    pub(super) fn delete_snapshot(&self, app: &dyn AppContext, account_id: &str) {
        let Ok(profile) = self.profile() else {
            return;
        };
        let Ok(cache_dir) = self.snapshot_root(app, account_id) else {
            return;
        };
        for item in StateItem::all(&profile.state) {
            let snapshot = cache_dir.join(item.snapshot());
            match item {
                StateItem::Dir(_) => free_dir_secrets(&snapshot),
                StateItem::File(_) | StateItem::Value(_) => delete_encrypted_file_secret(&snapshot),
            }
        }
        let _ = fs::remove_dir_all(&cache_dir);
    }

    /// Records usage of the signed-in account and refreshes its snapshot
    /// before the live session is replaced.
    ///
    /// Returns `Err` when an account IS signed in but could not be captured,
    /// so the caller aborts before killing the launcher: proceeding would
    /// strand that account signed out with no backup.
    pub(super) fn capture_current_account(&self, app: &dyn AppContext) -> Result<(), String> {
        let Some(current_id) = self.current_account_id(app) else {
            return Ok(());
        };
        if !self.capture_worth_running(app) {
            // Nothing live to capture: keeping the snapshot taken while the
            // account was signed in beats replacing it with an empty one.
            return Ok(());
        }
        let Some(target) = self.capture_target(app, current_id) else {
            return Ok(());
        };
        // Identity sources still name a forgotten account. Touching it would
        // put the row back and lift the block, then the snapshot write would
        // store the session the user just asked to drop.
        if self.capture_blocked(app, &target) {
            return Ok(());
        }
        let _ = config_bridge::touch_account(app, &self.descriptor.id, &target, now_unix_ms());
        self.save_snapshot(app, &target)
    }

    /// True when `account_id` is on the forget blocklist. A capture is a
    /// refresh, not a way back in for an account the user removed. An
    /// account that was never added is still adopted: skipping it would let
    /// the switch replace its live session with no copy kept anywhere.
    fn capture_blocked(&self, app: &dyn AppContext, account_id: &str) -> bool {
        let cfg = config::load_config(app);
        let id = self.normalise_id(account_id);
        config_bridge::blocklist_in(&cfg, &self.descriptor.id)
            .iter()
            .any(|stored| self.normalise_id(stored) == id)
    }

    /// Which account's snapshot the live session goes into, `None` to skip
    /// the capture.
    ///
    /// A platform tracked through the config only knows which account we
    /// last put in place. When the launcher can also say who is signed in and
    /// names someone else, the user switched inside the launcher: capturing
    /// under the marker would overwrite that account's snapshot with another
    /// account's session. The session goes to the account it belongs to when
    /// that one is tracked, and nowhere otherwise.
    pub(super) fn capture_target(&self, app: &dyn AppContext, marker: String) -> Option<String> {
        let Ok(runtime) = self.runtime(app) else {
            return Some(marker);
        };
        let cfg = config::load_config(app);
        let identity = &runtime.profile.identity;
        if identity.current != CurrentSource::Config
            || matches!(identity.source, IdentitySource::Synthetic)
        {
            return Some(marker);
        }
        let Some(live) = self.live_identity(&runtime, &cfg) else {
            return Some(marker);
        };
        if live == marker {
            return Some(marker);
        }
        let source = format!("{}.capture", self.descriptor.id);
        let details = format!("marker={}; live={}", redact_id(&marker), redact_id(&live));
        let tracked = config_bridge::accounts_in(&cfg, &self.descriptor.id)
            .iter()
            .any(|account| self.normalise_id(&account.account_id) == live);
        if tracked {
            log_platform_info(
                app,
                &source,
                "Live session belongs to another tracked account, captured there",
                details,
            );
            Some(live)
        } else {
            log_platform_info(
                app,
                &source,
                "Live session belongs to an untracked account, capture skipped",
                details,
            );
            None
        }
    }

    /// Whether the descriptor's own gate on capturing is satisfied.
    pub(super) fn capture_worth_running(&self, app: &dyn AppContext) -> bool {
        let Ok(runtime) = self.runtime(app) else {
            return true;
        };
        runtime
            .profile
            .state
            .capture_when
            .iter()
            .all(|condition| self.condition_holds(&runtime, condition, ConditionInput::default()))
    }
}

/// Encrypts one live item into `dest`. `false` when the machine has none.
fn capture_item(runtime: &Runtime<'_>, item: StateItem<'_>, dest: &Path) -> Result<bool, String> {
    match item {
        StateItem::File(file) => {
            let live = runtime.spec_path(&file.live)?;
            if !live.is_file() {
                return Ok(false);
            }
            snapshot_crypto::encrypted_copy_file(&live, dest)?;
        }
        StateItem::Value(value) => {
            let Some(data) = reg::read(value.root, &value.key, &value.value) else {
                return Ok(false);
            };
            snapshot_crypto::write_encrypted_bytes(dest, data.as_bytes())?;
        }
        StateItem::Dir(dir) => {
            let live = runtime.spec_path(&dir.live)?;
            if !live.is_dir() {
                return Ok(false);
            }
            let ignored: Vec<&str> = dir.ignored_names.iter().map(String::as_str).collect();
            snapshot_crypto::encrypted_copy_dir(
                &live,
                dest,
                DirCopyOptions {
                    ignored_names: &ignored,
                    follow_symlinks: dir.follow_symlinks,
                },
            )?;
        }
    }
    Ok(true)
}

/// Decrypts a snapshot file next to its live location. A snapshot the
/// account does not hold removes the live file when the capture would have
/// dropped it.
fn stage_file(
    item: &FileItem,
    source: PathBuf,
    live: PathBuf,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    if !source.exists() {
        if item.clear_snapshot_when_source_missing && live.exists() {
            steps.push(RestoreStep::RemoveFile { live });
        }
        return Ok(());
    }
    if let Some(parent) = live.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
    }
    let staging = staging_path(&live);
    let result = decrypted_copy_file(&source, &staging);
    steps.push(RestoreStep::File {
        staging,
        live,
        remove_live_first: item.remove_live_before_restore,
    });
    result
}

/// Decrypts a registry value snapshot into memory.
fn stage_value(
    item: &RegistryItem,
    source: &Path,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    if !source.exists() {
        if item.clear_snapshot_when_source_missing {
            steps.push(RestoreStep::RemoveValue { item: item.clone() });
        }
        return Ok(());
    }
    let bytes = read_decrypted_bytes(source)?;
    let data = String::from_utf8(bytes).map_err(|_| {
        format!(
            "Snapshot of {} is not text",
            reg::display(item.root, &item.key, &item.value)
        )
    })?;
    steps.push(RestoreStep::Value {
        item: item.clone(),
        data: data.trim().to_string(),
    });
    Ok(())
}

/// Decrypts a snapshot directory next to its live location.
fn stage_dir(
    item: &DirItem,
    source: PathBuf,
    live: PathBuf,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    if !source.exists() {
        if item.clear_snapshot_when_source_missing && live.exists() {
            steps.push(RestoreStep::RemoveDir { live });
        }
        return Ok(());
    }
    let staging = staging_path(&live);
    let _ = fs::remove_dir_all(&staging);
    let ignored: Vec<&str> = item.ignored_names.iter().map(String::as_str).collect();
    let result = snapshot_crypto::decrypted_copy_dir(
        &source,
        &staging,
        DirCopyOptions {
            ignored_names: &ignored,
            follow_symlinks: item.follow_symlinks,
        },
    );
    steps.push(RestoreStep::Dir { staging, live });
    result
}
