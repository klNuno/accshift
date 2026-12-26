//! Operations that change state: switch, setup, forget.

#[allow(unused_imports)]
use super::*;

impl DescriptorService {
    pub(super) fn switch(&self, app: &dyn AppContext, account_id: &str) -> Result<(), String> {
        let start = self.generation()?;
        self.switch_to(app, account_id, Capture::Latest, &start, false)
    }

    /// Brings back the session the account's latest capture replaced, and
    /// keeps the replaced one in its place: a second call undoes the first.
    pub(super) fn restore_previous(
        &self,
        app: &dyn AppContext,
        account_id: &str,
    ) -> Result<(), String> {
        let account_id = self.validate_account_id(account_id)?;
        let source = format!("{}.restore_previous_session", self.descriptor.id);
        let start = self.generation()?;
        // First: a switch cut halfway names nobody until it is undone.
        let mut closed = false;
        let settled = self.settle_before(app, &mut closed);
        if settled.is_ok() && self.current_account_id(app).as_ref() == Some(&account_id) {
            return self.switch_to(app, &account_id, Capture::Previous, &start, closed);
        }
        // Another account is signed in: only what is stored changes.
        let result = settled
            .and_then(|()| self.restore_previous_in(app, &self.runtime(app)?, &account_id, false));
        if closed {
            self.relaunch_after_failure(app, &start, &source);
        }
        let details = format!("target={}", redact_id(&account_id));
        match &result {
            Ok(()) => log_platform_info(app, &source, "Previous session restored", details),
            Err(error) => log_platform_error(
                app,
                &source,
                "Previous session not restored",
                format!("{details}; error={error}"),
            ),
        }
        result
    }

    fn switch_to(
        &self,
        app: &dyn AppContext,
        account_id: &str,
        capture: Capture,
        start: &Generation<'_>,
        mut closed: bool,
    ) -> Result<(), String> {
        let account_id = self.validate_account_id(account_id)?;
        let source = format!("{}.switch_account", self.descriptor.id);
        log_platform_info(
            app,
            &source,
            &format!("{} switch requested", self.descriptor.short_name),
            format!(
                "target={}; previous={}",
                redact_id(&account_id),
                capture == Capture::Previous
            ),
        );

        // Nothing is closed and no marker touched until the target is known
        // to be restorable: failing later leaves the launcher closed and, on
        // a platform we track ourselves, nobody recorded as signed in.
        match capture {
            Capture::Latest => {
                let runtime = self.runtime(app)?;
                self.require_snapshot(app, &runtime, &account_id)
                    .map(|_| ())
                    .or_else(|error| {
                        // Its copy is the first thing the switch takes.
                        if self.is_signed_in(app, &runtime, &account_id) {
                            Ok(())
                        } else {
                            Err(error)
                        }
                    })
            }
            // Checked here too: found missing only once the captures are
            // swapped, a second try would swap them back.
            Capture::Previous => self
                .require_launcher(app, start.profile)
                .and_then(|()| self.require_previous(app, &account_id))
                .map(|_| ()),
        }
        .inspect_err(|_| {
            if closed {
                self.relaunch_after_failure(app, start, &source);
            }
        })?;

        let result = match self.switch_steps(app, &account_id, capture, start, &mut closed) {
            Ok(()) => self
                .launch(app, start.profile)
                .map_err(|error| match capture {
                    Capture::Latest => format!("{SWITCHED_NOT_STARTED}{error}"),
                    Capture::Previous => format!("{RESTORED_NOT_STARTED}{error}"),
                }),
            Err(error) => {
                if closed {
                    self.relaunch_after_failure(app, start, &source);
                }
                Err(error)
            }
        };
        match &result {
            Ok(()) => log_platform_info(
                app,
                &source,
                &format!("{} switch completed", self.descriptor.short_name),
                format!("target={}", redact_id(&account_id)),
            ),
            Err(error) => log_platform_error(
                app,
                &source,
                &format!("{} switch failed", self.descriptor.short_name),
                format!("target={}; error={error}", redact_id(&account_id)),
            ),
        }
        result
    }

