//! The "Undo" of a deletion. The toast that announces it carries the button,
//! and the toast leaving the screen is the end of the offer: one clock, which
//! the pointer over the toast stops.
//!
//! - A folder is deleted and saved at once: the offer holds what puts it back.
//! - An account is only hidden while the offer stands. Its forget runs once,
//!   when the offer ends: with its toast, another deletion, an operation on
//!   its platform, a backup, the PIN lock or the window closing. It waits for
//!   the operation that holds the launchers, and the next one waits for it
//!   ([`AppModel::after_forgets`]).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use accshift_app::actions::toasts::{AddToastOptions, DurationRequest, ToastAction};
use accshift_app::error::BackendResult;
use accshift_app::folders::DeletedFolder;
use accshift_app::jobs::{Pending, Poll};
use accshift_app::lifecycle::deep_link::DeepLinkAnswer;
use accshift_app::menu::{PlatformTask, TaskEffect, TaskOutcome};
use accshift_app::platforms::PlatformAdapter;
use accshift_app::text::Text;
use accshift_core::platforms::steam::switch_params::CloseGame;
use egui::Context;

use super::personas::switching_platform;
use super::running_game::Held;
use super::{AppModel, Booted};

/// How long a deletion can be undone.
const UNDO_MS: u64 = 10_000;

/// Between two looks at the operation a closing window waits for.
const LANDING_POLL: Duration = Duration::from_millis(10);

/// An operation to start once no forget runs.
type Waiting = Box<dyn FnOnce(&mut AppModel, &Context)>;

/// The deletion the user can still undo, one at a time, and the forgets that
/// follow.
#[derive(Default)]
pub(super) struct Undo {
    offered: Option<Offer>,
    /// The forgets that ask Steam for a running game before their card goes.
    probes: Vec<(Forget, Pending<BackendResult<Option<String>>>)>,
    /// The accounts being forgotten, the first by `job`.
    forgets: VecDeque<Forget>,
    job: Option<Pending<TaskOutcome>>,
    /// What waits for them, the last thing asked for.
    waiting: Option<Waiting>,
    /// The forgets a running game refused, with its name, until it is told.
    pub(super) refused: Vec<(String, PlatformTask)>,
}

struct Offer {
    toast: u64,
    deletion: Deletion,
}

enum Deletion {
    /// Gone from the stores already: what puts it back.
    Folder(DeletedFolder),
    Account(Forget),
}

/// An account to forget. Hidden from the offer on, whole until the task ran.
pub(super) struct Forget {
    pub(super) platform: String,
    pub(super) account: String,
    /// What the toast says.
    pub(super) text: Text,
    pub(super) task: PlatformTask,
    pub(super) adapter: Arc<PlatformAdapter>,
    pub(super) close_game: CloseGame,
}

impl Undo {
    fn offered_forget(&self) -> Option<&Forget> {
        match &self.offered.as_ref()?.deletion {
            Deletion::Account(forget) => Some(forget),
            Deletion::Folder(_) => None,
        }
    }

    /// A forget is under way, or still asks Steam for a game.
    pub(super) fn forgetting(&self) -> bool {
        !self.forgets.is_empty() || !self.probes.is_empty()
    }

    /// An operation waits for the forgets to end.
    pub(super) fn operation_waits(&self) -> bool {
        self.waiting.is_some()
    }

    /// The backend must still accept a forget: it cannot lock yet.
    pub(super) fn needs_backend(&self) -> bool {
        self.forgetting() || self.offered_forget().is_some()
    }

    /// The accounts the app shows nowhere, as platform and account ids.
    fn hidden(&self) -> Vec<(String, String)> {
        let hidden = self.forgets.iter().chain(self.offered_forget());
        hidden
            .map(|forget| (forget.platform.clone(), forget.account.clone()))
            .collect()
    }
}

impl AppModel {
    /// A folder was deleted, and saved without waiting.
    pub(super) fn offer_folder_undo(&mut self, deleted: DeletedFolder) {
        let text = Text::with("toast.folderDeleted", [("name", deleted.name())]);
        self.offer_undo(text, Deletion::Folder(deleted));
    }

