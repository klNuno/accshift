//! What a restore leaves on disk so that one cut halfway can be undone.

use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;

/// One restore in progress. The file exists from before the first write until
/// the live state is whole again, whichever way it ended.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RestoreJournal {
    platform: String,
    account: String,
    /// Every step went through: only the outgoing copies are left to delete.
    pub(super) done: bool,
    /// Decrypted copies waiting next to their live location.
    staging: Vec<PathBuf>,
    /// Empty while the restore is still decrypting.
    pub(super) steps: Vec<Undo>,
}

impl RestoreJournal {
    pub(super) fn new(platform: &str, account: &str, staging: Vec<PathBuf>) -> Self {
        Self {
            platform: platform.to_string(),
            account: account.to_string(),
            done: false,
            staging,
            steps: Vec::new(),
        }
    }
}

impl DescriptorService {
    fn journal_path(&self, app: &dyn AppContext) -> Result<PathBuf, String> {
        Ok(crate::storage::restore_journals_dir(app)?.join(format!("{}.json", self.id())))
    }

    pub(super) fn write_journal(
        &self,
        app: &dyn AppContext,
        journal: &RestoreJournal,
    ) -> Result<(), String> {
        let bytes = serde_json::to_vec(journal)
            .map_err(|e| format!("Could not write the restore journal: {e}"))?;
        crate::storage::write_bytes_atomic(&self.journal_path(app)?, &bytes)
    }

    /// Every place a restore may decrypt to.
    pub(super) fn staging_paths(&self, runtime: &Runtime<'_>) -> Result<Vec<PathBuf>, String> {
        let mut paths = Vec::new();
        for item in StateItem::all(&runtime.profile.state) {
            let live = match item {
                StateItem::File(file) => runtime.spec_path(&file.live)?,
                StateItem::Dir(dir) => runtime.spec_path(&dir.live)?,
                StateItem::Value(_) => continue,
            };
            paths.push(staging_path(&live));
        }
        Ok(paths)
    }

    /// Ends a restore. One that failed is undone; what cannot be stays in the
    /// journal, for the next operation to try again.
    pub(super) fn close_restore(
        &self,
        app: &dyn AppContext,
        mut journal: RestoreJournal,
        applied: Result<(), String>,
    ) -> Result<(), String> {
        let mut failures = Vec::new();
        if applied.is_ok() {
            journal.steps.iter().for_each(Undo::forget_backup);
        } else {
            journal.done = false;
            failures = roll_back(&mut journal.steps);
        }
        for path in &journal.staging {
            let _ = remove(path);
        }
        if failures.is_empty() {
            remove(&self.journal_path(app)?)?;
        } else {
            self.write_journal(app, &journal)?;
        }
        applied.map_err(|mut message| {
            for failure in failures {
                message.push_str("; could not undo: ");
                message.push_str(&failure);
            }
            message
        })
    }

    /// Undoes a restore the process did not live to finish, once the launcher
    /// is closed. Before any capture: the live state may mix two accounts.
    pub(super) fn settle_before(
        &self,
        app: &dyn AppContext,
        closed: &mut bool,
    ) -> Result<(), String> {
        if !self.journal_path(app)?.exists() {
            return Ok(());
        }
        self.quit_and_wait(app, closed)?;
        self.undo_interrupted_restore(app)
    }

    /// Puts back what a restore cut halfway had moved aside, or deletes it when
    /// every step had gone through.
    pub(super) fn undo_interrupted_restore(&self, app: &dyn AppContext) -> Result<(), String> {
        let path = self.journal_path(app)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
        };
        let source = format!("{}.restore_journal", self.id());
        let mut journal: RestoreJournal = match serde_json::from_slice(&bytes) {
            Ok(journal) => journal,
            Err(error) => {
                // The copies it named stay where they are.
                log_platform_error(app, &source, "Dropped an unreadable restore journal", {
                    error.to_string()
                });
                return remove(&path);
            }
        };
        // The descriptor may have changed since. Nothing outside its roots is
        // touched, whatever the file says, nor outside the account folders.
        let runtime = self.runtime(app)?;
        let snapshots = crate::storage::platform_snapshots_dir(app, self.id())?;
        let allowed = |path: &Path| {
            path.parent() == Some(snapshots.as_path())
                || runtime.sandbox.ensure_allowed(path).is_ok()
        };
        journal.steps.retain(|step| step.live().is_none_or(allowed));
        journal.staging.retain(|path| allowed(path));

        let account = redact_id(&journal.account);
        let failures = if journal.done {
            journal.steps.iter().for_each(Undo::forget_backup);
            Vec::new()
        } else {
            roll_back(&mut journal.steps)
        };
        for path in &journal.staging {
            let _ = remove(path);
        }
        if !failures.is_empty() {
            self.write_journal(app, &journal)?;
            return Err(format!(
                "Could not undo an interrupted switch: {}",
                failures.join("; ")
            ));
        }
        log_platform_info(
            app,
            &source,
            "Settled a restore that had been interrupted",
            format!("target={account}; done={}", journal.done),
        );
        remove(&path)
    }

    /// The startup pass. A running launcher holds the files, so its restore
    /// waits for the next operation, which closes it.
    pub(crate) fn settle_at_startup(&self, app: &dyn AppContext) -> Result<(), String> {
        let snapshots = crate::storage::platform_snapshots_dir(app, self.id())?;
        remove(&snapshots.join(IDENTITY_SCRATCH_DIR))?;
        snapshot_crypto::settle_interrupted_captures(&snapshots)?;
        if !self.journal_path(app)?.exists() || self.is_running() {
            return Ok(());
        }
        self.undo_interrupted_restore(app)
    }
}
