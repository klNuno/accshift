//! The command palette's wiring: whether it is open, the command registry
//! read from the app, and its commands mapped onto the app's actions. The
//! view is `ui::components::command_palette`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use accshift_app::accounts::loader::AccountLoader;
use accshift_app::accounts::loading::AccountLoading;
use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::actions::palette::{
    fold_text, palette_commands, PaletteAction, PaletteCommand, PalettePlatform, RegistryInput,
};
use accshift_app::error::BackendResult;
use accshift_app::jobs::{Pending, Poll};
use accshift_app::platforms::PlatformAccount;
use accshift_app::stores::ViewMode;
use accshift_app::text::Text;
use egui::Context;

use super::personas::PersonasEvent;
use super::platforms::{self, RuntimeOs};
use super::{Action, AppModel, Booted};
use crate::theme::Rgba;
use crate::ui::components::command_palette::{self, PaletteView};

/// The open palette: its own state and the mount it opened as.
pub struct PaletteState {
    pub view: PaletteView,
    pub mount: u64,
}

/// The registry's commands and the colour of each one's dot.
pub struct PaletteCommands {
    pub commands: Vec<PaletteCommand>,
    pub accents: Vec<Option<Rgba>>,
    /// The platforms whose accounts are not read yet.
    pub missing: Vec<String>,
}

/// The lists read by the grid, shortcuts, personas or the palette. A cached
/// result can identify a target but cannot authorize a switch.
#[derive(Default)]
pub(super) struct PaletteLists {
    known: BTreeMap<String, Vec<PlatformAccount>>,
    /// The lists the open palette is reading.
    loads: Vec<(String, Pending<BackendResult<Vec<PlatformAccount>>>)>,
    pending: Option<(String, String)>,
}

impl PaletteLists {
    pub(super) fn remember(&mut self, platform: &str, accounts: &[PlatformAccount]) {
        self.known.insert(platform.to_owned(), accounts.to_vec());
    }

    #[cfg(test)]
    pub(super) fn reading(&self) -> bool {
        !self.loads.is_empty()
    }

    pub(super) fn leave_tab(&mut self, loader: &AccountLoader) {
        self.pending = None;
        if let Some(id) = loader.adapter_id() {
            if loader.error().is_some() {
                self.known.remove(id);
            } else if !loader.loading() || !loader.loaded_accounts().is_empty() {
                self.remember(id, loader.loaded_accounts());
            }
        }
    }

    pub(super) fn forget(&mut self, platform: &str, account: &str) {
        if let Some(accounts) = self.known.get_mut(platform) {
            accounts.retain(|known| known.id != account);
        }
    }

    /// The lists that hold an account the app hides, without it.
    fn without_hidden(&self, loader: &AccountLoader) -> BTreeMap<&str, Vec<PlatformAccount>> {
        let mut lists = BTreeMap::new();
        for (platform, _) in loader.hidden() {
            if let Some((id, accounts)) = self.known.get_key_value(platform) {
                let shown = accounts.iter().filter(|a| !loader.is_hidden(id, &a.id));
                lists.insert(id.as_str(), shown.cloned().collect());
            }
        }
        lists
    }
}

fn enabled(b: &Booted, id: &str) -> bool {
    b.stores
        .settings()
        .enabled_platforms
        .iter()
        .any(|p| p == id)
        && platforms::usable(&b.platforms, id, b.runtime_os)
}

impl Booted {
    pub(super) fn search_allowed(&self) -> bool {
        !self.secure.is_obscured() && !self.secure.is_backend_locked() && !self.streamer.active()
    }
}

impl AppModel {
    /// Opening builds a fresh palette (empty query, first
    /// row, the field focused); closing unmounts it and the field's focus
    /// goes with it.
    pub(super) fn set_palette_open(&mut self, ctx: &Context, open: bool) {
        if open == self.palette.is_some() {
            return;
        }
        if open {
            self.mounts += 1;
            self.palette = Some(PaletteState {
                view: PaletteView::new(),
                mount: self.mounts,
            });
            self.load_palette_lists();
        } else if let Some(state) = self.palette.take() {
            let input = command_palette::input_id(state.mount);
            ctx.memory_mut(|m| m.surrender_focus(input));
        }
    }

