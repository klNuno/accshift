//! What the app's controllers ask of it: the effects of a menu command, a
//! dialog or the onboarding, the outcomes of the account loader and the
//! add flow, and the menu tasks and renames run on the job pool.

use accshift_core::platforms::steam::switch_params::CloseGame;
use std::time::Instant;

use accshift_app::accounts::loader::{LoadOptions, CLIENT_MISSING_KEY};
use accshift_app::accounts::{LoadingEvent, Toast, ToastKind};
use accshift_app::actions::dialogs::{finish_rename_account, rename_account_blocking};
use accshift_app::actions::toasts::AddToastOptions;
use accshift_app::actions::{card_actions, load_options, toasts, AppEffect};
use accshift_app::jobs::{Pending, Poll};
use accshift_app::menu::{PlatformTask, TaskEffect, TaskOutcome};
use accshift_app::platform_add_flow::{AddFlowEvent, SetupChipAction};
use accshift_app::platforms::PlatformAccount;
use accshift_app::text::Text;
use egui::Context;

use super::running_game::Held;
use super::undo::Forget;
use super::{Action, AppModel};
use crate::ui::components::controls::field_menu;

/// A menu task that closes and opens a launcher, on the job pool.
pub(super) struct MenuSwitch {
    /// The id of the launcher's platform.
    pub(super) platform: String,
    /// The account whose card shows the task running, if it has one.
    pub(super) account_id: Option<String>,
    job: Pending<TaskOutcome>,
}

/// Takes the finished jobs out of `jobs`, their results in order.
fn take_finished<T>(jobs: &mut Vec<Pending<T>>) -> Vec<T> {
    let mut done = Vec::new();
    jobs.retain_mut(|job| match job.poll() {
        Poll::Waiting => true,
        Poll::Ready(result) => {
            done.push(result);
            false
        }
        Poll::Gone => false,
    });
    done
}

impl AppModel {
    /// The effects a controller asked for, in order. Effects no egui flow
    /// produces are ignored.
    pub(super) fn apply_effects(&mut self, ctx: &Context, effects: Vec<AppEffect>) {
        for effect in effects {
            match effect {
                AppEffect::Toast(toast) => {
                    self.toasts.push(toast, Instant::now());
                }
                AppEffect::RefreshAccounts => self.apply_one(ctx, Action::Refresh),
                AppEffect::SwitchAccount(account) => {
                    self.switch_account(&account);
                }
                AppEffect::LoadAccounts(options) => self.load_accounts(options),
                AppEffect::RefreshCurrentItems => self.refresh_current_items(),
                AppEffect::FolderDeleted(deleted) => self.offer_folder_undo(deleted),
                AppEffect::CopyToClipboard { text, label } => {
                    self.copy_to_clipboard(ctx, text, label);
                }
                AppEffect::CopyBulkUrls(urls) => self.copy_bulk_urls(ctx, urls),
                AppEffect::RemoveAccount(account_id) => {
                    let tab = self.booted.as_ref().map(|b| b.nav.active_tab.clone());
                    if let Some(tab) = tab {
                        self.remove_account(&tab, &account_id);
                    }
                }
                AppEffect::RunPlatformTask(task) => {
                    self.run_platform_task(task, CloseGame::NO);
                }
                AppEffect::RobloxReconnect(id) => self.reconnect_roblox(id),
                AppEffect::RenameAccount {
                    platform_id,
                    account_id,
                    label,
                } => self.rename_account(&platform_id, account_id, label),
                // The stores hold the new colours and notes; the view reads
                // them every frame.
                AppEffect::CardColorsChanged | AppEffect::CardNotesChanged => {}
                AppEffect::ConfirmSettled { ticket, allowed } => {
                    self.settle_descriptor_removal(ticket, allowed);
                    self.settle_backup_restore(ticket, allowed);
                    self.settle_persona_confirm(ticket, allowed);
                    self.settle_deep_link_confirm(ctx, ticket, allowed);
                    self.settle_running_game(ctx, ticket, allowed);
                }
                AppEffect::CustomMenu(id) => {
                    if let Some(target) = accshift_app::shortcuts::parse_account_menu_id(&id) {
                        self.open_shortcut_capture(target);
                    } else if !field_menu::run(ctx, &id) {
                        self.apply_persona_menu(ctx, &id);
                    }
                }
                AppEffect::AddFlowCancel => self.cancel_add_flow(),
                AppEffect::AddFlowCancelIfConflicting {
                    platform_id,
                    account_id,
                } => self.cancel_add_flow_if_conflicting(&platform_id, account_id.as_deref()),
                // The tab alone, no load (the onboarding tour).
                AppEffect::SetActiveTab(tab) => {
                    if let Some(b) = self.booted.as_mut() {
                        b.nav.active_tab = tab;
                    }
                }
                _ => {}
            }
        }
    }

