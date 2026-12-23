//! The add-account flow.

use super::*;

impl AccountLoader {
    /// Starts an add: `None` when an add already runs or there is no
    /// adapter.
    pub fn begin_add(&mut self) -> Option<AddTicket> {
        if self.adding {
            return None;
        }
        let platform_id = self.adapter_id.clone()?;
        self.adding = true;
        Some(AddTicket {
            platform_id,
            roblox_reconnect_id: None,
            epoch: self.add_epoch,
        })
    }

    /// Lands an add. `platform_name` is the registry name for the "client
    /// missing" toast; `reload_after_add` is the adapter's flag.
    pub fn finish_add(
        &mut self,
        ticket: &AddTicket,
        result: Result<AddAccountResult, BackendError>,
        platform_name: &str,
        reload_after_add: bool,
        hooks: &dyn LoaderHooks,
    ) -> AddOutcome {
        // The setup belongs to the app. Only the original grid may clear
        // its active account, update its spinner or start a reload.
        let owns_grid = ticket.epoch == self.add_epoch
            && self.adapter_id.as_deref() == Some(ticket.platform_id.as_str());
        if owns_grid {
            self.adding = false;
        }
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                if let Some(game) = error.running_game() {
                    return AddOutcome::GameRunning(game.to_string());
                }
                let message = error.message;
                let text = if is_client_missing(&message) {
                    Text::with(
                        "toast.addAccountClientMissing",
                        [("platform", platform_name)],
                    )
                } else if ticket.platform_id == "steam" && message == "Steam is still running" {
                    Text::key("toast.addSteamRunning")
                } else {
                    hooks
                        .add_error_toast(&message)
                        .unwrap_or_else(|| Text::key("toast.addAccountFailed"))
                };
                return AddOutcome::Failed(Toast::new(text, ToastKind::Error));
            }
        };
        if owns_grid {
            self.current_account_epoch += 1;
            self.current_account.clear();
        }
        if let Some(status) = result.setup_status {
            return AddOutcome::SetupStarted(status);
        }
        if !owns_grid {
            return AddOutcome::Done;
        }
        if reload_after_add {
            let ticket = self.begin_load(
                hooks,
                LoadOptions {
                    silent: true,
                    ..LoadOptions::default()
                },
            );
            self.adding = true;
            self.add_reload_load_id = Some(ticket.load_id);
            return AddOutcome::Reload(ticket);
        }
        AddOutcome::Done
    }
}
