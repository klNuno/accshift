//! Operations that change state: switch, setup, forget.

#[allow(unused_imports)]
use super::*;

impl DescriptorService {
    pub(super) fn switch(&self, app: &dyn AppContext, account_id: &str) -> Result<(), String> {
        self.switch_to(app, account_id, Capture::Latest, false)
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
        // First: a switch cut halfway names nobody until it is undone.
        let mut closed = false;
        let settled = self.settle_before(app, &mut closed);
        if settled.is_ok() && self.current_account_id(app).as_ref() == Some(&account_id) {
            return self.switch_to(app, &account_id, Capture::Previous, closed);
        }
        // Another account is signed in: only what is stored changes.
        let result = settled.and_then(|()| self.restore_previous_snapshot(app, &account_id, false));
        if closed {
            self.relaunch_after_failure(app, &source);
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
            Capture::Latest => self.require_snapshot(app, &self.runtime(app)?, &account_id),
            // Checked here too: found missing only once the captures are
            // swapped, a second try would swap them back.
            Capture::Previous => self
                .require_launcher(app)
                .and_then(|()| self.require_previous(app, &account_id)),
        }
        .inspect_err(|_| {
            if closed {
                self.relaunch_after_failure(app, &source);
            }
        })?;

        let result = match self.switch_steps(app, &account_id, capture, &mut closed) {
            Ok(()) => self.launch(app).map_err(|error| match capture {
                Capture::Latest => error,
                Capture::Previous => format!("{RESTORED_NOT_STARTED}{error}"),
            }),
            Err(error) => {
                if closed {
                    self.relaunch_after_failure(app, &source);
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

    /// Everything a switch does between closing the launcher and starting
    /// it again. `closed` records whether the launcher was closed, so the
    /// caller knows to start it again when a later step fails.
    pub(super) fn switch_steps(
        &self,
        app: &dyn AppContext,
        account_id: &str,
        capture: Capture,
        closed: &mut bool,
    ) -> Result<(), String> {
        let close_first = self.closes_before_capture();
        if close_first {
            // This client holds its session in memory and writes it out as it
            // exits, so capturing it while it runs would store nothing.
            self.quit_and_wait(closed)?;
        }
        self.settle_before(app, closed)?;

        // Snapshot the outgoing account first. Aborting here is the point:
        // going further would overwrite its live session with the target's.
        match capture {
            Capture::Latest => self.capture_current_account(app)?,
            Capture::Previous if self.capture_worth_running(app) => {
                self.refresh_snapshot(app, account_id)?
            }
            Capture::Previous => {}
        }

        if !close_first {
            self.quit_and_wait(closed)?;
        }

        match capture {
            Capture::Latest => self.restore_snapshot(app, account_id)?,
            Capture::Previous => self.restore_previous_snapshot(app, account_id, true)?,
        }
        self.clear_caches(app);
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
    /// is the one reported; a failed start is only logged.
    pub(super) fn relaunch_after_failure(&self, app: &dyn AppContext, source: &str) {
        if let Err(error) = self.launch(app) {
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

        let mut closed = false;
        let setup_id = match self.begin_steps(app, &mut closed) {
            Ok(BeginOutcome::Adopted(status)) => return Ok(status),
            Ok(BeginOutcome::AwaitSignIn(setup_id)) => setup_id,
            Err(error) => {
                if closed {
                    self.relaunch_after_failure(app, &source);
                }
                return Err(error);
            }
        };

        self.launch(app).inspect_err(|e| {
            log_platform_error(
                app,
                &source,
                &format!("{} setup launch failed", self.descriptor.short_name),
                e.clone(),
            );
        })?;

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
        closed: &mut bool,
    ) -> Result<BeginOutcome, String> {
        let was_running = self.is_running();
        let close_first = self.closes_before_capture();
        if close_first {
            self.quit_and_wait(closed)?;
        }
        self.settle_before(app, closed)?;

        // Everything that already exists, so the flow can tell the account the
        // user is about to add from the ones that were there before.
        let runtime = self.runtime(app)?;
        let stored: HashSet<String> = config_bridge::accounts(app, &self.descriptor.id)
            .iter()
            .map(|account| self.normalise_id(&account.account_id))
            .filter(|id| !id.is_empty())
            .collect();
        let live = self.read_identity_detail(&runtime);
        let cfg = config::load_config(app);
        let mut known: HashSet<String> = self.discovered_ids(&runtime, &cfg).into_iter().collect();
        // A hook reads the id off the session files cleared below, so a
        // forgotten account that shows up again is one signed back in to.
        let hooked = matches!(
            runtime.profile.identity.source,
            IdentitySource::NativeHook { .. }
        );
        let blocked = self.blocked_ids(&cfg);
        known.extend(
            live.as_ref()
                .map(|found| found.id.clone())
                .filter(|id| !(hooked && blocked.contains(id))),
        );
        known.extend(stored.iter().cloned());

        if runtime.profile.setup.adopt_signed_in {
            let unknown = live.filter(|found| {
                !blocked.contains(&found.id)
                    && self
                        .tracked_account(app, &runtime, &cfg, &found.id)
                        .is_none()
            });
            if let Some(status) = self.try_adopt(app, unknown, was_running)? {
                return Ok(BeginOutcome::Adopted(status));
            }
        }

        self.capture_current_account(app)?;

        if !close_first {
            self.quit_and_wait(closed)?;
        }

        let setup_id = format!("{}-setup-{}", self.descriptor.id, Uuid::new_v4());
        self.jobs.insert(
            setup_id.clone(),
            SetupJob {
                known_account_ids: known,
                started_at: now_unix_ms(),
                closing: false,
            },
        )?;

        self.clear_live_state(app)?;
        self.end_doubt(app);
        if self
            .profile()
            .map(|p| p.identity.current == CurrentSource::Config)
            .unwrap_or(false)
        {
            // Nobody is signed in until the flow completes.
            config_bridge::set_current_account(app, &self.descriptor.id, "")?;
        }
        Ok(BeginOutcome::AwaitSignIn(setup_id))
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
        unknown: Option<HookIdentity>,
        was_running: bool,
    ) -> Result<Option<SetupStatus>, String> {
        let Some(found) = unknown else {
            return Ok(None);
        };

        self.save_snapshot(app, &found.id)?;
        if self.declares_snapshot_marker() && !self.snapshot_has_content(app, &found.id) {
            // Nothing was captured, so there is no session to adopt after all.
            // Fall through to the sign-in flow rather than list an account
            // that restores to a login screen.
            self.delete_snapshot(app, &found.id);
            return Ok(None);
        }
        config_bridge::touch_account(app, &self.descriptor.id, &found.id, now_unix_ms())?;
        if self
            .profile()
            .map(|profile| profile.identity.current == CurrentSource::Config)
            .unwrap_or(false)
        {
            config_bridge::set_current_account(app, &self.descriptor.id, &found.id)?;
        }
        let display_name = self.seed_label(app, &found);

        // Put the client back the way we found it: same session, no sign-in.
        if was_running {
            let _ = self.launch(app).inspect_err(|e| {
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

    /// Names a freshly captured account after whatever the platform calls it,
    /// so the list never opens on a raw id. Returns the name to report.
    pub(super) fn seed_label(&self, app: &dyn AppContext, found: &HookIdentity) -> String {
        match &found.display_name {
            Some(name) => {
                let _ = config_bridge::set_label(app, &self.descriptor.id, &found.id, name);
                name.clone()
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
        let job = self.jobs.touch(setup_id)?;
        let runtime = self.runtime(app)?;
        let setup = &runtime.profile.setup;

        // The launcher's own marker first, then anything the platform leaves on
        // disk: some write the id where we can read it only after a restart.
        let found = self
            .read_identity_detail(&runtime)
            .filter(|found| !job.known_account_ids.contains(&found.id));
        let new_identity = found.as_ref().map(|found| found.id.clone()).or_else(|| {
            self.discovered_ids(&runtime, &config::load_config(app))
                .into_iter()
                .find(|id| !job.known_account_ids.contains(id))
        });
        let input = ConditionInput {
            new_identity: new_identity.as_deref(),
            started_at: Some(job.started_at),
        };

        // A signed-in user may take longer to close the launcher than the
        // trigger holds.
        let triggered = job.closing
            || !setup.trigger.is_empty()
                && setup
                    .trigger
                    .iter()
                    .all(|condition| self.condition_holds(&runtime, condition, input));

        if !triggered {
            let status = if self.is_running() {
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
        let still_open = match self.quit_and_wait(&mut false) {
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
        // cannot finish signing in with it closed.
        let keep_waiting = || {
            self.relaunch_after_failure(app, &source);
            make_setup_status(setup_id, "waiting_for_login", "", "", "")
        };

        let still_holds = setup
            .confirm
            .iter()
            .all(|condition| self.condition_holds(&runtime, condition, input));
        if !still_holds {
            return Ok(keep_waiting());
        }

        let synthetic = matches!(runtime.profile.identity.source, IdentitySource::Synthetic);
        let key = if synthetic {
            generate_account_id()
        } else {
            match new_identity {
                Some(id) => id,
                // The confirm pass says a session exists but no id came
                // with it: keep waiting rather than store an unnamed one.
                None => return Ok(keep_waiting()),
            }
        };

        // An id we minted names nothing once its capture is rejected, and
        // each poll mints a new one: its folder goes with the rejection.
        let reject = |key: &str| {
            if synthetic {
                self.delete_snapshot(app, key);
            }
        };
        if let Err(error) = self.save_snapshot(app, &key) {
            self.relaunch_after_failure(app, &source);
            return Err(error);
        }
        if self.declares_snapshot_marker() && !self.snapshot_has_content(app, &key) {
            // The capture produced nothing worth restoring: the launcher
            // was closed before it wrote the session. Keep waiting rather
            // than hand back an account that restores to a login screen.
            reject(&key);
            return Ok(keep_waiting());
        }
        config_bridge::touch_account(app, &self.descriptor.id, &key, now_unix_ms())?;
        if runtime.profile.identity.current == CurrentSource::Config {
            config_bridge::set_current_account(app, &self.descriptor.id, &key)?;
        }

        self.jobs.remove(setup_id);

        // A hook that read a name off the platform names the account with
        // it, so the list never opens on a raw id. The id is checked first
        // because a synthetic key belongs to no identity that was read.
        let display_name = match found.filter(|found| found.id == key) {
            Some(found) => self.seed_label(app, &found),
            None if setup.display_name_from_id => key.clone(),
            None => String::new(),
        };
        Ok(make_setup_status(setup_id, "ready", key, display_name, ""))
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
            Condition::PathNonEmpty { path, recursive } => match runtime.spec_path(path) {
                Ok(resolved) => path_has_content(&resolved, *recursive),
                Err(_) => false,
            },
            Condition::PathFresh { path, window_ms } => match runtime.spec_path(path) {
                Ok(resolved) => file_is_fresh(&resolved, *window_ms),
                Err(_) => false,
            },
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
