//! What the frame's components asked for, applied after drawing.

use accshift_core::platforms::steam::switch_params::CloseGame;
use std::time::Instant;

use accshift_app::lifecycle::deep_link::DeepLinkAnswer;
use egui::{Context, ViewportCommand};

use super::{platforms, Action, AppModel, SwitchStart, WaitingSwitch};
use crate::ui::components::command_palette::PaletteEvent;
use crate::ui::components::secure_overlays::{PinEvent, StreamerEvent};
use crate::ui::components::toast::ToastEvent;

/// While the restart modal shows, the app holds stores the restored files
/// replaced: only the window, the overlays over the modal, the toasts and
/// the restart itself act. Any edit would be lost, or written over the
/// restored files.
fn allowed_until_restart(action: &Action) -> bool {
    match action {
        Action::Minimize
        | Action::ToggleMaximize
        | Action::Close
        | Action::StartDrag
        | Action::SetMaximizeButtonRect(_)
        | Action::Pin(_)
        | Action::Toast(_)
        | Action::RestartAfterRestore => true,
        Action::Streamer(event) => !matches!(event, StreamerEvent::DisablePermanently),
        _ => false,
    }
}

impl AppModel {
    /// Applies what the frame's components asked for.
    pub fn apply(&mut self, ctx: &Context, actions: Vec<Action>) {
        let restart_needed = self.backup.restart_needed();
        for action in actions {
            if restart_needed && !allowed_until_restart(&action) {
                continue;
            }
            self.apply_one(ctx, action);
        }
        self.tick_undo(ctx);
        self.mount_dialogs();
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        // An unclaimed click swallow ends with the frame.
        b.bulk.end_frame();
        b.accounts.drag.end_frame();
        crate::ui::components::set_click_eaten(ctx, false);
        let step = b.bulk.bar().map(|bar| bar.step());
        if step != b.bulk_key {
            b.bulk_key = step;
            b.bulk_mount += 1;
        }
        let key = b.nav.panel_key();
        if key != b.panel {
            b.panel = key;
            // A new panel mounts the workspace and its sections afresh.
            b.accounts.pipeline.clear_collapsed_sections();
        }
    }

    pub(super) fn apply_one(&mut self, ctx: &Context, action: Action) {
        match action {
            Action::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            Action::ToggleMaximize => {
                let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            }
            Action::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
            Action::StartDrag => ctx.send_viewport_cmd(ViewportCommand::StartDrag),
            Action::SetMaximizeButtonRect(rect) => {
                // The window shell answers HTMAXBUTTON over this rect so
                // Windows 11 opens the Snap Layouts flyout.
                self.maximize_button = rect;
            }
            Action::Refresh => self.refresh_accounts(),
            Action::AccountSwitch(id) => self.account_switch(ctx, &id),
            Action::AccountActivate(id) => self.account_activate(&id),
            Action::AddAccount => self.add_account(),
            Action::CancelSetup => self.cancel_add_flow(),
            Action::RevealSetup => {
                if let Some(flow) = self
                    .booted
                    .as_ref()
                    .and_then(|b| b.accounts.add_flow.flow())
                {
                    self.change_tab(flow.platform_id.clone());
                    self.navigate_to_folder(None);
                    self.apply_one(ctx, Action::SearchChanged(String::new()));
                }
            }
            Action::SetupChip(section, chip) => self.apply_setup_chip(ctx, section, chip),
            Action::ApplyUpdate => self.apply_update(ctx),
            Action::NavigateToFolder(folder) => self.navigate_to_folder(folder),
            Action::NavigateBack => self.navigate_back(),
            Action::SearchChanged(query) => {
                if let Some(b) = self.booted.as_mut() {
                    b.accounts.set_search(&query, Instant::now());
                }
            }
            Action::SetViewMode(mode) => {
                if let Some(b) = self.booted.as_mut() {
                    b.stores.set_view_mode(mode);
                }
            }
            Action::ToggleSection(key) => {
                if let Some(b) = self.booted.as_mut() {
                    b.accounts.pipeline.toggle_section_collapsed(&key);
                }
            }
            Action::RestartAfterRestore => self.restart_after_restore(ctx),
            Action::Pin(event) => self.apply_pin(ctx, event),
            Action::Streamer(event) => self.apply_streamer(ctx, event),
            Action::Toast(event) => self.apply_toast(event),
            Action::ContextMenu(target, at) => self.open_context_menu(ctx, target, at),
            Action::Menu(open_id, event) => self.apply_menu(ctx, open_id, event),
            Action::ContentScrolled => {
                if self.dialogs.context_menu().is_some() {
                    self.close_context_menu(ctx);
                }
            }
            Action::Palette(mount, event) => self.apply_palette(ctx, mount, event),
            Action::InputDialog(mount, event) => self.apply_input_dialog(ctx, mount, event),
            Action::ConfirmDialog(mount, event) => self.apply_confirm_dialog(ctx, mount, event),
            Action::OpenSettings => self.toggle_settings_panel(),
            Action::Settings(action) => self.apply_settings(ctx, action),
            Action::Personas(event) => self.apply_personas(ctx, event),
            Action::OpenPersonas => self.open_personas(),
            Action::BulkEdit => self.toggle_bulk_edit(),
            Action::Bulk(event) => self.apply_bulk(ctx, event),
            Action::TabChange(tab) => self.change_tab(tab),
            Action::Onboarding(event) => {
                let Some(tab) = self.booted.as_ref().map(|b| b.nav.active_tab.clone()) else {
                    return;
                };
                let now = ctx.input(|i| i.time);
                let effects = self.onboarding.apply(&self.jobs, event, now, &tab);
                self.apply_effects(ctx, effects);
            }
        }
    }

