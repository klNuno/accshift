//! What a restore leaves on disk so that one cut halfway can be undone.

use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;

/// One restore in progress, or the clearing before an add, for the account `""`.
/// The file exists from before the first write until the live state is whole, its
/// account recorded and every copy deleted, whichever way it ended.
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
    /// Every live item, to tell whether someone used the launcher since.
    pub(super) places: Vec<Place>,
    /// The live state may mix two accounts, on a platform where nothing else
    /// remembers it: nobody is named, and no capture of it replaces another or
    /// lists an account. Lasts until a session is put in place or captured.
    pub(super) in_doubt: bool,
}

/// One live item with all that the restore may leave there. Anything else was
/// written by the launcher.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Place {
    Path {
        live: PathBuf,
        known: Vec<Option<Print>>,
    },
    /// The values as a snapshot holds them, encrypted: one may be a credential.
    Value {
        item: RegistryItem,
        known: Vec<Option<Vec<u8>>>,
    },
    /// The secrets, encrypted.
    Credential {
        target: String,
        known: Vec<Option<Vec<u8>>>,
    },
}

impl Place {
    pub(super) fn of(item: StateItem<'_>, runtime: &Runtime<'_>) -> Result<Self, String> {
        let path = |live| Place::Path {
            live,
            known: Vec::new(),
        };
        let mut place = match item {
            StateItem::File(file) => path(runtime.spec_path(&file.live)?),
            StateItem::Members(item) => path(runtime.spec_path(&item.live)?),
            StateItem::Dir(dir) => path(runtime.spec_path(&dir.live)?),
            StateItem::Value(item) => Place::Value {
                item: item.clone(),
                known: Vec::new(),
            },
            StateItem::Credential(item) => Place::Credential {
                target: item.target.clone(),
                known: Vec::new(),
            },
        };
        place.know_now()?;
        Ok(place)
    }

    /// Accepts what is there now.
    fn know_now(&mut self) -> Result<(), String> {
        match self {
            Place::Path { live, known } => known.push(print_of(live)),
            Place::Value { item, known } => known.push(seal(saved_value(item))?),
            Place::Credential { target, known } => {
                known.push(seal(cred::read(target)?.map(|found| found.blob))?)
            }
        }
        Ok(())
    }

