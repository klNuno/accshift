//! Switching account, and the profile fetch after a switch.

use super::*;
use accshift_core::platforms::descriptor::switched_without_launcher;

impl SwitchTicket {
    fn report(
        &self,
        result: Result<(), BackendError>,
        hooks: &dyn LoaderHooks,
        applied: bool,
    ) -> SwitchReport {
        let label = [
            &self.account.display_name,
            &self.account.username,
            &self.account.id,
        ]
        .into_iter()
        .find(|value| !value.is_empty())
        .unwrap_or(&self.account.id);
        let target = [
            ("platform", self.platform_name.as_str()),
            ("account", label.as_str()),
        ];
        let (status, feedback) = match result {
            Ok(()) => (
                SwitchStatus::Switched,
                Some(Toast::new(
                    Text::with("toast.deepLinkSwitched", target),
                    ToastKind::Success,
                )),
            ),
            Err(error) if error.is_pin_locked() => (SwitchStatus::Locked, None),
            Err(error) if switched_without_launcher(&error.message).is_some() => {
                let why = switched_without_launcher(&error.message).unwrap_or_default();
                let text = known_cause_toast(why, &self.platform_name)
                    .unwrap_or_else(|| Text::with("toast.switchedNotStarted", target));
                (
                    SwitchStatus::NotStarted,
                    Some(Toast::new(text, ToastKind::Info)),
                )
            }
            Err(error) if error.running_game().is_some() => {
                let game = error.running_game().unwrap_or_default().to_string();
                let text = Text::with("toast.switchSteamGame", [("game", game.as_str())]);
                (
                    SwitchStatus::GameRunning(game),
                    Some(Toast::new(text, ToastKind::Error)),
                )
            }
            Err(error)
                if self.platform_id == "riot"
                    && error.message == accshift_core::platforms::RIOT_SIGN_IN_REQUIRED =>
            {
                (
                    SwitchStatus::SignInRequired,
                    Some(Toast::new(
                        Text::with("riot.switchSignInRequired", [("account", label.as_str())]),
                        ToastKind::Info,
                    )),
                )
            }
            Err(error) => {
                let account = [("account", label.as_str())];
                let text = match (self.platform_id.as_str(), error.message.as_str()) {
                    ("steam", "Steam is still running") => {
                        Text::with("toast.switchSteamRunning", account)
                    }
                    ("steam", "Steam is running as administrator") => {
                        Text::with("toast.switchSteamAdmin", account)
                    }
                    // The backend's own message is English: it stays in the logs.
                    (_, message) => known_cause_toast(message, &self.platform_name)
                        .or_else(|| hooks.switch_error_toast(message))
                        .unwrap_or_else(|| Text::with("toast.switchTargetFailed", target)),
                };
                (
                    SwitchStatus::Failed(error),
                    Some(Toast::new(text, ToastKind::Error)),
                )
            }
        };
        SwitchReport {
            switch_id: self.switch_id,
            platform_id: self.platform_id.clone(),
            account_id: self.account.id.clone(),
            status,
            feedback,
            applied,
        }
    }
}

impl AccountLoader {
    /// Starts a switch: `None` when a switch already runs or there is no
    /// adapter. The caller runs the switch on the job pool.
    pub fn begin_switch(&mut self, account: &PlatformAccount) -> Option<SwitchTicket> {
        let platform_id = self.adapter_id.clone()?;
        if self.switching {
            return None;
        }
        self.latest_switch_id += 1;
        let previous_account_id = self.current_account_id().map(str::to_string);
        self.switching = true;
        self.switching_account_id = Some(account.id.clone());
        Some(SwitchTicket {
            switch_id: self.latest_switch_id,
            platform_name: platform_id.clone(),
            account: account.clone(),
            previous_account_id,
            platform_id,
        })
    }

    /// Commit the report even when the ticket no longer owns the grid.
    pub fn finish_switch(
        &mut self,
        ticket: &SwitchTicket,
        result: Result<(), BackendError>,
        hooks: &dyn LoaderHooks,
    ) -> SwitchOutcome {
        let applied = self.active_switch_id() == Some(ticket.switch_id)
            && self.adapter_id.as_ref() == Some(&ticket.platform_id);
        let mut outcome = SwitchOutcome {
            report: ticket.report(result, hooks, applied),
            cs2_check: None,
            fetch_profile: None,
        };
        if !applied {
            return outcome;
        }
        self.switching = false;
        self.switching_account_id = None;
        let account = &ticket.account;
        match outcome.report.status {
            SwitchStatus::Switched | SwitchStatus::NotStarted => {
                self.current_account_epoch += 1;
                self.current_account = account.id.clone();
                if let Some(sessions) = hooks.session_warning_states() {
                    self.replace_warning_states(sessions);
                }
                if ticket.platform_id == "steam" {
                    outcome.cs2_check = ticket
                        .previous_account_id
                        .clone()
                        .filter(|id| id != &account.id);
                }
                if hooks.has_profile_info() {
                    self.avatars.update_state(
                        &account.id,
                        AvatarPatch {
                            refreshing: Some(true),
                            ..AvatarPatch::default()
                        },
                    );
                    outcome.fetch_profile = Some(account.clone());
                }
            }
            SwitchStatus::SignInRequired => {
                // The old session has been cleared, the new one isn't saved.
                self.current_account_epoch += 1;
                self.current_account.clear();
            }
            SwitchStatus::Failed(_) | SwitchStatus::GameRunning(_) => {
                if let Some(cached) = hooks.cached_warning_states() {
                    self.replace_warning_states(cached);
                }
            }
            SwitchStatus::Locked => {}
        }
        outcome
    }

    /// The profile fetch after a switch. `None` is a failed fetch.
    pub fn finish_switch_profile(
        &mut self,
        account: &PlatformAccount,
        profile: Option<PlatformProfileInfo>,
    ) {
        // The account may have been removed while this fetch was in flight.
        if self.account(&account.id).is_none() {
            return;
        }
        let mut accounts = std::mem::take(&mut self.loaded);
        let changed = self
            .avatars
            .apply_profile_update(account, profile.as_ref(), &mut accounts);
        if changed {
            self.set_accounts(accounts);
        } else {
            self.loaded = accounts;
        }
    }
}