    /// The user agreed to forget an account. Steam is asked for a running
    /// game first, unless they agreed to quit one: the question comes before
    /// the card goes, not at the end of the offer.
    pub(super) fn request_forget(&mut self, forget: Forget) {
        if forget.platform == "steam" && forget.close_game == CloseGame::NO {
            let job = self.jobs.run(|backend| backend.steam_running_game());
            self.undo.probes.push((forget, job));
        } else {
            self.offer_forget(forget);
        }
    }

    fn offer_forget(&mut self, forget: Forget) {
        if let Some(b) = self.booted.as_mut() {
            if b.nav.active_tab == forget.platform && b.bulk.is_selected(&forget.account) {
                b.bulk.toggle_account(&forget.account);
            }
        }
        self.offer_undo(forget.text.clone(), Deletion::Account(forget));
        self.sync_hidden();
    }

    fn offer_undo(&mut self, text: Text, deletion: Deletion) {
        self.end_undo_offer();
        let action = ToastAction {
            label: Text::key("common.undo"),
            id: "undo".into(),
        };
        let options = AddToastOptions {
            duration: DurationRequest::Ms(UNDO_MS),
            action: Some(action),
            ..AddToastOptions::default()
        };
        let toast = self.toasts.add(text, options, Instant::now());
        self.undo.offered = Some(Offer { toast, deletion });
    }

    /// Settles the deletion as done, its toast gone with the button.
    pub(super) fn end_undo_offer(&mut self) {
        let Some(offer) = self.undo.offered.take() else {
            return;
        };
        self.toasts.remove(offer.toast);
        if let Deletion::Account(forget) = offer.deletion {
            self.undo.forgets.push_back(forget);
            self.run_next_forget();
        }
    }

    /// The offer ends with its toast, whatever took it off the screen, and
    /// before the PIN lock. The operations of this frame have landed: what
    /// they held back goes on.
    pub(super) fn tick_undo(&mut self, ctx: &Context) {
        if self.backup.restart_needed() {
            self.drop_forgets();
            return;
        }
        let locked = self
            .booted
            .as_ref()
            .is_some_and(|b| b.secure.is_pin_locked());
        let offer = self.undo.offered.as_ref();
        if offer.is_some_and(|offer| locked || self.toasts.get(offer.toast).is_none()) {
            self.end_undo_offer();
        }
        self.run_next_forget();
        self.tell_refusals(ctx);
    }

    /// Tells which game stopped a forget. The operation or the switch that
    /// waited for it runs by now: its own question about the game replaces
    /// this one.
    fn tell_refusals(&mut self, ctx: &Context) {
        if self.undo.forgetting() || self.launchers_busy() {
            return;
        }
        for (game, task) in std::mem::take(&mut self.undo.refused) {
            if !self.ask_to_quit_game(ctx, &game, Held::Task(task)) {
                self.report_running_game(&game);
            }
        }
    }

    /// An operation that holds the launchers runs, on any tab: a forget
    /// started now would give up before it ends.
    fn launchers_busy(&self) -> bool {
        let busy = |b: &Booted| {
            switching_platform(b).is_some()
                || b.personas.switching()
                || b.accounts.add_settling()
                || b.bulk.is_busy()
        };
        self.menu_switch.is_some()
            || !self.task_jobs.is_empty()
            || self.booted.as_ref().is_some_and(busy)
    }

    /// The restored files are not the ones the user deleted from.
    fn drop_forgets(&mut self) {
        if !self.undo.needs_backend() {
            return;
        }
        if let Some(offer) = self.undo.offered.take() {
            self.toasts.remove(offer.toast);
        }
        self.undo.probes.clear();
        self.undo.forgets.clear();
        self.undo.refused.clear();
        self.undo.job = None;
        self.sync_hidden();
    }

