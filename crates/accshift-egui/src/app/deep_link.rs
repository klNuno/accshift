//! Deep links: the controller of `accshift-app` ([`DeepLinkController`])
//! wired into the app. This module answers its actions
//! with the app's own: the confirm dialog, the tab change, the loads and the
//! switch.
//!
//! URLs arrive from the launch itself (a link clicked while the app was
//! closed), from a second launch and from the scenes' `deeplink` step,
//! through [`AppModel::open_urls`].
//!
//! The controller is polled once boot finished, since its view reads the
//! stores; a link that comes earlier waits for it.

use std::time::{Duration, Instant};

use accshift_app::accounts::loader::{LoadOptions, SwitchReport, SwitchStatus};
use accshift_app::accounts::loading::AccountLoading;
use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::actions::dialogs::{ConfirmConfig, ConfirmTicket};
use accshift_app::error::BackendResult;
use accshift_app::jobs::{Pending, Poll};
use accshift_app::lifecycle::deep_link::{
    DeepLinkAction, DeepLinkAnswer, DeepLinkController, DeepLinkView,
};
use accshift_app::platforms::PlatformAccount;
use accshift_app::text::Text;
use egui::Context;

use super::running_game::Held;
use super::{Action, AppModel, SwitchStart};

mod deck;

/// What the controller's last action waits for.
enum Waiting {
    /// The accounts of one platform.
    PlatformAccounts(Pending<BackendResult<Vec<PlatformAccount>>>),
    /// A silent reload of the visible tab: answered once no load is in
    /// flight, whether it landed or failed.
    Reload,
    /// The switch confirm: the confirm dialog's ticket.
    Confirm(ConfirmTicket),
    /// The operation id, unique across tabs even for identical account ids.
    Switch(u64),
    /// A switch that has not started: an add still holds the launcher.
    Queued,
    /// The answer to the question about the game that held the switch back.
    QuitGame,
}

/// The controller and what it waits for.
#[derive(Default)]
pub(super) struct DeepLinks {
    pub(super) controller: DeepLinkController,
    waiting: Option<Waiting>,
    verification: Option<deck::Verification>,
    /// What each key was told.
    #[cfg(test)]
    pub(super) replies: Vec<accshift_app::lifecycle::deep_link::DeckResult>,
}

impl DeepLinks {
    /// The controller, started.
    pub(super) fn started() -> Self {
        let mut links = Self::default();
        links.controller.start();
        links
    }
}

/// How often a busy controller is polled for its timeouts and waits (boot,
/// the loader).
const POLL_EVERY: Duration = Duration::from_millis(100);

/// `account.displayName || account.username || account.id`.
pub(super) fn account_label(account: &PlatformAccount) -> String {
    [&account.display_name, &account.username, &account.id]
        .into_iter()
        .find(|value| !value.is_empty())
        .cloned()
        .unwrap_or_default()
}

/// What the controller is answered with, or why it stops.
enum Step {
    Answer(DeepLinkAnswer),
    /// The work in flight failed.
    Fail,
}

impl AppModel {
    /// Hands each URL to the controller.
    pub fn open_urls(&mut self, ctx: &Context, urls: &[String]) {
        self.deep_links.controller.on_urls(urls, Instant::now());
        ctx.request_repaint();
    }

    /// Settles what the last action waits for, then lets the controller go
    /// as far as the app allows. Once per frame, after the loaders ran.
    pub(super) fn tick_deep_links(&mut self, ctx: &Context) {
        self.tick_deck_verification();
        let step = match self.deep_links.waiting.take() {
            None => None,
            Some(Waiting::PlatformAccounts(mut job)) => match job.poll() {
                Poll::Waiting => {
                    self.deep_links.waiting = Some(Waiting::PlatformAccounts(job));
                    return;
                }
                Poll::Ready(Ok(accounts)) => {
                    Some(Step::Answer(DeepLinkAnswer::PlatformAccounts(accounts)))
                }
                Poll::Ready(Err(_)) | Poll::Gone => Some(Step::Fail),
            },
            Some(Waiting::Reload) => {
                let loading = self
                    .booted
                    .as_ref()
                    .is_some_and(|b| b.accounts.loading.loads_in_flight());
                if loading {
                    self.deep_links.waiting = Some(Waiting::Reload);
                    return;
                }
                Some(Step::Answer(DeepLinkAnswer::AccountsLoaded))
            }
            // The yes was waiting for a forget, and got dropped.
            Some(Waiting::QuitGame)
                if self.running_game.is_none() && !self.undo.operation_waits() =>
            {
                self.link_switch_started(ctx, SwitchStart::Refused);
                return;
            }
            // The dialog and the loader answer these.
            Some(waiting) => {
                self.deep_links.waiting = Some(waiting);
                return;
            }
        };
        match step {
            Some(step) => self.step_deep_link(ctx, step),
            None => {
                if !self.deep_links.controller.is_busy() {
                    return;
                }
                let now = Instant::now();
                let actions =
                    self.with_deep_link_view(|controller, view| controller.poll(view, now));
                self.apply_deep_link_actions(ctx, actions);
            }
        }
        if self.deep_links.controller.is_busy() && self.deep_links.waiting.is_none() {
            ctx.request_repaint_after(POLL_EVERY);
        }
    }