    /// Whether the live session is the one of this account, and says so itself:
    /// a capture of it can then go under that account. A log may be behind.
    pub(super) fn is_signed_in(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        account_id: &str,
    ) -> bool {
        let identity = &runtime.profile.identity;
        identity.current == CurrentSource::Identity
            && session_names_itself(&identity.source)
            && self.capture_worth_running(runtime)
            && self.current_account_id(app).as_deref() == Some(account_id)
            && !self
                .blocked_ids(&config::load_config(app))
                .contains(account_id)
    }

    /// Everything a switch does between closing the launcher and starting
    /// it again. `closed` records whether the launcher was closed, so the
    /// caller knows to start it again when a later step fails.
    pub(super) fn switch_steps(
        &self,
        app: &dyn AppContext,
        account_id: &str,
        capture: Capture,
        start: &Generation<'_>,
        closed: &mut bool,
    ) -> Result<(), String> {
        let close_first = self.closes_before_capture();
        if close_first {
            // This client holds its session in memory and writes it out as it
            // exits, so capturing it while it runs would store nothing.
            self.quit_and_wait(app, closed)?;
        }
        self.require_write_access(app, &self.runtime(app)?, closed)?;
        self.settle_before(app, closed)?;

        // Snapshot the outgoing account first. Aborting here is the point:
        // going further would overwrite its live session with the target's.
        self.still_on(start)?;
        match capture {
            Capture::Latest => self.keep_outgoing(app)?,
            Capture::Previous => {
                let runtime = self.runtime(app)?;
                if self.capture_worth_running(&runtime) {
                    self.refresh_snapshot(app, &runtime, account_id)?;
                }
            }
        }

        if !close_first {
            self.quit_and_wait(app, closed)?;
        }

        let runtime = self.runtime(app)?;
        self.still_on(start)?;
        match capture {
            Capture::Latest => self.restore_snapshot_in(app, &runtime, account_id)?,
            Capture::Previous => self.restore_previous_in(app, &runtime, account_id, true)?,
        }
        self.clear_caches(app);
        self.clear_cache_leftovers(app);
        config_bridge::touch_account(app, &self.descriptor.id, account_id, now_unix_ms())
            .or_else(|error| self.accept_undated(app, capture, error))
    }

    /// The last thing a switch writes is when the account was used. A restore
    /// said to have failed on that would be tried again, which swaps the
    /// sessions back.
    fn accept_undated(
        &self,
        app: &dyn AppContext,
        capture: Capture,
        error: String,
    ) -> Result<(), String> {
        if capture == Capture::Latest {
            return Err(error);
        }
        let source = format!("{}.restore_previous_session", self.descriptor.id);
        log_platform_error(app, &source, "Last use not recorded", error);
        Ok(())
    }

    /// Starts the launcher again after an operation closed it and then
    /// failed, so the user is not left without it. The operation's own error
    /// is the one reported; a failed start is only logged. Left closed when the
    /// failure could not be undone: the next operation finishes that first, and
    /// the session may be a mix of two accounts until then.
    fn relaunch_after_failure(&self, app: &dyn AppContext, start: &Generation<'_>, source: &str) {
        let whole = self.read_journal(app).is_ok_and(|journal| {
            journal.is_none_or(|journal| journal.done || journal.steps.is_empty())
        });
        let started = if whole {
            self.launch(app, start.profile)
        } else {
            Err("The session is not whole".to_string())
        };
        if let Err(error) = started {
            log_platform_error(
                app,
                source,
                &format!(
                    "{} relaunch after a failure failed",
                    self.descriptor.short_name
                ),
                error,
            );
        }
    }

    pub(super) fn begin(&self, app: &dyn AppContext) -> Result<SetupStatus, String> {
        let source = format!("{}.begin_account_setup", self.descriptor.id);
        log_platform_info(
            app,
            &source,
            &format!("{} account setup requested", self.descriptor.short_name),
            "",
        );

        let start = self.generation()?;
        let mut closed = false;
        let setup_id = match self.begin_steps(app, &start, &mut closed) {
            Ok(BeginOutcome::Adopted(status)) => return Ok(status),
            Ok(BeginOutcome::AwaitSignIn(setup_id)) => setup_id,
            Err(error) => {
                if closed {
                    self.relaunch_after_failure(app, &start, &source);
                }
                return Err(error);
            }
        };

        // The session is kept and cleared by now. When the user refused the
        // prompt that starts it, they can still open the launcher themselves.
        if let Err(error) = self.launch(app, start.profile) {
            log_platform_error(
                app,
                &source,
                &format!("{} setup launch failed", self.descriptor.short_name),
                error,
            );
            self.require_launcher(app, start.profile)?;
        }

        Ok(make_setup_status(
            &setup_id,
            "waiting_for_client",
            "",
            "",
            "",
        ))
    }