    /// The click on a toast's button, when it is the "Undo" one.
    pub(super) fn undo_clicked(&mut self, toast: u64) -> bool {
        let Some(offer) = self.undo.offered.take_if(|offer| offer.toast == toast) else {
            return false;
        };
        let folder = matches!(offer.deletion, Deletion::Folder(_));
        // The stores belong to the backup until it is over.
        if folder && (self.backup.holds_writes() || self.backup.restart_needed()) {
            self.undo.offered = Some(offer);
            return true;
        }
        self.toasts.remove(toast);
        if let Deletion::Folder(deleted) = offer.deletion {
            if let Some(b) = self.booted.as_mut() {
                b.stores.restore_folder(&deleted);
            }
            self.refresh_current_items();
        } else {
            self.sync_hidden();
        }
        true
    }

    /// An operation is about to run on `accounts` of `platform`: it undoes the
    /// forget of one of them, and starts the one of another account there.
    pub(super) fn settle_forget(&mut self, platform: &str, accounts: &[&str]) {
        let named = |forget: &Forget| {
            forget.platform == platform && accounts.contains(&forget.account.as_str())
        };
        self.undo.probes.retain(|(forget, _)| !named(forget));
        let forget = self.undo.offered_forget();
        let Some(forget) = forget.filter(|forget| forget.platform == platform) else {
            return;
        };
        if !named(forget) {
            self.end_undo_offer();
        } else if let Some(offer) = self.undo.offered.take() {
            self.toasts.remove(offer.toast);
            self.sync_hidden();
        }
    }

    /// Whether an operation must wait for a forget under way: `then` starts
    /// it again once none runs. The newest operation drops the one before.
    pub(super) fn after_forgets(
        &mut self,
        then: impl FnOnce(&mut AppModel, &Context) + 'static,
    ) -> bool {
        let waits = self.undo.forgetting();
        self.undo.waiting = waits.then(|| Box::new(then) as Waiting);
        waits
    }

    /// [`Self::settle_forget`] then [`Self::after_forgets`] for what runs on
    /// the active tab; a tab left meanwhile drops it.
    pub(super) fn after_tab_forgets(
        &mut self,
        accounts: &[&str],
        then: impl FnOnce(&mut AppModel, &Context) + 'static,
    ) -> bool {
        let Some(tab) = self.booted.as_ref().map(|b| b.nav.active_tab.clone()) else {
            return false;
        };
        self.settle_forget(&tab, accounts);
        self.after_forgets(move |app, ctx| {
            if app.booted().is_some_and(|b| b.nav.active_tab == tab) {
                then(app, ctx);
            }
        })
    }

    /// A newer switch replaces what waited.
    pub(super) fn drop_waiting_operation(&mut self) {
        self.undo.waiting = None;
    }

    fn run_next_forget(&mut self) {
        // The files are being copied or replaced.
        if self.undo.job.is_some() || self.backup.copies_files() || self.launchers_busy() {
            return;
        }
        let (Some(forget), Some(b)) = (self.undo.forgets.front(), self.booted.as_ref()) else {
            return;
        };
        let settings = b.stores.settings().clone();
        let adapter = Arc::clone(&forget.adapter);
        let (task, close_game) = (forget.task.clone(), forget.close_game.clone());
        let run = move |backend: &dyn accshift_app::backend::Backend| {
            adapter.run_task(&task, backend, &settings, &close_game)
        };
        self.undo.job = Some(self.jobs.run(run));
    }

    /// Lands what Steam answered and the forget under way, then starts what
    /// comes next.
    pub(super) fn pump_forgets(&mut self, ctx: &Context) {
        // The newer of the two: a switch drops the operation it replaces.
        if self.undo.waiting.is_some() && self.waiting_switch.take().is_some() {
            self.waiting_link_dropped(ctx, DeepLinkAnswer::Dropped);
        }
        for (forget, mut job) in std::mem::take(&mut self.undo.probes) {
            let game = match job.poll() {
                Poll::Waiting => {
                    self.undo.probes.push((forget, job));
                    continue;
                }
                Poll::Ready(game) => game.ok().flatten(),
                Poll::Gone => None,
            };
            match game {
                Some(game) => self.undo.refused.push((game, forget.task)),
                // Or unknown: the forget itself refuses to close a game.
                None => self.offer_forget(forget),
            }
        }
        if let Some(mut job) = self.undo.job.take() {
            match job.poll() {
                Poll::Waiting => self.undo.job = Some(job),
                Poll::Ready(outcome) => self.land_forget(ctx, outcome),
                Poll::Gone => self.land_forget(ctx, TaskOutcome::default()),
            }
        }
        self.run_next_forget();
        if self.undo.forgetting() {
            return;
        }
        if let Some(run) = self.undo.waiting.take() {
            let locked = self
                .booted
                .as_ref()
                .is_none_or(|b| b.secure.is_pin_locked());
            if !locked && !self.backup.restart_needed() {
                run(self, ctx);
            }
        }
    }