    /// Accepts what `step` puts there, once it is staged.
    pub(super) fn know_after(&mut self, step: &RestoreStep) -> Result<(), String> {
        match (self, step) {
            (
                Place::Path { live, known },
                RestoreStep::File {
                    staging, live: to, ..
                }
                | RestoreStep::Dir { staging, live: to },
            ) if live == to => known.push(print_of(staging)),
            (
                Place::Path { live, known },
                RestoreStep::RemoveFile { live: to } | RestoreStep::RemoveDir { live: to },
            ) if live == to => known.push(None),
            (Place::Value { item, known }, RestoreStep::Value { item: to, data })
                if same_value(item, to) =>
            {
                known.push(seal(Some(data.to_bytes()).filter(|data| !data.is_empty()))?)
            }
            (Place::Value { item, known }, RestoreStep::RemoveValue { item: to })
                if same_value(item, to) =>
            {
                known.push(None)
            }
            (
                Place::Credential { target, known },
                RestoreStep::Credential {
                    target: to,
                    credential,
                },
            ) if target == to => known.push(seal(Some(credential.blob.clone()))?),
            (Place::Credential { target, known }, RestoreStep::RemoveCredential { target: to })
                if target == to =>
            {
                known.push(None)
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether `step` writes there. An add may clear a folder piece by piece.
    fn is_of(&self, step: &Undo) -> bool {
        match self {
            Place::Path { live, .. } => step.live().is_some_and(|to| to.starts_with(live)),
            Place::Value { .. } | Place::Credential { .. } => step.live().is_none(),
        }
    }

    /// Whether anyone but the restore wrote there. An item caught between its
    /// two renames is missing while its copy waits.
    fn touched(&self, steps: &[Undo]) -> bool {
        match self {
            Place::Path { live, known } => {
                let now = print_of(live);
                let moving = now.is_none()
                    && steps.iter().any(|step| {
                        step.live() == Some(live) && step.backup().is_some_and(Path::exists)
                    });
                !moving && !known.contains(&now)
            }
            Place::Value { item, known } => !is_known(known, saved_value(item).as_deref()),
            Place::Credential { target, known } => !cred::read(target)
                .is_ok_and(|now| is_known(known, now.as_ref().map(|found| found.blob.as_slice()))),
        }
    }
}

fn is_known(known: &[Option<Vec<u8>>], now: Option<&[u8]>) -> bool {
    known.iter().any(|sealed| match (sealed, now) {
        (Some(sealed), Some(now)) => {
            crate::secrets::decrypt_bytes(sealed).is_ok_and(|bytes| bytes == now)
        }
        (None, None) => true,
        _ => false,
    })
}

fn saved_value(item: &RegistryItem) -> Option<Vec<u8>> {
    reg::SavedValue::read(item.root, &item.key, &item.value).map(|value| value.to_bytes())
}

fn same_value(one: &RegistryItem, other: &RegistryItem) -> bool {
    one.root == other.root && one.key == other.key && one.value == other.value
}

fn seal(data: Option<impl AsRef<[u8]>>) -> Result<Option<Vec<u8>>, String> {
    data.map(|data| crate::secrets::encrypt_bytes(data.as_ref()))
        .transpose()
        .map_err(|e| e.to_string())
}

impl RestoreJournal {
    pub(super) fn new(
        platform: &str,
        account: &str,
        outgoing: Option<String>,
        in_doubt: bool,
        staging: Vec<PathBuf>,
        places: Vec<Place>,
    ) -> Self {
        Self {
            platform: platform.to_string(),
            account: account.to_string(),
            outgoing,
            done: false,
            staging,
            steps: Vec::new(),
            places,
            in_doubt,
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
        let path = self.journal_path(app)?;
        if journal.done && !journal.in_doubt {
            // Half written, it is dropped, and nothing was left to undo.
            crate::storage::write_bytes_atomic(&path, &bytes)
        } else {
            // Half written, the undo it asks for would be lost, or the doubt.
            crate::storage::write_bytes_replacing(&path, &bytes)
        }
    }

    /// Marks the journal done, once the disk says so too: an older one still
    /// asking for an undo would be believed.
    pub(super) fn mark_done(
        &self,
        app: &dyn AppContext,
        journal: &mut RestoreJournal,
    ) -> Result<(), String> {
        journal.done = true;
        let written = self.write_journal(app, journal);
        journal.done = written.is_ok();
        written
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
                StateItem::Members(item) => runtime.spec_path(&item.live)?,
                StateItem::Dir(dir) => runtime.spec_path(&dir.live)?,
                StateItem::Value(_) | StateItem::Credential(_) => continue,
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
        let failures = self.settle(app, journal, false);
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
    ///
    /// After a cut, someone may have used the launcher before this runs. The
    /// live state is then theirs, whole or not, and an undo would put half of
    /// an older session beside it. It stays as it is and nobody is named: both
    /// accounts of the switch have a good capture.
    fn settle(
        &self,
        app: &dyn AppContext,
        mut journal: RestoreJournal,
        after_a_cut: bool,
    ) -> Vec<String> {
        let mut failures = Vec::new();
        if !journal.done {
            let used = after_a_cut
                && journal
                    .places
                    .iter()
                    .any(|place| place.touched(&journal.steps));
            if used {
                journal.in_doubt = self.writes_doubt_down();
                // Only accshift writes in the account folders: a swap of two
                // captures is undone, or one cut halfway would lose both.
                let (live, mut swaps) = std::mem::take(&mut journal.steps)
                    .into_iter()
                    .partition(|step| journal.places.iter().any(|place| place.is_of(step)));
                journal.steps = live;
                failures = roll_back(&mut swaps, &mut journal.staging);
                journal.steps.append(&mut swaps);
            } else {
                failures = roll_back(&mut journal.steps, &mut journal.staging);
                if !failures.is_empty() {
                    // An undo that stopped halfway is no one else's doing.
                    failures.extend(
                        journal
                            .places
                            .iter_mut()
                            .filter_map(|place| place.know_now().err()),
                    );
                }
            }
            if failures.is_empty() {
                let owner = journal.outgoing.as_deref().filter(|_| !used);
                failures.extend(self.record_live_account(app, owner).err());
            }
            if failures.is_empty() {
                if let Err(error) = self.mark_done(app, &mut journal) {
                    if used {
                        // Nothing else keeps the doubt.
                        failures.push(error);
                    }
                }
            }
        }
        if journal.done {
            journal.steps.retain(|step| step.forget_backup().is_err());
            journal.places.clear();
        }
        journal.staging.retain(|path| remove(path).is_err());

        let over = journal.done
            && !journal.in_doubt
            && journal.steps.is_empty()
            && journal.staging.is_empty();
        let kept = if over {
            self.journal_path(app)
                .and_then(|path| remove(&path))
                .or_else(|_| self.write_journal(app, &journal))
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
        self.quit_and_wait(app, closed)?;
        self.undo_interrupted_restore(app)
    }

    /// The restore the last journal tells of. The descriptor may have changed
    /// since: nothing outside its roots and the account folders is touched,
    /// whatever the file says. The launcher may have been replaced too: both
    /// generations have their roots, when the one that is not installed still
    /// has folders here.
    pub(super) fn read_journal(
        &self,
        app: &dyn AppContext,
    ) -> Result<Option<RestoreJournal>, String> {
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
        let snapshots = crate::storage::platform_snapshots_dir(app, self.id())?;
        let sandboxes = self
            .generations()
            .filter_map(|profile| Sandbox::new(&profile.roots, &runtime.resolver).ok())
            .collect::<Vec<_>>();
        let allowed = |path: &Path| {
            path.parent() == Some(snapshots.as_path())
                || sandboxes
                    .iter()
                    .any(|sandbox| sandbox.ensure_allowed(path).is_ok())
        };
        journal.steps.retain(|step| match step {
            Undo::File { live, .. } | Undo::Dir { live, .. } => {
                allowed(live) && step.backup_is_ours()
            }
            Undo::Value { item, .. } => self
                .generations()
                .any(|profile| profile.roots.cover_key(item.root, &item.key)),
            Undo::Credential { target, .. } => self
                .generations()
                .any(|profile| profile.roots.credentials.contains(target)),
        });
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
        let failures = self.settle(app, journal, true);
        if !failures.is_empty() {
            return Err(format!(
                "Could not undo an interrupted switch or add: {}",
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

    /// Whether only the journal can say that the live state is in doubt. The
    /// launcher's own id is read as it is. Without any id, a record that names
    /// nobody is also what a cancelled add leaves, before a sign-in to keep.
    /// For a launcher that names a session late, the record is enough: nobody
    /// has it, and it is not replaced, until the next start names it.
    fn writes_doubt_down(&self) -> bool {
        self.profile().is_ok_and(|profile| {
            let identity = &profile.identity;
            matches!(identity.source, IdentitySource::Synthetic)
                || identity.current == CurrentSource::Identity
                    && !matches!(identity.source, IdentitySource::LogTail { .. })
                    && late_session(&identity.source).is_none()
        })
    }

    /// Whether the launcher's id is not to be believed: a restore has not come
    /// to its end, or it left a doubt. A journal that cannot be read right now
    /// may say so.
    pub(super) fn live_in_doubt(&self, app: &dyn AppContext) -> bool {
        if !self.writes_doubt_down() {
            return false;
        }
        match self.journal_path(app).map(fs::read) {
            Ok(Ok(bytes)) => serde_json::from_slice::<RestoreJournal>(&bytes)
                // With no place, it only swaps what is stored.
                .map_or(true, |journal| {
                    journal.in_doubt || !journal.done && !journal.places.is_empty()
                }),
            Ok(Err(e)) => e.kind() != std::io::ErrorKind::NotFound,
            Err(_) => false,
        }
    }

    /// The live session is known again: another one is in place, or it was
    /// captured whole under the id it names.
    pub(super) fn end_doubt(&self, app: &dyn AppContext) {
        let journal = self.read_journal(app).ok().flatten();
        if let Some(mut journal) = journal.filter(|journal| journal.done && journal.in_doubt) {
            journal.in_doubt = false;
            self.settle(app, journal, false);
        }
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
    /// waits for the next operation, which closes it. A swap of two captures
    /// touches none of them, and the account has no capture until it is undone.
    pub(crate) fn settle_at_startup(&self, app: &dyn AppContext) -> Result<(), String> {
        let snapshots = crate::storage::platform_snapshots_dir(app, self.id())?;
        let scratch = snapshots.join(IDENTITY_SCRATCH_DIR);
        free_dir_secrets(&scratch);
        remove(&scratch)?;
        snapshot_crypto::settle_interrupted_captures(&snapshots)?;
        // 2.0.3 swapped every item of a capture on its own.
        for account in fs::read_dir(&snapshots).into_iter().flatten().flatten() {
            snapshot_crypto::settle_interrupted_captures(&account.path())?;
        }
        let swap_only = |journal: RestoreJournal| !journal.done && journal.places.is_empty();
        if !self.journal_path(app)?.exists()
            || self.is_running(app) && !self.read_journal(app)?.is_some_and(swap_only)
        {
            return Ok(());
        }
        self.undo_interrupted_restore(app)
    }
}