    /// Everything a setup does before the launcher is started on the login
    /// screen. `closed` works as in [`Self::switch_steps`].
    pub(super) fn begin_steps(
        &self,
        app: &dyn AppContext,
        start: &Generation<'_>,
        closed: &mut bool,
    ) -> Result<BeginOutcome, String> {
        let was_running = self.is_running(app);
        let close_first = self.closes_before_capture();
        if close_first {
            self.quit_and_wait(app, closed)?;
        }
        self.settle_before(app, closed)?;

        // Everything that already exists, so the flow can tell the account the
        // user is about to add from the ones that were there before.
        let runtime = self.runtime(app)?;
        runtime.check_json_files()?;
        let stored: HashSet<String> = config_bridge::accounts(app, &self.descriptor.id)
            .iter()
            .map(|account| self.normalise_id(&account.account_id))
            .filter(|id| !id.is_empty())
            .collect();
        let live = self.read_identity_detail(&runtime);
        let cfg = config::load_config(app);
        let mut known: HashSet<String> = self.discovered_ids(&runtime, &cfg).into_iter().collect();
        // When the id goes with the session cleared below, an account that is
        // not listed and shows up again is one signed back in to.
        if !add_clears_identity(runtime.profile) {
            known.extend(live.as_ref().map(|found| found.id.clone()));
        }
        let blocked = self.blocked_ids(&cfg);
        known.extend(stored.iter().cloned());
        let tracked = live
            .as_ref()
            .and_then(|found| self.tracked_account(app, &runtime, &cfg, &found.id));
        let listed_under_another_id = stored
            .iter()
            .filter(|id| is_minted_id(id))
            .filter_map(|id| self.captured_identity(app, &runtime, id))
            .filter(|id| !stored.contains(id))
            .collect();

        self.still_on(start)?;
        let source = &runtime.profile.identity.source;
        let unknown = if matches!(source, IdentitySource::Synthetic) {
            self.unlisted_session(app, &runtime, &cfg, ReplacedBy::Add)?
        } else {
            live.filter(|found| {
                runtime.profile.setup.adopt_signed_in
                    && !blocked.contains(&found.id)
                    && tracked.is_none()
                    && !self.may_hold_an_unseen_session(&runtime)
            })
        };
        if let Some(status) = self.try_adopt(app, &runtime, unknown, start, was_running)? {
            return Ok(BeginOutcome::Adopted(status));
        }
        // A launcher that never ran has nothing to clear: starting it, which
        // comes next, is what makes the folder.
        if self.has_write_access_folder(&runtime) {
            self.require_write_access(app, &runtime, closed)?;
        }

        self.capture_or_stop(app, &runtime, &cfg, ReplacedBy::Add)?;

        if !close_first {
            self.quit_and_wait(app, closed)?;
        }
        self.still_on(start)?;

        let setup_id = format!("{}-setup-{}", self.descriptor.id, Uuid::new_v4());
        let job = SetupJob {
            known_account_ids: known,
            started_at: now_unix_ms(),
            listed_under_another_id,
            on_successor: self.is_successor(runtime.profile),
            ..SetupJob::default()
        };
        self.jobs.insert(setup_id.clone(), job.clone())?;

        // Nobody is signed in until the flow completes. With no session that the
        // descriptor can see, the launcher opens on its sign-in screen by itself,
        // or on a session that would be lost here.
        if !self.may_hold_an_unseen_session(&runtime) {
            self.clear_live_state(app, &runtime)
                .inspect_err(|_| self.jobs.remove(&setup_id))?;
        }
        if !self.names_a_session(&runtime) {
            let signed_out = SetupJob {
                signed_out: true,
                ..job
            };
            self.jobs.insert(setup_id.clone(), signed_out)?;
        }
        self.clear_cache_leftovers(app);
        Ok(BeginOutcome::AwaitSignIn(setup_id))
    }

    /// Whether the launcher holds a session and says whose.
    fn names_a_session(&self, runtime: &Runtime<'_>) -> bool {
        self.capture_worth_running(runtime) && self.read_identity_in(runtime).is_some()
    }

