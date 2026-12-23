//! What a restore leaves on disk so that one cut halfway can be undone.

use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;

/// One restore in progress. The file exists from before the first write until
/// the live state is whole, its account recorded and every copy deleted,
/// whichever way it ended.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RestoreJournal {
    platform: String,
    account: String,
    /// Whose session was live before, `None` when nobody could tell. An undo
    /// puts it back, and nothing on the machine may say so.
    outgoing: Option<String>,
    /// The live state is whole and its account recorded: only copies are left
    /// to delete.
    pub(super) done: bool,
    /// Decrypted copies to delete at the end: the ones waiting next to their
    /// live location, and what an earlier restore could not delete.
    staging: Vec<PathBuf>,
    /// Empty while the restore is still decrypting.
    pub(super) steps: Vec<Undo>,
}

impl RestoreJournal {
    pub(super) fn new(
        platform: &str,
        account: &str,
        outgoing: Option<String>,
        staging: Vec<PathBuf>,
    ) -> Self {
        Self {
            platform: platform.to_string(),
            account: account.to_string(),
            outgoing,
            done: false,
            staging,
            steps: Vec::new(),
        }
    }
}

impl DescriptorService {
    pub(super) fn journal_path(&self, app: &dyn AppContext) -> Result<PathBuf, String> {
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

    /// Every place a restore may decrypt to, and the copies an earlier one
    /// left: this journal replaces the only file that names them.
    pub(super) fn staging_paths(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
    ) -> Result<Vec<PathBuf>, String> {
        let mut paths = Vec::new();
        for item in StateItem::all(&runtime.profile.state) {
            let live = match item {
                StateItem::File(file) => runtime.spec_path(&file.live)?,
                StateItem::Dir(dir) => runtime.spec_path(&dir.live)?,
                StateItem::Value(_) => continue,
            };
            paths.push(staging_path(&live));
        }
        if let Some(earlier) = self.read_journal(app)?.filter(|earlier| earlier.done) {
            paths.extend(earlier.staging);
            paths.extend(
                earlier
                    .steps
                    .iter()
                    .filter_map(Undo::backup)
                    .map(PathBuf::from),
            );
        }
        Ok(paths)
    }

    /// Ends a restore. One that failed is undone.
    pub(super) fn close_restore(
        &self,
        app: &dyn AppContext,
        journal: RestoreJournal,
        applied: Result<(), String>,
    ) -> Result<(), String> {
        let failures = self.settle(app, journal);
        applied.map_err(|mut message| {
            for failure in failures {
                message.push_str("; could not undo: ");
                message.push_str(&failure);
            }
            message
        })
    }

    /// Takes a restore to its end: undone unless it is done, then the copies
    /// deleted. What could not be undone or deleted yet stays in the journal,
    /// for the next pass to try again. Only an undo that fails is a failure.
    fn settle(&self, app: &dyn AppContext, mut journal: RestoreJournal) -> Vec<String> {
        let mut failures = Vec::new();
        if !journal.done {
            failures = roll_back(&mut journal.steps);
            if failures.is_empty() {
                failures.extend(
                    self.record_live_account(app, journal.outgoing.as_deref())
                        .err(),
                );
            }
            journal.done = failures.is_empty();
        }
        if journal.done {
            journal.steps.retain(|step| step.forget_backup().is_err());
        }
        journal.staging.retain(|path| remove(path).is_err());

        let over = journal.done && journal.steps.is_empty() && journal.staging.is_empty();
        let kept = if over {
            self.journal_path(app).and_then(|path| remove(&path))
        } else {
            self.write_journal(app, &journal)
        };
        if let Err(error) = kept {
            log_platform_error(
                app,
                &format!("{}.restore_journal", self.id()),
                "Could not update the restore journal",
                error,
            );
        }
        failures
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
        self.quit_and_wait(closed)?;
        self.undo_interrupted_restore(app)
    }

    /// The restore the last journal tells of. The descriptor may have changed
    /// since: nothing outside its roots is touched, whatever the file says.
    fn read_journal(&self, app: &dyn AppContext) -> Result<Option<RestoreJournal>, String> {
        let path = self.journal_path(app)?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
        };
        let mut journal: RestoreJournal = match serde_json::from_slice(&bytes) {
            Ok(journal) => journal,
            Err(error) => {
                // The copies it named stay where they are.
                log_platform_error(
                    app,
                    &format!("{}.restore_journal", self.id()),
                    "Dropped an unreadable restore journal",
                    error.to_string(),
                );
                remove(&path)?;
                return Ok(None);
            }
        };
        let runtime = self.runtime(app)?;
        let allowed = |path: &Path| runtime.sandbox.ensure_allowed(path).is_ok();
        journal.steps.retain(|step| step.live().is_none_or(allowed));
        journal.staging.retain(|path| allowed(path));
        Ok(Some(journal))
    }

    /// Puts back what a restore cut halfway had moved aside, or deletes it when
    /// every step had gone through.
    pub(super) fn undo_interrupted_restore(&self, app: &dyn AppContext) -> Result<(), String> {
        let Some(mut journal) = self.read_journal(app)? else {
            return Ok(());
        };
        // Forgotten since: naming it would bring it back.
        let listed = config_bridge::accounts(app, self.id());
        journal.outgoing = journal.outgoing.filter(|id| {
            self.profile()
                .is_ok_and(|p| p.identity.current == CurrentSource::Identity)
                || listed
                    .iter()
                    .any(|account| self.normalise_id(&account.account_id) == *id)
        });
        let detail = format!(
            "target={}; done={}",
            redact_id(&journal.account),
            journal.done
        );
        let failures = self.settle(app, journal);
        if !failures.is_empty() {
            return Err(format!(
                "Could not undo an interrupted switch: {}",
                failures.join("; ")
            ));
        }
        log_platform_info(
            app,
            &format!("{}.restore_journal", self.id()),
            "Settled a restore that had been interrupted",
            detail,
        );
        Ok(())
    }

    /// Says whose session is live, `None` when nobody can tell, for the
    /// platforms that have to be told: the config for one tracked there, the
    /// recorded switch for one whose log only names it later.
    pub(super) fn record_live_account(
        &self,
        app: &dyn AppContext,
        account: Option<&str>,
    ) -> Result<(), String> {
        let account = account.unwrap_or_default();
        if self.profile()?.identity.current == CurrentSource::Config {
            config_bridge::set_current_account(app, self.id(), account)?;
        }
        self.record_switch(app, account)
    }

    /// The startup pass. A running launcher holds the files, so its restore
    /// waits for the next operation, which closes it.
    pub(crate) fn settle_at_startup(&self, app: &dyn AppContext) -> Result<(), String> {
        let snapshots = crate::storage::platform_snapshots_dir(app, self.id())?;
        remove(&snapshots.join(IDENTITY_SCRATCH_DIR))?;
        snapshot_crypto::settle_interrupted_captures(&snapshots)?;
        // 2.0.3 swapped every item of a capture on its own.
        for account in fs::read_dir(&snapshots).into_iter().flatten().flatten() {
            snapshot_crypto::settle_interrupted_captures(&account.path())?;
        }
        if !self.journal_path(app)?.exists() || self.is_running() {
            return Ok(());
        }
        self.undo_interrupted_restore(app)
    }
}