    /// The first forget ended. A failed one shows its account again.
    fn land_forget(&mut self, ctx: &Context, outcome: TaskOutcome) {
        let Some(forget) = self.undo.forgets.pop_front() else {
            return;
        };
        let is_removal = |effect: &TaskEffect| matches!(effect, TaskEffect::RemoveAccount { .. });
        let forgotten = outcome.effects.iter().any(is_removal);
        for effect in outcome.effects {
            match effect {
                // It came with the offer.
                TaskEffect::Toast(_) if forgotten => {}
                TaskEffect::SteamGameRunning { game, task } => {
                    self.undo.refused.push((game, task));
                }
                effect => self.apply_task_effect(ctx, effect),
            }
        }
        if forgotten {
            self.drop_from_lists(&forget.platform, &forget.account);
        }
        self.sync_hidden();
        let reading = |b: &Booted| b.accounts.loading.loader.loading();
        if forgotten && self.booted.as_ref().is_some_and(reading) {
            // That read may still list the account: a new one replaces it.
            self.reconcile_active(&forget.platform);
        }
    }

    /// The lists read before the account was forgotten, which the removal
    /// from the stores and the grid leaves alone.
    fn drop_from_lists(&mut self, platform: &str, account: &str) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        b.accounts.palette_lists.forget(platform, account);
        self.shortcuts.forget_listed(platform, account);
        if let Some(panel) = self.personas.panel.as_mut() {
            panel.forget_account(platform, account);
        }
    }

    fn sync_hidden(&mut self) {
        let hidden = self.undo.hidden();
        if let Some(b) = self.booted.as_mut() {
            b.accounts.set_hidden(&b.stores, &b.nav.active_tab, hidden);
        }
    }

    /// The app is about to end: the forgets still owed run now, for `wait` at
    /// most.
    pub(super) fn finish_forgets(&mut self, wait: Duration) {
        let until = Instant::now() + wait;
        if self.backup.restart_needed() {
            self.drop_forgets();
        }
        let probes = std::mem::take(&mut self.undo.probes);
        let asked = probes.into_iter().map(|(forget, _)| forget);
        self.undo.forgets.extend(asked);
        self.end_undo_offer();
        self.undo.waiting = None;
        // Where a failure shows if the app stays open after all.
        let ctx = self.overlay_ctx.clone();
        loop {
            while self.undo.job.is_none() && self.undo.forgetting() && self.launchers_busy() {
                if Instant::now() >= until {
                    return;
                }
                std::thread::sleep(LANDING_POLL);
                self.land_operations(&ctx);
            }
            self.run_next_forget();
            let Some(mut job) = self.undo.job.take() else {
                return;
            };
            match job.poll_timeout(until.saturating_duration_since(Instant::now())) {
                Poll::Waiting => {
                    self.undo.job = Some(job);
                    return;
                }
                Poll::Ready(outcome) => self.land_forget(&ctx, outcome),
                Poll::Gone => self.land_forget(&ctx, TaskOutcome::default()),
            }
        }
    }

    /// Lands what holds the launchers, as a frame would, and starts nothing.
    fn land_operations(&mut self, ctx: &Context) {
        self.pump_tasks(ctx);
        self.tick_bulk_edit(ctx);
        if let Some(b) = self.booted.as_mut() {
            let tab = &b.nav.active_tab;
            let (events, flow_events) =
                b.accounts
                    .land_jobs(&self.jobs, &mut b.stores, tab, Instant::now());
            self.apply_loading_events(ctx, events);
            self.apply_add_flow_events(flow_events);
        }
        self.tick_personas(ctx);
    }
}
