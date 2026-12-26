//! Per-account snapshots: capture, restore staging and markers.

use super::clearing::stage_clear_dir;
use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;
use crate::platforms::descriptor::schema::{
    CredentialItem, DirItem, FileItem, JsonMembersItem, State,
};

/// Where a test cuts a restore that has decrypted everything and has not said
/// so in its journal yet.
pub(super) const DECRYPTED: usize = usize::MAX;

impl DescriptorService {
    /// Copies the live session into the account's snapshot, all of it or none:
    /// a capture that fails leaves the previous one whole, and nothing at all
    /// when the account had none.
    ///
    /// Without an id to read, the session may be someone else's: the player
    /// can sign in to another account in the launcher. The capture it replaces
    /// is then kept as the account's previous one, unless the session is the
    /// same.
    pub(super) fn save_snapshot_in(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
    ) -> Result<(), String> {
        self.capture(app, runtime, account_id, true)
    }

    /// [`Self::save_snapshot_in`] just before the previous capture comes back: it
    /// stays the previous one.
    pub(super) fn refresh_snapshot(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
    ) -> Result<(), String> {
        self.capture(app, runtime, account_id, false)
    }

    fn capture(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
        replaces_previous: bool,
    ) -> Result<(), String> {
        self.renaming(app, runtime, account_id, || {
            self.replace_capture(app, runtime, account_id, replaces_previous)
        })
    }

    fn replace_capture(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
        replaces_previous: bool,
    ) -> Result<(), String> {
        runtime.check_json_files()?;
        let cache_dir = self.snapshot_root(app, account_id)?;
        snapshot_crypto::replace_dir_with(&cache_dir, |staged| {
            fs::create_dir_all(staged)
                .map_err(|e| format!("Could not create auth cache dir: {e}"))?;
            for item in StateItem::all(&runtime.profile.state) {
                let dest = staged.join(item.snapshot());
                if !capture_item(runtime, item, &dest)?
                    && !item.clear_snapshot_when_source_missing()
                {
                    // The launcher has not written this one yet. Dropping the
                    // earlier copy would restore as a signed-out session.
                    snapshot_crypto::duplicate_snapshot(&cache_dir.join(item.snapshot()), &dest)?;
                }
            }
            // The player may go back to the other generation of the launcher.
            for name in self.other_generation(runtime.profile) {
                snapshot_crypto::duplicate_snapshot(&cache_dir.join(name), &staged.join(name))?;
            }
            if !keeps_previous(runtime.profile) {
                return Ok(());
            }
            let kept = staged.join(PREVIOUS_CAPTURE_DIR);
            let state = &runtime.profile.state;
            let changed = || {
                session_items(state).iter().any(|item| {
                    let name = item.snapshot();
                    !snapshot_crypto::same_content(&cache_dir.join(name), &staged.join(name))
                })
            };
            // A signed-out launcher has no session to put in exchange for one
            // that is already kept, and what it left behind takes no one's
            // place either.
            let replaceable = || {
                let kept = session_size(state, &cache_dir.join(PREVIOUS_CAPTURE_DIR));
                session_size(state, staged) >= kept && session_size(state, &cache_dir) >= kept
            };
            if replaces_previous && holds_session(state, &cache_dir) && changed() && replaceable() {
                for item in StateItem::all(&runtime.profile.state) {
                    let name = item.snapshot();
                    snapshot_crypto::duplicate_snapshot(&cache_dir.join(name), &kept.join(name))?;
                }
                return Ok(());
            }
            snapshot_crypto::duplicate_snapshot(&cache_dir.join(PREVIOUS_CAPTURE_DIR), &kept)
        })?;
        if !self.declares_snapshot_marker() || self.markers_have_content(&cache_dir) {
            self.end_doubt(app);
        }
        Ok(())
    }

    /// [`Self::save_snapshot_in`] for the tests, which hold no runtime.
    #[cfg(test)]
    pub(super) fn save_snapshot(
        &self,
        app: &dyn AppContext,
        account_id: &str,
    ) -> Result<(), String> {
        self.save_snapshot_in(app, &self.runtime(app)?, account_id)
    }