    /// Loads the active tab's accounts.
    fn load_accounts(&mut self, options: LoadOptions) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let tab = b.nav.active_tab.clone();
        b.accounts.load(&self.jobs, &mut b.stores, &tab, options);
    }

    /// Reads the current account of `platform_id` again when its tab shows.
    /// Every operation that can change the launcher's account outside the
    /// visible grid ends here, whether it succeeded or not: a failed switch
    /// may have signed the old account out.
    pub(super) fn reconcile_active(&mut self, platform_id: &str) {
        if self
            .booted
            .as_ref()
            .is_some_and(|b| b.nav.active_tab == platform_id)
        {
            self.load_accounts(load_options(true, false, false, false));
        }
    }

    /// Re-reads the open folder's items from the stores.
    pub(super) fn refresh_current_items(&mut self) {
        if let Some(b) = self.booted.as_mut() {
            b.accounts
                .navigation
                .refresh_current_items(&b.stores, &b.nav.active_tab);
        }
    }

    /// Writes `text` to the clipboard and toasts `label`. Nothing before
    /// boot.
    pub(super) fn copy_to_clipboard(&mut self, ctx: &Context, text: String, label: Text) {
        let Some(locale) = self.booted.as_ref().map(|b| b.locale) else {
            return;
        };
        ctx.copy_text(text);
        let toast = toasts::copy_result_toast(&label.resolve(locale), true);
        self.toasts.push(toast, Instant::now());
    }

    fn copy_bulk_urls(&mut self, ctx: &Context, urls: Vec<String>) {
        ctx.copy_text(urls.join("\n"));
        let toast = card_actions::bulk_urls_copied_toast(urls.len(), true);
        self.toasts.push(toast, Instant::now());
    }

    /// Drops an account of `platform_id` from its folders and shortcuts,
    /// and from the grid when that platform's tab shows.
    fn remove_account(&mut self, platform_id: &str, account_id: &str) {
        if let Some(b) = self.booted.as_mut() {
            if b.nav.active_tab == platform_id {
                b.accounts
                    .remove_account(&mut b.stores, platform_id, account_id);
            } else {
                b.stores.forget_account(account_id, platform_id);
            }
            super::shortcuts::edit_shortcuts(&mut b.stores, |s| {
                s.remove_account(platform_id, account_id)
            });
        }
    }

    /// Cancels the active tab's add-account setup.
    pub(super) fn cancel_add_flow(&mut self) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let tab = b.nav.active_tab.clone();
        b.accounts.cancel_add_flow(&self.jobs, &tab);
    }

    /// Cancels the active tab's setup unless it is for `account_id` on
    /// `platform_id`.
    fn cancel_add_flow_if_conflicting(&mut self, platform_id: &str, account_id: Option<&str>) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let tab = b.nav.active_tab.clone();
        b.accounts
            .cancel_add_flow_if_conflicting(&self.jobs, &tab, platform_id, account_id);
    }

    /// A menu task on the job pool, with the active tab's adapter.
    /// `close_game`: the user agreed to close the running Steam game. False
    /// when it did not start.
    pub(super) fn run_platform_task(&mut self, task: PlatformTask, close_game: CloseGame) -> bool {
        let Some(b) = self.booted.as_ref() else {
            return false;
        };
        let Some(adapter) = b.accounts.registry.adapter(&b.nav.active_tab) else {
            return false;
        };
        if let PlatformTask::Forget {
            platform_id,
            account_id,
            toast,
        } = &task
        {
            let forget = Forget {
                platform: platform_id.clone(),
                account: account_id.clone(),
                text: toast.clone(),
                adapter,
                task,
                close_game,
            };
            self.request_forget(forget);
            return true;
        }
        let platform = match &task {
            PlatformTask::SteamOpenClient { .. }
            | PlatformTask::SteamSwitchMode { .. }
            | PlatformTask::SteamRunGame { .. } => Some("steam"),
            PlatformTask::RiotRunGame { .. } | PlatformTask::RiotOpenClient { .. } => Some("riot"),
            // Signed in or not: the account may be the next one switched to.
            PlatformTask::RestorePreviousSession { .. } => Some(b.nav.active_tab.as_str()),
            _ => None,
        }
        .map(String::from);
        if platform.is_some() && self.refuse_while_switching() {
            return false;
        }
        let (again, game) = (task.clone(), close_game.clone());
        if self.after_tab_forgets(&task.accounts(), move |app, _| {
            app.run_platform_task(again, game);
        }) {
            return true;
        }
        let account_id = match &task {
            PlatformTask::RiotOpenClient { profile_id, .. } => Some(profile_id.clone()),
            PlatformTask::RestorePreviousSession { account_id, .. } => Some(account_id.clone()),
            _ => None,
        };
        let Some(settings) = self.booted.as_ref().map(|b| b.stores.settings().clone()) else {
            return false;
        };
        let job = self
            .jobs
            .run(move |backend| adapter.run_task(&task, backend, &settings, &close_game));
        if let Some(platform) = platform {
            self.menu_switch = Some(MenuSwitch {
                platform,
                account_id,
                job,
            });
        } else {
            self.task_jobs.push(job);
        }
        true
    }

    /// The adapter's account label set on the job pool.
    fn rename_account(&mut self, platform_id: &str, account_id: String, label: String) {
        let Some(adapter) = self
            .booted
            .as_ref()
            .and_then(|b| b.accounts.registry.adapter(platform_id))
        else {
            return;
        };
        let job = self
            .jobs
            .run(move |backend| rename_account_blocking(backend, &adapter, &account_id, &label));
        self.rename_jobs.push(job);
    }

    /// Lands finished menu tasks and renames, each task's effects in the
    /// order it reported them.
    pub(super) fn pump_tasks(&mut self, ctx: &Context) {
        let mut outcomes = take_finished(&mut self.task_jobs);
        let mut switched = None;
        if let Some(mut switch) = self.menu_switch.take() {
            match switch.job.poll() {
                Poll::Waiting => self.menu_switch = Some(switch),
                Poll::Ready(mut outcome) => {
                    // The reload below is this tab's, whatever the task asks.
                    outcome
                        .effects
                        .retain(|effect| !matches!(effect, TaskEffect::RefreshAccounts));
                    outcomes.push(outcome);
                    switched = Some(switch.platform);
                }
                Poll::Gone => switched = Some(switch.platform),
            }
        }
        let renames = take_finished(&mut self.rename_jobs);
        if let Some(mut job) = self.logs_job.take() {
            match job.poll() {
                Poll::Waiting => self.logs_job = Some(job),
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(_)) | Poll::Gone => {
                    let text = Text::key("settings.openLogsFailed");
                    self.toasts
                        .push(Toast::new(text, ToastKind::Error), Instant::now());
                }
            }
        }
        for effect in outcomes.into_iter().flat_map(|o| o.effects) {
            self.apply_task_effect(ctx, effect);
        }
        if let Some(platform) = switched {
            self.reconcile_active(&platform);
        }
        for result in renames {
            self.apply_effects(ctx, finish_rename_account(result));
        }
    }

    /// What a finished menu task asks of the app.
    pub(super) fn apply_task_effect(&mut self, ctx: &Context, effect: TaskEffect) {
        match effect {
            TaskEffect::Toast(text) => {
                self.toasts
                    .add(text, AddToastOptions::default(), Instant::now());
            }
            TaskEffect::RefreshAccounts => {
                self.load_accounts(load_options(true, false, false, false));
            }
            TaskEffect::OpenConfirm(request) => {
                let effects = self.dialogs.open_task_confirm(&request);
                self.apply_effects(ctx, effects);
            }
            TaskEffect::RemoveAccount {
                platform_id,
                account_id,
            } => self.remove_account(&platform_id, &account_id),
            TaskEffect::SetDefaultGame { steam_id, game } => {
                if let Some(b) = self.booted.as_mut() {
                    b.stores.set_default_game(&steam_id, &game);
                }
            }
            TaskEffect::ClearDefaultGame { steam_id } => {
                if let Some(b) = self.booted.as_mut() {
                    b.stores.clear_default_game(&steam_id);
                }
            }
            // The backend refused the call behind the PIN: raise the lock.
            TaskEffect::PinLocked => {
                if let Some(b) = self.booted.as_mut() {
                    b.secure.handle_backend_locked();
                }
            }
            TaskEffect::SteamGameRunning { game, task } => {
                if !self.ask_to_quit_game(ctx, &game, Held::Task(task)) {
                    self.report_running_game(&game);
                }
            }
        }
    }

    /// Switches to `account` on the active tab, refused while a persona
    /// switch runs; the outcome comes back from the loader. False when it
    /// did not start.
    pub(super) fn switch_account(&mut self, account: &PlatformAccount) -> bool {
        self.start_account_switch(account, CloseGame::NO)
    }

    /// [`Self::switch_account`]. `close_game`: the user agreed to close the
    /// running Steam game.
    pub(super) fn start_account_switch(
        &mut self,
        account: &PlatformAccount,
        close_game: CloseGame,
    ) -> bool {
        if self.refuse_while_switching() {
            return false;
        }
        let (again, game) = (account.clone(), close_game.clone());
        if self.after_tab_forgets(&[&account.id], move |app, _| {
            app.start_account_switch(&again, game);
        }) {
            return true;
        }
        let Some(b) = self.booted.as_mut() else {
            return false;
        };
        let persona_switching = b.personas.switching();
        let tab = b.nav.active_tab.clone();
        b.accounts.switch(
            &self.jobs,
            &mut b.stores,
            &tab,
            account,
            persona_switching,
            close_game,
        )
    }

    /// A failed switch: its cause, then what fixes it. A missing client leads
    /// to its location, as for an add; anything else to a retry and the logs.
    pub(super) fn switch_failed_toast(
        &mut self,
        toast: accshift_app::accounts::Toast,
        retry: String,
    ) {
        if toast.text.key_str() == Some(CLIENT_MISSING_KEY) {
            self.recovery_toast(toast, "settings.platforms", "platforms".into());
            return;
        }
        let action = toasts::ToastAction {
            label: Text::key("common.retry"),
            id: retry,
        };
        self.toasts.add(
            toast.text,
            AddToastOptions {
                kind: toast.kind.into(),
                action: Some(action),
                logs: true,
                duration: toasts::DurationRequest::Sticky,
            },
            Instant::now(),
        );
    }

    pub(super) fn recovery_toast(
        &mut self,
        toast: accshift_app::accounts::Toast,
        key: &str,
        id: String,
    ) {
        self.toasts.add(
            toast.text,
            AddToastOptions {
                kind: toast.kind.into(),
                action: Some(toasts::ToastAction {
                    label: Text::key(key),
                    id,
                }),
                logs: false,
                duration: toasts::DurationRequest::Sticky,
            },
            Instant::now(),
        );
    }

    /// What the account loader's outcomes ask of the app: its toasts, and
    /// minimizing the window after a successful switch when the setting asks.
    /// A finished switch also answers the deep link that ran it;
    /// `Accounts::update` starts the add flow from `AddFlowStarted` itself.
    pub(super) fn apply_loading_events(&mut self, ctx: &Context, events: Vec<LoadingEvent>) {
        for event in events {
            match event {
                LoadingEvent::AddFailed {
                    platform_id,
                    roblox_reconnect_id,
                    toast,
                } => {
                    if toast.text.key_str() == Some(CLIENT_MISSING_KEY) {
                        self.recovery_toast(toast, "settings.platforms", "platforms".into());
                    } else if let Some(id) = roblox_reconnect_id {
                        self.recovery_toast(
                            toast,
                            "common.retry",
                            format!("roblox-reconnect:{id}"),
                        );
                    } else {
                        self.recovery_toast(toast, "common.retry", format!("add:{platform_id}"));
                    }
                }
                LoadingEvent::AddGameRunning(game) => {
                    if !self.ask_to_quit_game(ctx, &game, Held::AddAccount) {
                        self.report_running_game(&game);
                    }
                }
                LoadingEvent::Toast(toast) => {
                    self.toasts.push(toast, Instant::now());
                }
                LoadingEvent::StickyToast(toast) => {
                    self.toasts.push_sticky(toast, Instant::now());
                }
                LoadingEvent::DismissToast(text) => self.toasts.remove_text(&text),
                LoadingEvent::MinimizeWindow => self.apply_one(ctx, Action::Minimize),
                LoadingEvent::SwitchFinished(report) => {
                    // The grid that started it is gone, but its tab may show
                    // again, loaded before the switch ended.
                    if !report.applied {
                        self.reconcile_active(&report.platform_id);
                    }
                    self.deep_link_switch_finished(ctx, report);
                }
                LoadingEvent::AddFlowStarted { .. }
                | LoadingEvent::AccountsLoaded { .. }
                | LoadingEvent::Cs2Check { .. } => {}
            }
        }
    }

    /// What the add flow asks of the app: its toasts, the rename prompt once
    /// a setup added an account, and account reloads.
    pub(super) fn apply_add_flow_events(&mut self, events: Vec<AddFlowEvent>) {
        for event in events {
            match event {
                AddFlowEvent::Toast(toast) => {
                    self.toasts.push(toast, Instant::now());
                }
                AddFlowEvent::StickyToast(toast) => {
                    self.toasts.push_sticky(toast, Instant::now());
                }
                AddFlowEvent::AccountAdded {
                    platform_id,
                    account_id,
                    display_name,
                } => {
                    if let Some(b) = self.booted.as_ref() {
                        self.dialogs.prompt_rename_new_account(
                            &b.accounts.registry,
                            &platform_id,
                            &account_id,
                            display_name.as_deref(),
                        );
                    }
                }
                AddFlowEvent::LoadAccounts(options) => self.load_accounts(options),
            }
        }
    }

    /// Setup actions: resume the check, cancel or copy a Roblox login code.
    pub(super) fn apply_setup_chip(&mut self, ctx: &Context, section: usize, chip: usize) {
        let Some(action) = self.booted.as_ref().and_then(|b| {
            b.accounts
                .setup
                .as_ref()
                .and_then(|(_, extension)| extension.chip_action(section, chip))
                .cloned()
        }) else {
            return;
        };
        match action {
            SetupChipAction::Resume => {
                if let Some(b) = self.booted.as_mut() {
                    b.accounts.resume_add_flow(&self.jobs, &b.nav.active_tab);
                }
            }
            SetupChipAction::Cancel => self.cancel_add_flow(),
            SetupChipAction::CopyCode(code) => {
                self.copy_to_clipboard(ctx, code.clone(), Text::raw(code));
            }
        }
    }
}