    /// Stores the live session before a switch replaces it. One that nothing
    /// names and no account has is listed, as an add does.
    fn keep_outgoing(&self, app: &dyn AppContext) -> Result<(), String> {
        let runtime = self.runtime(app)?;
        let cfg = config::load_config(app);
        if matches!(runtime.profile.identity.source, IdentitySource::Synthetic) {
            let unknown = self.unlisted_session(app, &runtime, &cfg, ReplacedBy::Switch)?;
            if let Some(found) = unknown {
                if self.list_session(app, &runtime, &found.id)? {
                    return Ok(());
                }
            }
        }
        self.capture_or_stop(app, &runtime, &cfg, ReplacedBy::Switch)
    }

    /// Captures the session `by` replaces under the account it belongs to. Stops
    /// when it stays with no copy and the file that names the account goes with
    /// it: an id nothing was ever captured under is a sign-in the descriptor
    /// does not find.
    fn capture_or_stop(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        cfg: &AppConfig,
        by: ReplacedBy,
    ) -> Result<(), String> {
        if runtime.profile.identity.source.session_file().is_none() {
            return self.capture_current_account(app);
        }
        let Some(id) = self.read_identity_in(runtime) else {
            // Never filed under the account recorded as signed in, which may
            // not be the one that signed in.
            if self.holds_uncopied_session(app, runtime, by)? {
                return Err(self.unnamed_session_error());
            }
            return Ok(());
        };
        let captured = || self.require_snapshot(app, runtime, &id).is_ok();
        let had_one = captured();
        self.capture_current_account(app)?;
        // The copy it had may be of a session the launcher has renewed since.
        let lost = if had_one {
            !self.capture_worth_running(runtime) && self.shows_uncopied_session(app, runtime, by)?
        } else {
            !captured()
        };
        if lost && !self.blocked_ids(cfg).contains(&id) {
            return Err(self.unnamed_session_error());
        }
        Ok(())
    }

    /// The session `by` would replace with no copy kept, on a launcher that does
    /// not say whose it is, under an id made for it. An account recorded as
    /// signed in takes the session instead. What a restore cut halfway left may
    /// be half a session: it is neither listed nor replaced.
    fn unlisted_session(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        cfg: &AppConfig,
        by: ReplacedBy,
    ) -> Result<Option<HookIdentity>, String> {
        if self.current_from(runtime, cfg).is_some()
            || !self.holds_uncopied_session(app, runtime, by)?
        {
            return Ok(None);
        }
        if self.live_in_doubt(app) {
            return Err(self.unnamed_session_error());
        }
        Ok(Some(bare_identity(generate_account_id())))
    }

    /// Takes the session that is already signed in as the account being added,
    /// when nothing tracks it yet.
    ///
    /// Without this, adding an account starts by wiping the one the user was
    /// already using, so their first account is signed out just to be listed.
    /// `unknown` is that session, once the caller has made sure it belongs to
    /// no listed account: adopting one of those would list it twice.
    pub(super) fn try_adopt(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        unknown: Option<HookIdentity>,
        start: &Generation<'_>,
        was_running: bool,
    ) -> Result<Option<SetupStatus>, String> {
        let Some(found) = unknown else {
            return Ok(None);
        };

        if !self.list_session(app, runtime, &found.id)? {
            // There is no session to adopt after all: on to the sign-in flow.
            return Ok(None);
        }
        let display_name = self.seed_label(app, runtime, &found);

        // Put the client back the way we found it: same session, no sign-in.
        if was_running {
            let _ = self.launch(app, start.profile).inspect_err(|e| {
                log_platform_error(
                    app,
                    &format!("{}.begin_account_setup", self.descriptor.id),
                    &format!("{} relaunch after adopt failed", self.descriptor.short_name),
                    e.clone(),
                );
            });
        }

        log_platform_info(
            app,
            &format!("{}.begin_account_setup", self.descriptor.id),
            &format!("Adopted live {} session", self.descriptor.short_name),
            format!("account={}", redact_id(&found.id)),
        );

        // Terminal status: no job is registered, so the wizard never polls.
        let setup_id = format!("{}-setup-{}", self.descriptor.id, Uuid::new_v4());
        Ok(Some(make_setup_status(
            &setup_id,
            "ready",
            found.id,
            display_name,
            "",
        )))
    }