    /// The snapshot names of the launcher's other generation.
    fn other_generation<'a>(&'a self, profile: &'a OsProfile) -> impl Iterator<Item = &'a str> {
        self.generations()
            .filter(move |other| !std::ptr::eq(*other, profile))
            .flat_map(|other| other.state.snapshot_names())
    }

    /// Whether the account still has the session its latest capture replaced.
    pub(super) fn has_previous_in(&self, snapshots: Option<&Path>, account_id: &str) -> bool {
        self.profile().is_ok_and(|profile| {
            keeps_previous(profile)
                && snapshots.is_some_and(|dir| {
                    let previous = dir.join(account_id).join(PREVIOUS_CAPTURE_DIR);
                    holds_session(&profile.state, &previous)
                })
        })
    }

    /// The account's folder, or an error when it holds no previous capture.
    pub(super) fn require_previous(
        &self,
        app: &dyn AppContext,
        account_id: &str,
    ) -> Result<PathBuf, String> {
        let snapshots = crate::storage::platform_snapshots_dir(app, self.id())?;
        if self.has_previous_in(Some(&snapshots), account_id) {
            return Ok(snapshots.join(account_id));
        }
        Err(format!(
            "No previous session is kept for account {account_id}."
        ))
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
    /// memory. Only then is the live state swapped, and a failed step undoes
    /// the ones before it. How to undo them is on disk before the first one,
    /// for a process that dies halfway: see [`Self::undo_interrupted_restore`].
    ///
    /// An item the snapshot does not hold is one the capture dropped because
    /// the account had none. When the descriptor clears it at capture, the
    /// live one belongs to the outgoing account and is removed.
    pub(super) fn restore_snapshot_in(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
    ) -> Result<(), String> {
        let cache_dir = self.require_snapshot(app, runtime, account_id)?;
        self.run_restore(app, runtime, account_id, Live::Of(&cache_dir), None)
    }

    /// [`Self::restore_snapshot_in`] for the tests, which hold no runtime.
    #[cfg(test)]
    pub(super) fn restore_snapshot(
        &self,
        app: &dyn AppContext,
        account_id: &str,
    ) -> Result<(), String> {
        self.restore_snapshot_in(app, &self.runtime(app)?, account_id)
    }

    /// Makes the account's previous capture its latest one, and the other way
    /// round. When the account is the one signed in, that capture also takes
    /// the place of the live session, in the same restore: both happen or
    /// neither does.
    pub(super) fn restore_previous_in(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
        signed_in: bool,
    ) -> Result<(), String> {
        let cache_dir = self.require_previous(app, account_id)?;
        let previous = cache_dir.join(PREVIOUS_CAPTURE_DIR);
        let live = if signed_in {
            Live::Of(&previous)
        } else {
            Live::Untouched
        };
        self.renaming(app, runtime, account_id, || {
            self.run_restore(app, runtime, account_id, live, Some(&cache_dir))
        })
    }

    /// Puts `live` in place of the live session, and swaps the two captures of
    /// the account folder `swapped`.
    fn run_restore(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
        live: Live<'_>,
        swapped: Option<&Path>,
    ) -> Result<(), String> {
        runtime.check_json_files()?;
        let mut staging = self.staging_paths(app, runtime)?;
        staging.extend(swapped.map(staging_path));
        // A swap alone leaves the live session to the launcher, which may run.
        let places = match live {
            Live::Of(_) | Live::Nobody => StateItem::all(&runtime.profile.state)
                .map(|item| Place::of(item, runtime))
                .collect::<Result<_, _>>()?,
            Live::Untouched => Vec::new(),
        };
        let mut journal = RestoreJournal::new(
            &self.descriptor.id,
            account_id,
            self.capture_target(app, runtime),
            self.live_in_doubt(app),
            staging,
            places,
        );
        self.write_journal(app, &journal)?;
        let applied = self.apply_restore(app, runtime, account_id, live, swapped, &mut journal);
        self.close_restore(app, journal, applied)
    }

    /// Both phases. `journal` always says how to take back what was done.
    fn apply_restore(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
        live: Live<'_>,
        swapped: Option<&Path>,
        journal: &mut RestoreJournal,
    ) -> Result<(), String> {
        let mut steps = Vec::new();
        match live {
            Live::Of(source) => {
                if runtime.profile.identity.current == CurrentSource::Config {
                    // From here the live state may be a mix of two accounts,
                    // which must not be captured into either.
                    config_bridge::set_current_account(app, &self.descriptor.id, "")?;
                }
                self.stage_restore(runtime, source, &mut steps)?;
            }
            Live::Nobody => {
                self.record_live_account(app, None)?;
                self.stage_clear(runtime, &mut steps)?;
            }
            Live::Untouched => {}
        }
        if let Some(cache_dir) = swapped {
            steps.push(stage_swap(cache_dir)?);
        }
        self.reach_restore_step(DECRYPTED);
        journal.steps = steps.iter().map(Undo::of).collect::<Result<_, _>>()?;
        for place in &mut journal.places {
            steps.iter().try_for_each(|step| place.know_after(step))?;
        }
        self.write_journal(app, journal)?;
        for (index, (step, undo)) in steps.iter().zip(&journal.steps).enumerate() {
            self.reach_restore_step(index);
            apply_restore_step(step, undo)?;
        }
        self.reach_restore_step(steps.len());
        if matches!(live, Live::Of(_)) {
            self.record_live_account(app, Some(account_id))?;
        }
        self.reach_restore_step(steps.len() + 1);
        // Swapping what is stored says nothing of the live session.
        let in_doubt = journal.in_doubt;
        journal.in_doubt &= matches!(live, Live::Untouched);
        self.mark_done(app, journal)
            .inspect_err(|_| journal.in_doubt = in_doubt)?;
        self.reach_restore_step(steps.len() + 2);
        Ok(())
    }

    /// Where a test cuts the power.
    fn reach_restore_step(&self, _step: usize) {
        #[cfg(test)]
        {
            if let Some(hook) = self.probes.at_restore_step.lock().unwrap().as_ref() {
                hook(_step);
            }
            let cut_at = *self.probes.power_cut_at.lock().unwrap();
            assert_ne!(cut_at, Some(_step), "power cut");
        }
    }

    /// The first phase of a restore: decrypts everything, touches nothing
    /// live.
    pub(super) fn stage_restore(
        &self,
        runtime: &Runtime<'_>,
        cache_dir: &Path,
        steps: &mut Vec<RestoreStep>,
    ) -> Result<(), String> {
        for item in StateItem::all(&runtime.profile.state) {
            let source = cache_dir.join(item.snapshot());
            match item {
                StateItem::Credential(credential) => stage_credential(credential, &source, steps)?,
                StateItem::File(file) => {
                    stage_file(file, source, runtime.spec_path(&file.live)?, steps)?
                }
                StateItem::Members(item) => {
                    stage_members(item, &source, runtime.spec_path(&item.live)?, steps)?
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
    #[cfg(test)]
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

    /// Clears the live session so a fresh sign-in starts from the login screen,
    /// all of it or nothing: the setup would take what is left for the account
    /// being added, and part of a session is of no use to the one that had it.
    /// It runs as a restore does, so an item that cannot go, or a cut halfway,
    /// puts the others back. Only the setup path calls this; a switch restores
    /// over the live state instead.
    pub(super) fn clear_live_state(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
    ) -> Result<(), String> {
        let state = &runtime.profile.state;
        // Before the session goes: a list whose first path is gone answers with
        // the next one, which no capture holds.
        let around_caches = state
            .directories
            .iter()
            .filter(|dir| dir.clear_on_setup && !dir.ignored_names.is_empty())
            .map(|dir| runtime.spec_path(&dir.live))
            .collect::<Result<Vec<_>, _>>()?;
        self.run_restore(app, runtime, "", Live::Nobody, None)?;
        let caches = state
            .caches
            .iter()
            .filter_map(|cache| runtime.path(cache).ok());
        for path in around_caches.into_iter().chain(caches) {
            let _ = fs::remove_dir_all(&path);
        }
        Ok(())
    }

    /// What an add takes out of the live state.
    fn stage_clear(
        &self,
        runtime: &Runtime<'_>,
        steps: &mut Vec<RestoreStep>,
    ) -> Result<(), String> {
        for item in StateItem::all(&runtime.profile.state).filter(|item| item.clear_on_setup()) {
            match item {
                StateItem::Credential(item) => steps.push(RestoreStep::RemoveCredential {
                    target: item.target.clone(),
                }),
                StateItem::File(file) => steps.push(RestoreStep::RemoveFile {
                    live: runtime.spec_path(&file.live)?,
                }),
                StateItem::Members(item) => {
                    let live = runtime.spec_path(&item.live)?;
                    put_members(item, members::EMPTY, live, steps)?
                }
                StateItem::Value(item) => {
                    steps.push(RestoreStep::RemoveValue { item: item.clone() })
                }
                StateItem::Dir(dir) => stage_clear_dir(runtime.spec_path(&dir.live)?, dir, steps)?,
            }
        }
        Ok(())
    }

    /// Frees the keyring entries of every capture of the account, whichever
    /// launcher they come from, then removes them: the latest, the previous
    /// one, and the copies an operation cut halfway left beside its folder.
    pub(super) fn delete_snapshot(&self, app: &dyn AppContext, account_id: &str) {
        let Ok(cache_dir) = self.snapshot_root(app, account_id) else {
            return;
        };
        let copy_prefix = format!("{account_id}.accshift-");
        let copies = cache_dir
            .parent()
            .and_then(|snapshots| fs::read_dir(snapshots).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&copy_prefix)
            })
            .map(|entry| entry.path());
        for dir in copies.chain([cache_dir.clone()]) {
            free_dir_secrets(&dir);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// Records usage of the signed-in account and refreshes its snapshot
    /// before the live session is replaced. An account the launcher names and
    /// nobody tracks is added on the way.
    ///
    /// Returns `Err` when an account IS signed in but could not be captured,
    /// so the caller aborts before killing the launcher: proceeding would
    /// strand that account signed out with no backup.
    pub(super) fn capture_current_account(&self, app: &dyn AppContext) -> Result<(), String> {
        // One view for all of it: the account named and the session stored
        // come from the same generation of the launcher.
        let Ok(runtime) = self.runtime(app) else {
            return self.refuse_unnamed_session(app);
        };
        if !self.capture_worth_running(&runtime) {
            // Nothing live to capture: keeping the snapshot taken while the
            // account was signed in beats replacing it with an empty one.
            return Ok(());
        }
        let Some(target) = self.capture_target(app, &runtime) else {
            return self.refuse_unnamed_session(app);
        };
        // Identity sources still name a forgotten account. Touching it would
        // put the row back and lift the block, then the snapshot write would
        // store the session the user just asked to drop.
        let cfg = config::load_config(app);
        if self.blocked_ids(&cfg).contains(&target) {
            return Ok(());
        }
        self.save_snapshot_in(app, &runtime, &target)?;
        let tracked = config_bridge::accounts_in(&cfg, &self.descriptor.id)
            .iter()
            .any(|account| self.normalise_id(&account.account_id) == target);
        if !tracked && self.declares_snapshot_marker() && !self.snapshot_has_content(app, &target) {
            // No session was there to keep: a row would restore nothing.
            self.delete_snapshot(app, &target);
            return Ok(());
        }
        let touched =
            config_bridge::touch_account(app, &self.descriptor.id, &target, now_unix_ms());
        if !tracked {
            // Nothing would lead back to the capture without a row.
            touched?;
        }
        let named = config_bridge::accounts_in(&cfg, &self.descriptor.id)
            .iter()
            .filter(|account| self.normalise_id(&account.account_id) == target)
            .any(|account| self.is_named(&target, &account.label));
        if !named {
            let found = self
                .read_identity_detail(&runtime)
                .filter(|found| found.id == target);
            self.seed_label(
                app,
                &runtime,
                &found.unwrap_or_else(|| bare_identity(target)),
            );
        }
        Ok(())
    }

    /// Stops on a session that is there and does not say whose it is: whatever
    /// comes next would replace it with no copy kept.
    fn refuse_unnamed_session(&self, app: &dyn AppContext) -> Result<(), String> {
        let profile = self.profile()?;
        let named_by_session = session_names_itself(&profile.identity.source)
            && profile.identity.current == CurrentSource::Identity;
        // Without a gate on the capture, nothing says there is a session.
        if !named_by_session || profile.state.capture_when.is_empty() || self.live_in_doubt(app) {
            return Ok(());
        }
        Err(self.unnamed_session_error())
    }

    pub(super) fn unnamed_session_error(&self) -> String {
        let end = self.profile().map_or(UNNAMED_SESSION, |profile| {
            unnamed_end(&profile.identity.source)
        });
        format!("{}{end}", self.descriptor.name)
    }

    /// Whether the launcher holds a session, as [`session_items`] tells one, and
    /// something `by` would take from it is in no listed account's capture.
    /// What an add that failed left of a session is in one.
    pub(super) fn holds_uncopied_session(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        by: ReplacedBy,
    ) -> Result<bool, String> {
        Ok(self.capture_worth_running(runtime) && self.shows_uncopied_session(app, runtime, by)?)
    }

    /// The same, of what `captureWhen` may not take for a session.
    pub(super) fn shows_uncopied_session(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        by: ReplacedBy,
    ) -> Result<bool, String> {
        let state = &runtime.profile.state;
        let scratch = self.snapshot_root(app, IDENTITY_SCRATCH_DIR)?;
        let discard = || {
            free_dir_secrets(&scratch);
            let _ = fs::remove_dir_all(&scratch);
        };
        discard();
        let take =
            |item: StateItem<'_>| capture_item(runtime, item, &scratch.join(item.snapshot()));
        let uncopied = || {
            fs::create_dir_all(&scratch)
                .map_err(|e| format!("Could not create auth cache dir: {e}"))?;
            for item in session_items(state) {
                take(item)?;
            }
            if !holds_session(state, &scratch) {
                return Ok(false);
            }
            let captures: Vec<PathBuf> = config_bridge::accounts(app, &self.descriptor.id)
                .iter()
                .map(|account| self.normalise_id(&account.account_id))
                .filter(|id| self.id_is_valid(id))
                .map(|id| self.snapshot_root(app, &id))
                .collect::<Result<_, _>>()?;
            let session = session_items(state).into_iter();
            let rest = session.filter(|item| by == ReplacedBy::Switch && !item.clear_on_setup());
            let cleared = StateItem::all(state).filter(|item| item.clear_on_setup());
            for item in cleared.chain(rest) {
                let live = scratch.join(item.snapshot());
                let there = live.exists() || take(item)?;
                let copied = |capture: &PathBuf| {
                    snapshot_crypto::is_part_of(&live, &capture.join(item.snapshot()))
                };
                if there && !captures.iter().any(copied) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let result = uncopied();
        discard();
        result
    }

    /// Which account's snapshot the live session goes into, `None` to skip
    /// the capture.
    ///
    /// A platform tracked through the config only knows which account we
    /// last put in place. When the launcher can also say who is signed in and
    /// names someone else, the user switched inside the launcher: capturing
    /// under the marker would overwrite that account's snapshot with another
    /// account's session. The session goes to the account it belongs to,
    /// tracked or not: whatever comes next replaces it.
    pub(super) fn capture_target(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
    ) -> Option<String> {
        let cfg = config::load_config(app);
        let marker = self.current_from(runtime, &cfg);
        if !reads_untracked_sessions(runtime.profile) {
            // A switch cut halfway may leave a session nobody vouches for. The
            // launcher may still name it, which is enough for an account that
            // has no capture to lose.
            return marker.filter(|_| !self.live_in_doubt(app)).or_else(|| {
                self.read_identity_in(runtime)
                    .filter(|id| self.require_snapshot(app, runtime, id).is_err())
            });
        }
        let Some(live) = self.live_identity(runtime, &cfg) else {
            return marker;
        };
        if marker.as_ref() == Some(&live) {
            return marker;
        }
        let tracked = self.tracked_account(app, runtime, &cfg, &live);
        if tracked.is_some() && (marker.is_none() || marker == tracked) {
            // Nobody recorded: a restore that failed may have left a mix of
            // two accounts, which must not replace a good capture.
            return marker;
        }
        log_platform_info(
            app,
            &format!("{}.capture", self.descriptor.id),
            "Live session belongs to another account, captured there",
            format!(
                "marker={}; live={}; tracked={}",
                redact_id(marker.as_deref().unwrap_or_default()),
                redact_id(&live),
                tracked.is_some()
            ),
        );
        Some(tracked.unwrap_or(live))
    }

    /// Whether the descriptor's own gate on capturing is satisfied.
    pub(super) fn capture_worth_running(&self, runtime: &Runtime<'_>) -> bool {
        runtime
            .profile
            .state
            .capture_when
            .iter()
            .all(|condition| self.condition_holds(runtime, condition, ConditionInput::default()))
    }

    /// Whether `captureWhen` sees no session on a launcher whose account is named
    /// in a file, that file naming somebody or not. Either nobody is signed in,
    /// or the launcher keeps its session where the descriptor does not look, and
    /// what an add clears may still be part of it.
    pub(super) fn may_hold_an_unseen_session(&self, runtime: &Runtime<'_>) -> bool {
        runtime.profile.identity.source.session_file().is_some()
            && !self.capture_worth_running(runtime)
    }
}

/// The items that tell one session from another: the marked ones a setup
/// clears to reach the login screen. A marker it leaves alone, such as a
/// settings file, outlives a sign-out. A descriptor that declares none is
/// judged on its markers, or on everything it captures.
pub(super) fn session_items(state: &State) -> Vec<StateItem<'_>> {
    let mut items: Vec<_> = StateItem::all(state).collect();
    for proof in [StateItem::snapshot_marker, StateItem::clear_on_setup] {
        if items.iter().any(|item| proof(*item)) {
            items.retain(|item| proof(*item));
        }
    }
    items
}

/// Whether a capture holds a session.
fn holds_session(state: &State, capture: &Path) -> bool {
    session_size(state, capture) > 0
}

/// How many of the session's items a capture holds. A sign-out may leave some.
fn session_size(state: &State, capture: &Path) -> usize {
    session_items(state)
        .iter()
        .filter(|item| path_has_content(&capture.join(item.snapshot()), true))
        .count()
}

/// Builds an account's folder with its two captures the other way round, next
/// to the current one.
///
/// The files are copied as they are. On Linux and macOS both folders then
/// point at the same keyring entries, so whichever goes in the end goes
/// without freeing any.
fn stage_swap(cache_dir: &Path) -> Result<RestoreStep, String> {
    let staging = staging_path(cache_dir);
    remove(&staging)?;
    let copy = crate::fs_utils::copy_dir_recursive;
    copy(&cache_dir.join(PREVIOUS_CAPTURE_DIR), &staging, &[])?;
    copy(
        cache_dir,
        &staging.join(PREVIOUS_CAPTURE_DIR),
        &[PREVIOUS_CAPTURE_DIR],
    )?;
    // The originals go as soon as the swap is done, and nothing else holds
    // these two sessions: a power cut must not find the copies unwritten.
    snapshot_crypto::flush_files(&staging)?;
    Ok(RestoreStep::Dir {
        staging,
        live: cache_dir.to_path_buf(),
    })
}

/// Encrypts one live item into `dest`. `false` when the machine has none.
/// An empty session file or folder is none: encrypted, nothing would tell.
fn capture_item(runtime: &Runtime<'_>, item: StateItem<'_>, dest: &Path) -> Result<bool, String> {
    let empty = |live: &Path| item.snapshot_marker() && !path_has_content(live, true);
    match item {
        StateItem::Credential(item) => {
            let Some(found) = cred::read(&item.target)? else {
                return Ok(false);
            };
            snapshot_crypto::write_encrypted_bytes(dest, &found.to_bytes()?)?;
        }
        StateItem::File(file) => {
            let live = runtime.spec_path(&file.live)?;
            if !live.is_file() || empty(&live) {
                return Ok(false);
            }
            snapshot_crypto::encrypted_copy_file(&live, dest)?;
        }
        StateItem::Members(item) => {
            let live = runtime.spec_path(&item.live)?;
            let Some(text) = read_json_file(&live)? else {
                return Ok(false);
            };
            let picked =
                members::pick(&text, &item.members).map_err(|e| unusable_json(&live, &e))?;
            let says_nothing = |(_, value): &(String, &str)| {
                serde_json::from_str(value).is_ok_and(|value: Value| is_empty(&value))
            };
            if picked.is_empty() || item.snapshot_marker && picked.iter().all(says_nothing) {
                return Ok(false);
            }
            snapshot_crypto::write_encrypted_bytes(dest, members::object_of(&picked).as_bytes())?;
        }
        StateItem::Value(value) => {
            let Some(data) = reg::SavedValue::read(value.root, &value.key, &value.value) else {
                return Ok(false);
            };
            snapshot_crypto::write_encrypted_bytes(dest, &data.to_bytes())?;
        }
        StateItem::Dir(dir) => {
            let live = runtime.spec_path(&dir.live)?;
            if !live.is_dir() || empty(&live) {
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
    let result = read_decrypted_bytes(&source)
        .and_then(|bytes| crate::storage::write_bytes_in_place_of(&staging, &live, &bytes));
    steps.push(RestoreStep::File {
        staging,
        live,
        remove_live_first: item.remove_live_before_restore,
    });
    result
}

/// The text of a JSON file, `None` when there is no file.
pub(super) fn read_json_file(live: &Path) -> Result<Option<String>, String> {
    match fs::read(live) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| unusable_json(live, "it is not UTF-8 text")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Could not read {}: {e}", live.display())),
    }
}

pub(super) fn unusable_json(path: &Path, why: &str) -> String {
    format!("Could not use {}: {why}", path.display())
}

/// Stages the live file with the account's members in it. Members the account
/// does not hold are taken out when the capture would have dropped them.
fn stage_members(
    item: &JsonMembersItem,
    source: &Path,
    live: PathBuf,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    let held = if source.exists() {
        String::from_utf8(read_decrypted_bytes(source)?)
            .map_err(|_| unusable_json(source, "it is not UTF-8 text"))?
    } else if item.clear_snapshot_when_source_missing {
        members::EMPTY.to_string()
    } else {
        return Ok(());
    };
    put_members(item, &held, live, steps)
}

/// Writes the live file, with the members `held` in place of the item's, next to
/// the live one.
fn put_members(
    item: &JsonMembersItem,
    held: &str,
    live: PathBuf,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    // Another item of the same file may have its members in there already.
    let staging = staging_path(&live);
    let staged = steps
        .iter()
        .any(|step| matches!(step, RestoreStep::File { live: to, .. } if *to == live));
    let text = read_json_file(if staged { &staging } else { &live })?
        .unwrap_or_else(|| members::EMPTY.to_string());
    let whole = members::put(&text, &item.members, held).map_err(|e| unusable_json(&live, &e))?;
    if whole == text {
        return Ok(());
    }
    // Its text is in memory: a write that fails has nothing to back up.
    let _ = fs::remove_file(&staging);
    let written = crate::storage::write_bytes_in_place_of(&staging, &live, whole.as_bytes());
    if !staged {
        steps.push(RestoreStep::File {
            staging,
            live,
            remove_live_first: false,
        });
    }
    written
}

/// Decrypts a credential snapshot into memory.
fn stage_credential(
    item: &CredentialItem,
    source: &Path,
    steps: &mut Vec<RestoreStep>,
) -> Result<(), String> {
    let target = item.target.clone();
    if source.exists() {
        steps.push(RestoreStep::Credential {
            target,
            credential: Credential::from_bytes(&read_decrypted_bytes(source)?)?,
        });
    } else if item.clear_snapshot_when_source_missing {
        steps.push(RestoreStep::RemoveCredential { target });
    }
    Ok(())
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
    let data = reg::SavedValue::from_bytes(read_decrypted_bytes(source)?).ok_or_else(|| {
        format!(
            "Snapshot of {} is not a registry value",
            reg::display(item.root, &item.key, &item.value)
        )
    })?;
    steps.push(RestoreStep::Value {
        item: item.clone(),
        data,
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