    /// A settled confirm: the switch confirm's answer, when it asked.
    pub(super) fn settle_deep_link_confirm(
        &mut self,
        ctx: &Context,
        ticket: ConfirmTicket,
        allowed: bool,
    ) {
        if !matches!(&self.deep_links.waiting, Some(Waiting::Confirm(pending)) if *pending == ticket)
        {
            return;
        }
        self.deep_links.waiting = None;
        self.step_deep_link(ctx, Step::Answer(DeepLinkAnswer::Confirmed(allowed)));
    }

    /// A finished switch: the switch's answer, when it ran it.
    pub(super) fn deep_link_switch_finished(&mut self, ctx: &Context, report: SwitchReport) {
        let linked =
            matches!(self.deep_links.waiting, Some(Waiting::Switch(id)) if id == report.switch_id);
        let switched = report.status == SwitchStatus::Switched;
        if report.platform_id == "steam" {
            self.cancel_deck_verification();
        }
        // A visible grid marks success itself. For links the controller
        // supplies the success message, including after a tab change.
        let running_game = match &report.status {
            SwitchStatus::GameRunning(game) => Some(game.clone()),
            _ => None,
        };
        if running_game.is_none() && (!switched || (!linked && !report.applied)) {
            if let Some(toast) = report.feedback.clone() {
                if matches!(report.status, SwitchStatus::Failed(_)) {
                    let retry = format!("switch:{}:{}", report.platform_id, report.account_id);
                    self.switch_failed_toast(toast, retry);
                } else {
                    self.toasts.push_sticky(toast, Instant::now());
                }
            }
        }
        let asked = running_game.as_ref().is_some_and(|game| {
            let account = self
                .booted
                .as_ref()
                .and_then(|b| b.accounts.loading.loader.account(&report.account_id))
                .cloned();
            account.is_some_and(|account| self.ask_to_quit_game(ctx, game, Held::Account(account)))
        });
        if linked && asked {
            self.deep_links.waiting = Some(Waiting::QuitGame);
        } else if linked {
            self.deep_links.waiting = None;
            let answer = match report.status {
                SwitchStatus::Locked => DeepLinkAnswer::Locked,
                SwitchStatus::NotStarted => DeepLinkAnswer::NotStarted,
                SwitchStatus::SignInRequired => DeepLinkAnswer::SignInRequired,
                _ => DeepLinkAnswer::Switched(switched),
            };
            self.step_deep_link(ctx, Step::Answer(answer));
        }
        if running_game.is_some() && !asked {
            if let Some(toast) = report.feedback {
                self.undo.refused.clear();
                self.recovery_toast(
                    toast,
                    "common.retry",
                    format!("switch:{}:{}", report.platform_id, report.account_id),
                );
            }
        }
    }

    /// The question about a running game is settled: the link that waits for
    /// it follows the switch a yes started, or answers that there was none.
    pub(super) fn settle_link_game(&mut self, ctx: &Context, started: bool) {
        if !matches!(self.deep_links.waiting, Some(Waiting::QuitGame)) {
            return;
        }
        let start = if started {
            SwitchStart::Started
        } else {
            SwitchStart::Refused
        };
        self.link_switch_started(ctx, start);
    }

    /// Whether the switch that waits for an add answers a link or a shortcut.
    pub(super) fn link_waits_for_add(&self) -> bool {
        matches!(self.deep_links.waiting, Some(Waiting::Queued))
    }

    /// What became of the switch a link or a shortcut asked for: one that
    /// waits keeps it open.
    pub(super) fn link_switch_started(&mut self, ctx: &Context, start: SwitchStart) {
        let operation = self
            .booted
            .as_ref()
            .and_then(|b| b.accounts.loading.loader.active_switch_id());
        self.deep_links.waiting = match (start, operation) {
            (SwitchStart::Started, Some(id)) => Some(Waiting::Switch(id)),
            (SwitchStart::Waiting, _) => Some(Waiting::Queued),
            _ => None,
        };
        if self.deep_links.waiting.is_none() {
            self.step_deep_link(ctx, Step::Answer(DeepLinkAnswer::Switched(false)));
        }
    }