    /// Captures the live session as the account `id`, listed and in place.
    /// `false` when nothing was captured: an account that restores to a login
    /// screen is not listed.
    fn list_session(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        id: &str,
    ) -> Result<bool, String> {
        self.save_snapshot_in(app, runtime, id)?;
        if self.declares_snapshot_marker() && !self.snapshot_has_content(app, id) {
            self.delete_snapshot(app, id);
            return Ok(false);
        }
        config_bridge::touch_account(app, &self.descriptor.id, id, now_unix_ms()).inspect_err(
            |_| {
                // The next try makes another id, and nothing leads to this one.
                if keeps_previous(runtime.profile) {
                    self.delete_snapshot(app, id);
                }
            },
        )?;
        if runtime.profile.identity.current == CurrentSource::Config {
            config_bridge::set_current_account(app, &self.descriptor.id, id)?;
        }
        Ok(true)
    }

    /// Names a freshly captured account, still signed in, after whatever the
    /// platform calls it, so the list never opens on a raw id. Returns the name
    /// to report. An account listed before its capture keeps the name it has.
    pub(super) fn seed_label(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        found: &HookIdentity,
    ) -> String {
        let named = config_bridge::accounts(app, &self.descriptor.id)
            .into_iter()
            .find(|account| self.normalise_id(&account.account_id) == found.id)
            .map(|account| account.label)
            .filter(|label| self.is_named(&found.id, label));
        if let Some(label) = named {
            return label;
        }
        let name = found.display_name.clone().or_else(|| {
            let snapshots = crate::storage::platform_snapshots_dir(app, &self.descriptor.id).ok();
            self.launcher_name(runtime, snapshots.as_deref(), &found.id, true)
        });
        match name {
            Some(name) => {
                let _ = config_bridge::set_label(app, &self.descriptor.id, &found.id, &name);
                name
            }
            None => {
                let from_id = self
                    .profile()
                    .map(|profile| profile.setup.display_name_from_id)
                    .unwrap_or(false);
                if from_id {
                    found.id.clone()
                } else {
                    String::new()
                }
            }
        }
    }

    pub(super) fn closes_before_capture(&self) -> bool {
        self.profile()
            .map(|profile| profile.close.before_capture)
            .unwrap_or(false)
    }