    /// The title bar's refresh: reloads the active platform's accounts.
    fn refresh_accounts(&mut self) {
        if let Some(b) = self.booted.as_mut() {
            let tab = b.nav.active_tab.clone();
            b.accounts.refresh(&self.jobs, &mut b.stores, &tab);
        }
    }

    /// A card's switch. In bulk edit the click toggles the account instead,
    /// unless it ends a paint drag. A pending setup card does not switch;
    /// another card drops a setup of this tab first.
    fn account_switch(&mut self, ctx: &Context, id: &str) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        if b.bulk.is_open() {
            if !b.bulk.paint_capture_click() {
                b.bulk.toggle_account(id);
            }
            return;
        }
        self.switch_loaded_account(ctx, id);
    }

    /// The card's switch of an account of the active tab, also run by a
    /// global shortcut once its walk reached the tab: a card still in setup
    /// does nothing, a conflicting add flow is dropped.
    pub(super) fn switch_loaded_account(&mut self, ctx: &Context, id: &str) -> SwitchStart {
        let Some(b) = self.booted.as_mut() else {
            return SwitchStart::Refused;
        };
        if b.accounts.is_pending_setup(id) {
            return SwitchStart::Refused;
        }
        let tab = b.nav.active_tab.clone();
        b.accounts
            .cancel_add_flow_if_conflicting(&self.jobs, &tab, &tab, Some(id));
        self.switch_after_add(ctx, id, false)
    }

    /// An external link's switch. It leaves a setup open, as links always
    /// did, but waits like a card while an add holds the launcher.
    pub(super) fn switch_linked_account(&mut self, ctx: &Context, id: &str) -> SwitchStart {
        self.switch_after_add(ctx, id, true)
    }

    /// Switches to a loaded account of the active tab, once no add and no
    /// forget holds the launcher any more.
    fn switch_after_add(&mut self, ctx: &Context, id: &str, keeps_setup: bool) -> SwitchStart {
        let Some(b) = self.booted.as_mut() else {
            return SwitchStart::Refused;
        };
        let tab = b.nav.active_tab.clone();
        let adding = b.accounts.add_settling();
        if !adding {
            if self.refuse_while_switching() {
                return SwitchStart::Refused;
            }
            self.settle_forget(&tab, &[id]);
        }
        if adding || self.undo.forgetting() {
            self.drop_waiting_operation();
            let waiting = WaitingSwitch {
                platform: tab,
                account: id.to_owned(),
                keeps_setup,
            };
            let same = |old: &WaitingSwitch| {
                old.platform == waiting.platform && old.account == waiting.account
            };
            let replaced = self.waiting_switch.as_ref().is_some_and(|old| !same(old));
            self.waiting_switch = Some(waiting);
            // Its card shows the wait from the next frame on.
            ctx.request_repaint();
            if replaced {
                self.waiting_link_dropped(ctx, DeepLinkAnswer::Dropped);
            }
            return SwitchStart::Waiting;
        }
        let loader = self.booted.as_ref().map(|b| &b.accounts.loading.loader);
        let account = loader.and_then(|loader| loader.account(id)).cloned();
        if account.is_some_and(|account| self.switch_account(&account)) {
            SwitchStart::Started
        } else {
            SwitchStart::Refused
        }
    }

    /// Runs the switch that waited for an add or a forget to end, and tells
    /// the link that asked for it. Leaving its tab, a lock or a restore drops
    /// it.
    pub(super) fn finish_waiting_switch(&mut self, ctx: &Context) {
        let Some(waiting) = self.waiting_switch.take() else {
            return;
        };
        let restart = self.backup.restart_needed();
        let linked = self.link_waits_for_add();
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let locked = b.secure.is_pin_locked() || b.secure.is_backend_locked();
        // A link or a shortcut needs no visible grid, a card does.
        let allowed = !locked && (linked || b.search_allowed());
        if restart || !allowed || b.nav.active_tab != waiting.platform {
            ctx.request_repaint();
            self.waiting_link_dropped(
                ctx,
                if locked {
                    DeepLinkAnswer::Locked
                } else {
                    DeepLinkAnswer::Dropped
                },
            );
            return;
        }
        // The add may only now have opened the setup to cancel.
        if !waiting.keeps_setup {
            b.accounts.cancel_add_flow_if_conflicting(
                &self.jobs,
                &waiting.platform,
                &waiting.platform,
                Some(&waiting.account),
            );
        }
        if b.accounts.add_settling() || self.undo.forgetting() {
            self.waiting_switch = Some(waiting);
            return;
        }
        let start = if waiting.keeps_setup {
            self.switch_linked_account(ctx, &waiting.account)
        } else {
            self.switch_loaded_account(ctx, &waiting.account)
        };
        if linked {
            self.link_switch_started(ctx, start);
        }
    }

    /// A card click: drops a setup of the tab unless it is this card's.
    fn account_activate(&mut self, id: &str) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        if b.bulk.is_open() {
            return;
        }
        let tab = b.nav.active_tab.clone();
        b.accounts
            .cancel_add_flow_if_conflicting(&self.jobs, &tab, &tab, Some(id));
    }

    pub(super) fn reconnect_roblox(&mut self, id: String) {
        if self.refuse_while_switching() {
            return;
        }
        let again = id.clone();
        if self.after_tab_forgets(&[&id], move |app, _| app.reconnect_roblox(again)) {
            return;
        }
        if let Some(b) = self
            .booted
            .as_mut()
            .filter(|b| b.nav.active_tab == "roblox")
        {
            b.accounts.reconnect_roblox(&self.jobs, &mut b.stores, id);
        }
    }

    /// The title bar's plus: starts the add-account flow.
    fn add_account(&mut self) {
        if self.refuse_while_switching() || self.after_tab_forgets(&[], |app, _| app.add_account())
        {
            return;
        }
        if let Some(b) = self.booted.as_mut() {
            let tab = b.nav.active_tab.clone();
            b.accounts
                .add_account(&self.jobs, &mut b.stores, &tab, CloseGame::NO);
        }
    }

    /// Opens `folder`, `None` being the root, keeping a pending setup. The
    /// folder already open (the breadcrumb's current crumb) changes nothing.
    fn navigate_to_folder(&mut self, folder: Option<String>) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        if b.accounts.navigation.current_folder_id() == folder.as_deref() {
            return;
        }
        let tab = b.nav.active_tab.clone();
        b.accounts.navigate_to(&b.stores, &tab, folder);
    }

    /// The back card opens the parent folder.
    fn navigate_back(&mut self) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let tab = b.nav.active_tab.clone();
        b.accounts.navigate_back(&b.stores, &tab);
    }

    /// The personas tab, when the setting enables it: closes settings and
    /// bulk edit.
    fn open_personas(&mut self) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        if !b.stores.settings().personas_enabled {
            return;
        }
        b.nav.show_settings = false;
        b.bulk.close();
        b.nav.show_personas = true;
    }

    /// Browsing a different platform does not abandon a pending sign-in.
    fn change_tab(&mut self, tab: String) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        b.nav.show_personas = false;
        if !platforms::usable(&b.platforms, &tab, b.runtime_os) {
            return;
        }
        if tab == b.nav.active_tab {
            b.nav.show_settings = false;
            return;
        }
        b.bulk.close();
        b.nav.show_settings = false;
        b.nav.active_tab = tab.clone();
        b.accounts.change_tab(&self.jobs, &mut b.stores, &tab);
    }

    /// The PIN lock: a new attempt, its help, its window buttons.
    fn apply_pin(&mut self, ctx: &Context, event: PinEvent) {
        match event {
            PinEvent::Attempt(value) => {
                if let Some(b) = self.booted.as_mut() {
                    b.secure.set_pin_attempt(&value);
                }
            }
            PinEvent::Help(open) => {
                if let Some(b) = self.booted.as_mut() {
                    b.secure.show_pin_help(open);
                }
            }
            PinEvent::OpenFolder => {
                if let Some(b) = self.booted.as_mut() {
                    b.secure.open_settings_folder(&self.jobs);
                }
            }
            PinEvent::Minimize => self.apply_one(ctx, Action::Minimize),
            PinEvent::Close => self.apply_one(ctx, Action::Close),
            PinEvent::StartDrag => self.apply_one(ctx, Action::StartDrag),
        }
    }

    /// The streamer overlay: dismissed for now or for good, its window
    /// buttons.
    fn apply_streamer(&mut self, ctx: &Context, event: StreamerEvent) {
        match event {
            StreamerEvent::Dismiss => {
                if let Some(b) = self.booted.as_mut() {
                    b.streamer.dismiss();
                }
            }
            StreamerEvent::DisablePermanently => {
                if let Some(b) = self.booted.as_mut() {
                    b.streamer.disable_permanently(&mut b.stores);
                }
                self.sync_settings(ctx);
            }
            StreamerEvent::Minimize => self.apply_one(ctx, Action::Minimize),
            StreamerEvent::Close => self.apply_one(ctx, Action::Close),
            StreamerEvent::StartDrag => self.apply_one(ctx, Action::StartDrag),
        }
    }

    /// A toast hovered, dismissed or its action clicked.
    fn apply_toast(&mut self, event: ToastEvent) {
        match event {
            ToastEvent::Hover(id, hovered) => {
                self.toasts.set_hovered(id, hovered, Instant::now());
            }
            ToastEvent::Close(id) => self.toasts.remove(id),
            ToastEvent::OpenLogs => {
                self.logs_job = Some(self.jobs.run(|backend| backend.open_logs_folder()));
            }
            ToastEvent::Action(id) => {
                if self.undo_clicked(id) {
                    return;
                }
                if self.backup.holds_writes() || self.backup.restart_needed() {
                    return;
                }
                let allowed = self.booted.as_ref().is_some_and(|b| b.search_allowed());
                // The toast stays, for a retry once the other switch is over.
                if !allowed || self.refuse_while_switching() || self.refuse_while_waiting() {
                    return;
                }
                let Some(b) = self.booted.as_ref() else {
                    return;
                };
                if self.deep_links.controller.is_busy() || b.accounts.add_flow.is_active() {
                    return;
                }
                let Some(action) = self.toasts.activate_action(id) else {
                    return;
                };
                if action == "platforms" {
                    if self.settings_panel.is_none() {
                        self.toggle_settings_panel();
                    }
                    self.focus_platform_search();
                } else if let Some((platform, reconnect)) = action
                    .strip_prefix("add:")
                    .map(|platform| (platform, None))
                    .or_else(|| {
                        action
                            .strip_prefix("roblox-reconnect:")
                            .map(|id| ("roblox", Some(id)))
                    })
                {
                    if b.stores
                        .settings()
                        .enabled_platforms
                        .iter()
                        .any(|id| id == platform)
                        && platforms::usable(&b.platforms, platform, b.runtime_os)
                    {
                        self.change_tab(platform.to_owned());
                        if let Some(id) = reconnect {
                            self.reconnect_roblox(id.to_owned());
                        } else {
                            self.add_account();
                        }
                    }
                } else if let Some((platform, account)) = action
                    .strip_prefix("switch:")
                    .and_then(|target| target.split_once(':'))
                {
                    // The shortcut path resolves exact IDs and checks the PIN,
                    // enabled platforms and account presence again.
                    self.deep_links.controller.on_shortcut(
                        accshift_app::lifecycle::deep_link::DeepLinkSwitchRequest {
                            platform_id: platform.to_owned(),
                            account_ref: account.to_owned(),
                        },
                        Instant::now(),
                    );
                }
            }
        }
    }

    /// The command palette mounted as `mount` closes on any event; a run
    /// command then runs.
    fn apply_palette(&mut self, ctx: &Context, mount: u64, event: PaletteEvent) {
        let Some(palette) = self.palette.as_ref().filter(|p| p.mount == mount) else {
            return;
        };
        let query = palette.view.model.query().to_owned();
        self.set_palette_open(ctx, false);
        if let PaletteEvent::Run(action) = event {
            self.run_palette(ctx, action, &query);
        }
    }
}