    /// The waiting switch will not run: answers the link that asked for it.
    pub(super) fn waiting_link_dropped(&mut self, ctx: &Context, answer: DeepLinkAnswer) {
        if self.link_waits_for_add() {
            self.deep_links.waiting = None;
            self.step_deep_link(ctx, Step::Answer(answer));
        }
    }

    fn step_deep_link(&mut self, ctx: &Context, step: Step) {
        let now = Instant::now();
        let actions = self.with_deep_link_view(|controller, view| match step {
            Step::Answer(answer) => controller.answer(answer, view, now),
            Step::Fail => controller.fail(view, now),
        });
        self.apply_deep_link_actions(ctx, actions);
    }

    /// The controller with what it reads of the app. Nothing before boot.
    fn with_deep_link_view(
        &mut self,
        run: impl FnOnce(&mut DeepLinkController, &DeepLinkView<'_>) -> Vec<DeepLinkAction>,
    ) -> Vec<DeepLinkAction> {
        let Some(b) = self.booted.as_ref() else {
            return Vec::new();
        };
        let loader = &b.accounts.loading.loader;
        let view = DeepLinkView {
            boot_ready: true,
            pin_locked: b.secure.is_pin_locked(),
            settings: b.stores.settings(),
            registry: &b.accounts.registry,
            runtime_os: b.accounts.runtime_os,
            active_tab: &b.nav.active_tab,
            loader_loading: loader.loading(),
            // A link to an account being deleted undoes the deletion.
            accounts: loader.loaded_accounts(),
        };
        run(&mut self.deep_links.controller, &view)
    }

    /// Runs the controller's actions with the app's own dialogs, loads and
    /// switch.
    fn apply_deep_link_actions(&mut self, ctx: &Context, actions: Vec<DeepLinkAction>) {
        for action in actions {
            match action {
                DeepLinkAction::Deck(action) => self.deck_action(ctx, action),
                DeepLinkAction::Toast(text) if text.key_str() == Some("toast.deepLinkSwitched") => {
                    self.toasts
                        .push_sticky(Toast::new(text, ToastKind::Success), Instant::now());
                }
                DeepLinkAction::Toast(text) => {
                    self.toasts
                        .push(Toast::new(text, ToastKind::Default), Instant::now());
                }
                DeepLinkAction::LoadPlatformAccounts(platform_id) => {
                    let job = self.booted.as_ref().and_then(|b| {
                        AccountLoading::load_platform_accounts(
                            &self.jobs,
                            &b.accounts.registry,
                            &platform_id,
                        )
                    });
                    match job {
                        Some(job) => self.deep_links.waiting = Some(Waiting::PlatformAccounts(job)),
                        // No adapter for the platform: no accounts.
                        None => self.step_deep_link(
                            ctx,
                            Step::Answer(DeepLinkAnswer::PlatformAccounts(Vec::new())),
                        ),
                    }
                }
                DeepLinkAction::LoadAccounts => {
                    if let Some(b) = self.booted.as_mut() {
                        let tab = b.nav.active_tab.clone();
                        b.accounts.load(
                            &self.jobs,
                            &mut b.stores,
                            &tab,
                            LoadOptions {
                                silent: true,
                                show_refreshed_toast: false,
                                force_refresh: false,
                                check_bans: false,
                                defer_background: true,
                            },
                        );
                    }
                    self.deep_links.waiting = Some(Waiting::Reload);
                }
                DeepLinkAction::Confirm {
                    account,
                    platform_name,
                } => {
                    let mut effects = Vec::new();
                    let ticket = self.dialogs.request_confirm(
                        ConfirmConfig {
                            title: Text::key("dialog.deepLinkSwitchTitle"),
                            message: Text::with(
                                "dialog.deepLinkSwitchMessage",
                                [
                                    ("platform", platform_name),
                                    ("account", account_label(&account)),
                                ],
                            ),
                            confirm_label: Some(Text::key("dialog.deepLinkSwitchConfirm")),
                            confirm_color: None,
                        },
                        &mut effects,
                    );
                    self.deep_links.waiting = Some(Waiting::Confirm(ticket));
                    self.apply_effects(ctx, effects);
                }
                DeepLinkAction::ChangeTab(tab) => {
                    self.apply_one(ctx, Action::TabChange(tab));
                    self.step_deep_link(ctx, Step::Answer(DeepLinkAnswer::TabChanged));
                }
                DeepLinkAction::Switch(account) => {
                    // A shortcut switches as the account's card does.
                    let start = if self.deep_links.controller.is_shortcut() {
                        self.switch_loaded_account(ctx, &account.id)
                    } else {
                        self.switch_linked_account(ctx, &account.id)
                    };
                    self.link_switch_started(ctx, start);
                }
            }
        }
    }
}