    pub(super) fn setup_status(
        &self,
        app: &dyn AppContext,
        setup_id: &str,
    ) -> Result<SetupStatus, String> {
        let mut job = self.jobs.touch(setup_id)?;
        let start = self.generation()?;
        let runtime = self.runtime(app)?;
        let synthetic = matches!(runtime.profile.identity.source, IdentitySource::Synthetic);
        // The add left nobody in place. A switch has put an account there since,
        // whose session would pass for a new one.
        if synthetic
            && self
                .current_from(&runtime, &config::load_config(app))
                .is_some()
        {
            self.jobs.remove(setup_id);
            return Ok(make_setup_status(setup_id, "failed", "", "", ""));
        }
        let on_successor = self.is_successor(runtime.profile);
        let away = job.on_successor && !on_successor;
        if on_successor && !job.on_successor {
            job.on_successor = true;
            // It may have come with a session, which this flow did not clear.
            job.signed_out = !self.names_a_session(&runtime);
            self.jobs.insert(setup_id.to_string(), job.clone())?;
        }
        let setup = &runtime.profile.setup;

        // The launcher's own marker first, then anything the platform leaves on
        // disk: some write the id where we can read it only after a restart.
        // When this flow cleared what the id is read from, an account listed
        // with nothing to restore was signed in to since.
        let cleared = add_clears_identity(runtime.profile);
        let live = self.read_identity_detail(&runtime);
        // What was cleared names the live session, and a folder may be left by
        // another sign-in. A log may still name the account that left.
        let session_named = cleared && live.is_some();
        let mut already_listed = false;
        let found = live.filter(|found| {
            if job.listed_under_another_id.contains(&found.id) {
                return false;
            }
            if !job.known_account_ids.contains(&found.id) {
                return true;
            }
            let has_copy = self.snapshot_has_content(app, &found.id);
            already_listed =
                has_copy && cleared && self.signed_in_again(app, &runtime, &job, &found.id);
            cleared && !has_copy || already_listed
        });
        let new_identity = match &found {
            Some(found) => Some(found.id.clone()),
            None if session_named => None,
            None => self
                .discovered_ids(&runtime, &config::load_config(app))
                .into_iter()
                .find(|id| !job.known_account_ids.contains(id)),
        };
        let input = ConditionInput {
            new_identity: new_identity.as_deref(),
            started_at: Some(job.started_at),
        };

        // A signed-in user may take longer to close the launcher than the
        // trigger holds.
        let triggered = !away
            && (job.closing
                || !setup.trigger.is_empty()
                    && setup
                        .trigger
                        .iter()
                        .all(|condition| self.condition_holds(&runtime, condition, input)));

        let running = self.is_running(app);
        // Part of the session may still be in the launcher's memory only.
        let since = triggered.then(|| job.triggered_at.unwrap_or_else(now_unix_ms));
        if job.triggered_at != since {
            job.triggered_at = since;
            self.jobs.insert(setup_id.to_string(), job.clone())?;
        }
        let settled = since.is_some_and(|since| {
            let open_for = now_unix_ms().saturating_sub(since);
            job.closing || !running || open_for >= setup.settle_ms
        });
        if !settled {
            let status = if running {
                "waiting_for_login"
            } else {
                "waiting_for_client"
            };
            return Ok(make_setup_status(setup_id, status, "", "", ""));
        }

        // A trigger only says the user got through the login screen. The
        // launcher may still hold the session in memory, so it is closed
        // and the conditions re-checked before anything is captured.
        let source = format!("{}.get_setup_status", self.descriptor.id);
        let still_open = match self.quit_and_wait(app, &mut false) {
            Ok(()) => None,
            Err(error) if launcher_still_running(&error).is_some() => Some(error),
            Err(error) => return Err(error),
        };
        if job.closing != still_open.is_some() {
            let closing = still_open.is_some();
            self.jobs.insert(
                setup_id.to_string(),
                SetupJob {
                    closing,
                    ..job.clone()
                },
            )?;
        }
        if let Some(error) = still_open {
            // Nothing is started again: the message asks to close what is left.
            return Ok(make_setup_status(
                setup_id,
                "waiting_for_login",
                "",
                "",
                error,
            ));
        }
        // Every way back to waiting starts the launcher again: the user
        // cannot finish signing in with it closed. It stays open as long as the
        // first time, or each look would close it.
        let keep_waiting = || {
            let again = SetupJob {
                triggered_at: None,
                closing: false,
                ..job.clone()
            };
            self.jobs.insert(setup_id.to_string(), again)?;
            self.relaunch_after_failure(app, &start, &source);
            Ok(make_setup_status(setup_id, "waiting_for_login", "", "", ""))
        };

        let still_holds = setup
            .confirm
            .iter()
            .all(|condition| self.condition_holds(&runtime, condition, input));
        if !still_holds || self.still_on(&start).is_err() {
            return keep_waiting();
        }

        let key = if synthetic {
            generate_account_id()
        } else {
            match new_identity {
                Some(id) => id,
                // The confirm pass says a session exists but no id came
                // with it: keep waiting rather than store an unnamed one.
                None => return keep_waiting(),
            }
        };

        // The launcher may write the session as it closes, and name in it
        // another account than the one a folder gave before. Or it takes the
        // session with it: a listed account keeps the copy it has.
        if cleared
            && self
                .read_identity_detail(&runtime)
                .is_some_and(|now| now.id != key)
            || already_listed && !self.names_a_session(&runtime)
        {
            return keep_waiting();
        }

        // An id we minted names nothing once its capture is rejected, and
        // each poll mints a new one: its folder goes with the rejection.
        let reject = |key: &str| {
            if synthetic {
                self.delete_snapshot(app, key);
            }
        };
        if let Err(error) = self.save_snapshot_in(app, &runtime, &key) {
            self.relaunch_after_failure(app, &start, &source);
            return Err(error);
        }
        if self.declares_snapshot_marker() && !self.snapshot_has_content(app, &key) {
            // The capture produced nothing worth restoring: the launcher
            // was closed before it wrote the session. Keep waiting rather
            // than hand back an account that restores to a login screen.
            reject(&key);
            return keep_waiting();
        }
        config_bridge::touch_account(app, &self.descriptor.id, &key, now_unix_ms())?;
        if runtime.profile.identity.current == CurrentSource::Config {
            config_bridge::set_current_account(app, &self.descriptor.id, &key)?;
        }

        self.jobs.remove(setup_id);

        // A hook that read a name off the platform names the account with
        // it, so the list never opens on a raw id. The id is checked first
        // because a synthetic key belongs to no identity that was read.
        let found = found
            .filter(|found| found.id == key)
            .unwrap_or_else(|| bare_identity(key.clone()));
        let display_name = self.seed_label(app, &runtime, &found);
        Ok(SetupStatus {
            already_listed,
            ..make_setup_status(setup_id, "ready", key, display_name, "")
        })
    }

