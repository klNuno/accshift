//! The question a running Steam game asks before anything closes it. The
//! first try stopped nothing: a yes starts the same thing again.

use accshift_core::platforms::steam::switch_params::CloseGame;
use std::time::Instant;

use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::actions::dialogs::{ConfirmConfig, ConfirmTicket};
use accshift_app::menu::PlatformTask;
use accshift_app::personas::Persona;
use accshift_app::platforms::PlatformAccount;
use accshift_app::text::Text;
use accshift_app::types::BulkEditRequest;
use egui::Context;

use super::personas::switching_platform;
use super::{AppModel, Booted};

/// What a running game held back.
pub(super) enum Held {
    Account(PlatformAccount),
    Task(PlatformTask),
    /// The persona with its Steam step alone.
    Persona(Persona),
    /// The edit as it was refused.
    BulkEdit(BulkEditRequest),
    AddAccount,
}

impl Held {
    /// Whether it can start again from what the app shows now.
    fn in_place(&self, b: &Booted) -> bool {
        match self {
            Held::Persona(_) => true,
            Held::Account(_) | Held::Task(_) | Held::AddAccount => b.nav.active_tab == "steam",
            Held::BulkEdit(_) => b.bulk.is_open(),
        }
    }

    fn question(&self, b: &Booted, game: &str) -> Text {
        let account = match self {
            Held::BulkEdit(_) => {
                return Text::with("dialog.closeGameBulkMessage", [("game", game)]);
            }
            Held::Account(account) => super::deep_link::account_label(account),
            Held::Persona(persona) => persona.name.clone(),
            Held::Task(
                PlatformTask::SteamOpenClient {
                    username, steam_id, ..
                }
                | PlatformTask::SteamSwitchMode {
                    username, steam_id, ..
                }
                | PlatformTask::SteamRunGame {
                    username, steam_id, ..
                },
            ) => b
                .accounts
                .loading
                .loader
                .account(steam_id)
                .map_or_else(|| username.clone(), super::deep_link::account_label),
            // They switch to no account.
            Held::AddAccount | Held::Task(_) => {
                return Text::with("dialog.closeGameContinueMessage", [("game", game)]);
            }
        };
        Text::with(
            "dialog.closeGameMessage",
            [("game", game), ("account", account.as_str())],
        )
    }
}

/// The question in flight: its ticket, the game and what waits for it.
pub(super) type Pending = Option<(ConfirmTicket, String, Held)>;

impl AppModel {
    /// Asks whether to quit `game` for what it held back. False when no
    /// dialog can ask now: the refusal is the caller's to report.
    pub(super) fn ask_to_quit_game(&mut self, ctx: &Context, game: &str, held: Held) -> bool {
        let Some(b) = self.booted.as_ref() else {
            return false;
        };
        if !held.in_place(b)
            || b.secure.is_pin_locked()
            || self.dialogs.confirm_dialog().is_some()
            || self.dialogs.input_dialog().is_some()
        {
            return false;
        }
        let mut effects = Vec::new();
        let ticket = self.dialogs.request_confirm(
            ConfirmConfig {
                title: Text::key("dialog.closeGameTitle"),
                message: held.question(b, game),
                confirm_label: Some(Text::key("dialog.closeGameConfirm")),
                confirm_color: None,
            },
            &mut effects,
        );
        self.running_game = Some((ticket, game.to_string(), held));
        self.undo.refused.clear();
        self.apply_effects(ctx, effects);
        true
    }

    /// A settled confirm: starts what the game held back, on a yes.
    pub(super) fn settle_running_game(
        &mut self,
        ctx: &Context,
        ticket: ConfirmTicket,
        allowed: bool,
    ) {
        let Some((_, game, held)) = self
            .running_game
            .take_if(|(pending, ..)| *pending == ticket)
        else {
            return;
        };
        if !allowed {
            self.settle_link_game(ctx, false);
            return;
        }
        self.start_held(ctx, game, held);
    }

    /// Starts what `game` held back, once no forget runs.
    fn start_held(&mut self, ctx: &Context, game: String, held: Held) {
        if self.undo.forgetting() {
            self.after_forgets(move |app, ctx| app.start_held(ctx, game, held));
            return;
        }
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        // Another game may have started since the question.
        let close_game = CloseGame::Only(game.clone());
        let started = held.in_place(b)
            && match held {
                Held::Account(account) => self.start_account_switch(&account, close_game),
                Held::Task(task) => self.run_platform_task(task, close_game),
                Held::AddAccount => {
                    b.accounts
                        .add_account(&self.jobs, &mut b.stores, "steam", close_game)
                }
                Held::Persona(persona) => {
                    self.menu_switch.is_none()
                        && switching_platform(b).is_none()
                        && b.personas.start_closing_game(
                            &self.jobs,
                            &b.accounts.registry,
                            b.accounts.runtime_os,
                            b.stores.settings(),
                            persona,
                            close_game,
                        )
                }
                Held::BulkEdit(edit) => {
                    let current = b.accounts.loading.loader.current_account_id();
                    b.bulk
                        .apply_closing_game(&self.jobs, edit, close_game, current)
                }
            };
        self.settle_link_game(ctx, started);
        if !started {
            self.report_running_game(&game);
        }
    }

    /// The refusal as a toast, where the question cannot be asked.
    pub(super) fn report_running_game(&mut self, game: &str) {
        self.undo.refused.clear();
        self.toasts.push_sticky(
            Toast::new(
                Text::with("toast.switchSteamGame", [("game", game)]),
                ToastKind::Error,
            ),
            Instant::now(),
        );
    }
}