    /// Reads the accounts of the platforms no screen has read yet. A list
    /// that fails is asked again at the next opening.
    fn load_palette_lists(&mut self) {
        let Some(b) = self.booted.as_mut().filter(|b| b.search_allowed()) else {
            return;
        };
        let ids: Vec<String> = b.platforms.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            let lists = &b.accounts.palette_lists;
            if id == b.nav.active_tab
                || !enabled(b, &id)
                || lists.known.contains_key(&id)
                || lists.loads.iter().any(|(p, _)| *p == id)
            {
                continue;
            }
            let registry = &b.accounts.registry;
            let job = AccountLoading::load_platform_accounts_quietly(&self.jobs, registry, &id);
            if let Some(job) = job {
                b.accounts.palette_lists.loads.push((id, job));
            }
        }
    }

    pub(super) fn poll_palette_lists(&mut self) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let lists = &mut b.accounts.palette_lists;
        let mut read = Vec::new();
        lists.loads.retain_mut(|(id, job)| match job.poll() {
            Poll::Waiting => true,
            Poll::Ready(Ok(accounts)) => {
                read.push((id.clone(), accounts));
                false
            }
            Poll::Ready(Err(_)) | Poll::Gone => false,
        });
        for (id, accounts) in read {
            // The tab may have been read since: its own list is newer.
            if !lists.known.contains_key(&id) {
                lists.remember(&id, &accounts);
            }
        }
    }

    /// `commandRegistry.getCommands()`.
    pub(super) fn palette_commands(&self) -> PaletteCommands {
        let Some(b) = self.booted.as_ref().filter(|b| b.search_allowed()) else {
            return PaletteCommands {
                commands: Vec::new(),
                accents: Vec::new(),
                missing: Vec::new(),
            };
        };
        let os = b.runtime_os;
        let settings = b.stores.settings();
        let enabled: Vec<&super::platforms::PlatformDef> = b
            .platforms
            .iter()
            .filter(|p| settings.enabled_platforms.contains(&p.id))
            .collect();
        let loader = &b.accounts.loading.loader;
        let lists = &b.accounts.palette_lists;
        let shown = lists.without_hidden(loader);
        let enabled_defs: Vec<_> = enabled
            .iter()
            .filter_map(|p| {
                let def = b.accounts.registry.definition(&p.id)?;
                let accounts = if p.id == b.nav.active_tab {
                    Some(loader.accounts())
                } else {
                    let known = shown.get(p.id.as_str()).or_else(|| lists.known.get(&p.id));
                    known.map(Vec::as_slice)
                };
                Some(PalettePlatform { def, accounts })
            })
            .collect();
        let unavailable: BTreeSet<String> = enabled
            .iter()
            .filter(|p| !p.supports(os))
            .map(|p| p.id.clone())
            .collect();
        let first_load = loader.loading() && loader.accounts().is_empty();
        let missing = enabled_defs
            .iter()
            .filter(|p| !unavailable.contains(&p.def.id))
            .filter(|p| p.accounts.is_none() || (first_load && p.def.id == b.nav.active_tab))
            .map(|p| p.def.name.clone())
            .collect();
        let active = b.platforms.iter().find(|p| p.id == b.nav.active_tab);
        let usable = active.is_some_and(|p| p.supports(os));
        let commands = palette_commands(&RegistryInput {
            notes: Some(b.stores.account_card_notes()),
            personas: b.stores.personas(),
            current_account_id: loader.current_account_id(),
            enabled_platforms: &enabled_defs,
            unavailable_platform_ids: &unavailable,
            active_tab: &b.nav.active_tab,
            active_tab_usable: usable,
            folders: &b.stores.folders().folders,
            current_folder_id: b.accounts.navigation.current_folder_id(),
            bulk_edit_available: active.is_some_and(|p| p.bulk_edit) && usable,
            personas_enabled: settings.personas_enabled,
            update_ready: self.updates.cta().is_some(),
            view_mode: b.stores.view_mode(),
            is_mac: os == RuntimeOs::Macos,
        });
        // A tab's dot is its platform accent, drawn like the tab bar's.
        let accents = commands
            .iter()
            .map(|command| {
                command.accent.as_ref()?;
                let id = command.id.strip_prefix("nav:tab:")?;
                b.platforms.iter().find(|p| p.id == id).map(|p| p.accent)
            })
            .collect();
        PaletteCommands {
            commands,
            accents,
            missing,
        }
    }

    /// A result waits for the destination loader. A changed tab,
    /// lock, failed read or removed account cancels it, without a name fallback.
    pub(super) fn finish_palette_switch(&mut self, ctx: &Context) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let Some((platform, account)) = b.accounts.palette_lists.pending.as_ref() else {
            return;
        };
        let loader = &b.accounts.loading.loader;
        if !b.search_allowed()
            || self.backup.restart_needed()
            || b.nav.active_tab != *platform
            || !enabled(b, platform)
            || loader.adapter_id() != Some(platform.as_str())
        {
            b.accounts.palette_lists.pending = None;
            return;
        }
        if loader.loading() {
            return;
        }
        let account = account.clone();
        b.accounts.palette_lists.pending = None;
        if loader.error().is_some() {
            return; // The destination grid shows the read error.
        }
        if loader.account(&account).is_some() {
            self.switch_loaded_account(ctx, &account);
        } else if let Some(def) = b.accounts.registry.definition(&b.nav.active_tab) {
            let text = Text::with(
                "toast.deepLinkAccountNotFound",
                [
                    ("platform", def.name.as_str()),
                    ("account", account.as_str()),
                ],
            );
            self.toasts
                .push(Toast::new(text, ToastKind::Info), Instant::now());
        }
    }

    /// Closes Settings and Personas, so a command on the grid shows its result.
    fn show_grid(&mut self, ctx: &Context) {
        if let Some(tab) = self.booted.as_ref().map(|b| b.nav.active_tab.clone()) {
            self.apply_one(ctx, Action::TabChange(tab));
        }
    }

    /// Runs a palette command, after the palette closed.
    pub(super) fn run_palette(&mut self, ctx: &Context, action: PaletteAction, query: &str) {
        let Some(b) = self.booted.as_mut().filter(|b| b.search_allowed()) else {
            return;
        };
        match action {
            PaletteAction::SwitchToAccount {
                platform_id,
                account_id,
            } => {
                if !enabled(b, &platform_id) || b.accounts.registry.adapter(&platform_id).is_none()
                {
                    return;
                }
                let same_tab = b.nav.active_tab == platform_id;
                // Settings and Personas give way to the grid even on its tab.
                self.apply_one(ctx, Action::TabChange(platform_id.clone()));
                if let Some(b) = self.booted.as_mut().filter(|_| same_tab) {
                    let loader = &b.accounts.loading.loader;
                    if loader.account(&account_id).is_none()
                        || b.accounts.is_pending_setup(&account_id)
                    {
                        return;
                    }
                    if !loader.loading() {
                        b.accounts.load(
                            &self.jobs,
                            &mut b.stores,
                            &platform_id,
                            super::accounts::load_options(true, true),
                        );
                    }
                }
                if let Some(b) = self
                    .booted
                    .as_mut()
                    .filter(|b| b.accounts.loading.loader.loading())
                {
                    b.accounts.palette_lists.pending = Some((platform_id, account_id));
                }
            }
            PaletteAction::SwitchPersona(id) => {
                if b.stores.settings().personas_enabled
                    && b.stores.personas().iter().any(|p| p.id == id)
                {
                    self.apply_personas(ctx, PersonasEvent::Switch(id));
                }
            }
            PaletteAction::AddAccount => {
                self.show_grid(ctx);
                self.apply_one(ctx, Action::AddAccount);
            }
            PaletteAction::RefreshAccounts => {
                self.show_grid(ctx);
                self.apply_one(ctx, Action::Refresh);
            }
            PaletteAction::NewFolder => {
                self.show_grid(ctx);
                self.dialogs.open_new_folder_dialog();
            }
            PaletteAction::ToggleViewMode => {
                self.show_grid(ctx);
                let next = match self.booted.as_ref().map(|b| b.stores.view_mode()) {
                    Some(ViewMode::Grid) => ViewMode::List,
                    _ => ViewMode::Grid,
                };
                self.apply_one(ctx, Action::SetViewMode(next));
            }
            // The UI zoom is not applied by the egui shell yet.
            PaletteAction::ZoomReset => {}
            PaletteAction::ToggleBulkEdit => {
                self.show_grid(ctx);
                self.apply_one(ctx, Action::BulkEdit);
            }
            PaletteAction::OpenPersonas => self.apply_one(ctx, Action::OpenPersonas),
            PaletteAction::ApplyUpdate => self.apply_one(ctx, Action::ApplyUpdate),
            PaletteAction::ChangeTab(tab) => {
                if enabled(b, &tab) {
                    self.apply_one(ctx, Action::TabChange(tab));
                }
            }
            PaletteAction::SearchPlatform(tab) => {
                if !enabled(b, &tab) {
                    return;
                }
                let folded = fold_text(query.trim());
                let platform_query =
                    b.accounts.registry.definition(&tab).is_some_and(|p| {
                        fold_text(&p.name) == folded || fold_text(&p.id) == folded
                    });
                self.apply_one(ctx, Action::TabChange(tab));
                if !platform_query {
                    self.apply_one(ctx, Action::SearchChanged(query.to_string()));
                }
            }
            PaletteAction::OpenFolder {
                platform_id,
                folder_id,
            } => {
                if enabled(b, &platform_id)
                    && b.stores
                        .folders()
                        .folder(&folder_id)
                        .is_some_and(|f| f.platform == platform_id)
                {
                    self.apply_one(ctx, Action::TabChange(platform_id));
                    self.apply_one(ctx, Action::NavigateToFolder(Some(folder_id)));
                }
            }
            PaletteAction::NavigateToParent => {
                self.show_grid(ctx);
                self.apply_one(ctx, Action::NavigateBack);
            }
            PaletteAction::ToggleSettings => {
                if let Some(b) = self.booted.as_mut() {
                    b.nav.show_personas = false;
                }
                self.toggle_settings_panel();
            }
        }
        ctx.request_repaint();
    }
}