    /// Whether a listed account has signed in since the flow left nobody in
    /// place. A browser does that with the account it knows without a word, and
    /// no other one would ever come. A switch made since is not a sign-in.
    fn signed_in_again(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        job: &SetupJob,
        account_id: &str,
    ) -> bool {
        job.signed_out
            && self.capture_worth_running(runtime)
            && !config_bridge::accounts(app, &self.descriptor.id)
                .iter()
                .filter(|account| self.normalise_id(&account.account_id) == account_id)
                .any(|account| account.last_used_at > Some(job.started_at))
    }

    pub(super) fn condition_holds(
        &self,
        runtime: &Runtime<'_>,
        condition: &Condition,
        input: ConditionInput<'_>,
    ) -> bool {
        match condition {
            Condition::NewIdentity => input.new_identity.is_some(),
            Condition::IdentityPresent => self.read_identity_in(runtime).is_some(),
            Condition::SinceStart { ms } => match input.started_at {
                Some(started_at) => now_unix_ms().saturating_sub(started_at) >= *ms,
                // Asked outside a setup flow, where there is no start to
                // measure from. Nothing has elapsed, so it does not hold.
                None => false,
            },
            Condition::AnyOf { conditions } => conditions
                .iter()
                .any(|nested| self.condition_holds(runtime, nested, input)),
            Condition::PathNonEmpty {
                path,
                recursive,
                min_bytes,
            } => match runtime.spec_path(path) {
                Ok(resolved) => path_holds(&resolved, *recursive, min_bytes.unwrap_or(1)),
                Err(_) => false,
            },
            Condition::PathFresh { path, window_ms } => match runtime.spec_path(path) {
                Ok(resolved) => file_is_fresh(&resolved, *window_ms),
                Err(_) => false,
            },
            Condition::JsonValue { path, key } => match runtime.spec_path(path) {
                Ok(resolved) => fs::read_to_string(resolved).is_ok_and(|text| json_has(&text, key)),
                Err(_) => false,
            },
            // One that cannot be read may be there. A capture then fails
            // instead of leaving it out.
            Condition::CredentialPresent { target } => !matches!(cred::read(target), Ok(None)),
        }
    }

    pub(super) fn forget(&self, app: &dyn AppContext, account_id: &str) -> Result<(), String> {
        let account_id = self.validate_account_id(account_id)?;
        // The live session names the real id. Only the capture links it to an
        // opaque one, and the capture is about to go.
        let real_id = is_minted_id(&account_id)
            .then(|| self.captured_identity(app, &self.runtime(app).ok()?, &account_id))
            .flatten()
            .filter(|id| self.id_is_valid(id));
        // The row goes last: while it is there, the user can ask again.
        if let Some(real_id) = real_id {
            let listed = config_bridge::accounts(app, &self.descriptor.id)
                .iter()
                .any(|account| self.normalise_id(&account.account_id) == real_id);
            if self.remembers_forgotten() && !listed {
                config_bridge::block_account(app, &self.descriptor.id, &real_id)?;
            }
        }
        if self.remembers_forgotten() {
            // The account is still on disk, so without this the next listing
            // or capture finds it again and forgetting appears not to work.
            config_bridge::block_account(app, &self.descriptor.id, &account_id)?;
        }
        config_bridge::remove_account(app, &self.descriptor.id, &account_id)?;
        // Only touch the filesystem for a well-formed id: it is joined into
        // the snapshot path.
        if self.id_is_valid(&account_id) {
            self.delete_snapshot(app, &account_id);
        }
        Ok(())
    }
}
