//! The personas panel's state and its wiring into the app.
//!
//! The panel opens with the Personas tab and is dropped when it closes. On
//! open it loads the accounts of every persona platform at once and, once all
//! of them have answered, resolves an avatar for each account: the cached
//! profile at once, then a profile fetch in the background when the cache has
//! nothing fresh.
//!
//! The card menu goes through the shared context
//! menu as custom entries; the switch and the delete confirm through the
//! shared confirm dialog. The new card and the menu's edit open the wizard
//! ([`super::persona_wizard`]) in place of the grid.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use accshift_app::accounts::loading::AccountLoading;
use accshift_app::accounts::profile_cache::{Fetched, ProfileCaches};
use accshift_app::accounts::refresh::has_profile_info;
use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::actions::dialogs::{
    AppMenuCommand, AppMenuEntry, AppMenuSwatch, ConfirmConfig, ConfirmTicket,
};
use accshift_app::actions::personas::{
    PersonaController, PersonaPlan, PersonaPlatform, PersonaStep, PersonaSwitch,
};
use accshift_app::error::BackendResult;
use accshift_app::i18n::TranslationValue;
use accshift_app::jobs::{Jobs, Pending, Poll};
use accshift_app::menu::account::color_label_key;
use accshift_app::personas::{Persona, PersonaInput, PersonaPatch};
use accshift_app::platforms::{PlatformAccount, PlatformProfileInfo, PlatformRegistry};
use accshift_app::stores::{ClientStores, ACCOUNT_CARD_COLOR_PRESETS};
use accshift_app::text::Text;
use accshift_app::time::Clock;
use egui::{Context, Pos2};

use super::persona_wizard::PersonaWizard;
use super::running_game::Held;
use super::{AppModel, Booted};

/// What the panel asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum PersonasEvent {
    /// A card click: switch to that persona.
    Switch(String),
    /// Resume just this platform, or open its account picker.
    Resume(String, String),
    /// A right click on a card at this window point.
    ContextMenu(String, Pos2),
    /// The new-persona card: the create wizard.
    New,
    /// The wizard's finish button: save the persona.
    Save,
}

/// `CustomMenu` ids of the persona menu: `persona.<what>:<persona id>`, the
/// colour after a second colon.
const EDIT: &str = "persona.edit:";
const COLOR: &str = "persona.color:";
const DELETE: &str = "persona.delete:";
const SHORTCUT: &str = "persona.shortcut:";

type AccountsJob = Pending<BackendResult<Vec<PlatformAccount>>>;
type ProfileJob = Pending<Fetched<Option<PlatformProfileInfo>>>;

/// The personas panel's state.
pub struct PersonasPanel {
    /// The persona platforms when the panel opened.
    pub platforms: Vec<PersonaPlatform>,
    loads: Vec<(String, AccountsJob)>,
    loaded: BTreeMap<String, Vec<PlatformAccount>>,
    failed: Vec<String>,
    /// Each platform's accounts, set once every platform answered.
    pub accounts_by_platform: BTreeMap<String, Vec<PlatformAccount>>,
    /// The accounts no picker offers, as platform and account ids.
    hidden: Vec<(String, String)>,
    /// Some platform has not answered yet.
    pub accounts_loading: bool,
    /// The platforms whose accounts failed to load.
    pub account_load_failed: Vec<String>,
    /// `platform:account` to its avatar, `None` for none.
    avatars: HashMap<String, Option<String>>,
    profiles: Vec<(String, String, ProfileJob)>,
    /// `.personas-panel`'s scroll offset.
    pub scroll: f32,
    /// `editing`: the wizard, in place of the grid.
    pub editing: Option<PersonaWizard>,
}

impl PersonasPanel {
    /// Opens the panel: every platform's accounts load in parallel.
    pub fn open(jobs: &Jobs, registry: &PlatformRegistry, platforms: Vec<PersonaPlatform>) -> Self {
        let mut loads = Vec::new();
        let mut loaded = BTreeMap::new();
        for platform in &platforms {
            // No adapter, no accounts.
            match AccountLoading::load_platform_accounts(jobs, registry, &platform.id) {
                Some(job) => loads.push((platform.id.clone(), job)),
                None => {
                    loaded.insert(platform.id.clone(), Vec::new());
                }
            }
        }
        Self {
            platforms,
            loads,
            loaded,
            failed: Vec::new(),
            accounts_by_platform: BTreeMap::new(),
            hidden: Vec::new(),
            accounts_loading: true,
            account_load_failed: Vec::new(),
            avatars: HashMap::new(),
            profiles: Vec::new(),
            scroll: 0.0,
            editing: None,
        }
    }

    /// `editing = persona` (or `"new"`): the wizard opens, its page enters.
    pub fn edit(&mut self, persona: Option<Persona>) {
        self.editing = Some(PersonaWizard::new(persona, self));
    }

    /// The accounts of a platform a persona can take.
    pub fn choices(&self, platform_id: &str) -> Vec<PlatformAccount> {
        let hidden = |account: &PlatformAccount| {
            let same = |(p, id): &(String, String)| p == platform_id && *id == account.id;
            self.hidden.iter().any(same)
        };
        let accounts = self.accounts_by_platform.get(platform_id);
        let shown = accounts.into_iter().flatten().filter(|a| !hidden(a));
        shown.cloned().collect()
    }

    pub(super) fn forget_account(&mut self, platform_id: &str, account_id: &str) {
        if let Some(accounts) = self.accounts_by_platform.get_mut(platform_id) {
            accounts.retain(|account| account.id != account_id);
        }
    }

    /// The avatar of an account, when one is known.
    pub fn avatar_for(&self, platform_id: &str, account_id: &str) -> Option<&str> {
        self.avatars
            .get(&format!("{platform_id}:{account_id}"))
            .and_then(|url| url.as_deref())
    }

    /// `accent(platformId)`: the platform's accent, `None` for a platform
    /// the panel does not list (`var(--fg-subtle)`).
    pub fn accent(&self, platform_id: &str) -> Option<&str> {
        self.platforms
            .iter()
            .find(|p| p.id == platform_id)
            .map(|p| p.accent.as_str())
    }

    /// Nothing left to land.
    pub fn settled(&self) -> bool {
        self.loads.is_empty() && self.profiles.is_empty()
    }

    /// Lands the account loads, then the profile fetches.
    pub fn tick(
        &mut self,
        jobs: &Jobs,
        registry: &PlatformRegistry,
        stores: &mut ClientStores,
        caches: &Arc<ProfileCaches>,
        clock: &Clock,
    ) {
        if !self.loads.is_empty() {
            let (loaded, failed) = (&mut self.loaded, &mut self.failed);
            self.loads.retain_mut(|(platform_id, job)| {
                let result = match job.poll() {
                    Poll::Waiting => return true,
                    Poll::Ready(result) => result.ok(),
                    Poll::Gone => None,
                };
                match result {
                    Some(accounts) => {
                        loaded.insert(platform_id.clone(), accounts);
                    }
                    None => {
                        loaded.insert(platform_id.clone(), Vec::new());
                        failed.push(platform_id.clone());
                    }
                }
                false
            });
            if self.loads.is_empty() {
                self.account_load_failed = std::mem::take(&mut self.failed);
                self.accounts_by_platform = std::mem::take(&mut self.loaded);
                self.accounts_loading = false;
                // Every known account: the mosaics need the assigned ones,
                // the wizard's pickers the rest.
                let all: Vec<(String, String)> = self
                    .accounts_by_platform
                    .iter()
                    .flat_map(|(platform_id, accounts)| {
                        accounts.iter().map(|a| (platform_id.clone(), a.id.clone()))
                    })
                    .collect();
                for (platform_id, account_id) in all {
                    self.resolve_avatar(
                        jobs,
                        registry,
                        stores,
                        caches,
                        clock,
                        &platform_id,
                        &account_id,
                    );
                }
            }
        }
        let avatars = &mut self.avatars;
        self.profiles.retain_mut(|(key, platform_id, job)| {
            let fetched = match job.poll() {
                Poll::Waiting => return true,
                Poll::Ready(fetched) => fetched,
                // Avatars are decoration: the platform icon covers a failure.
                Poll::Gone => return false,
            };
            caches.apply_writes(platform_id, stores.storage_mut(), fetched.writes);
            if let Some(url) = fetched.value.and_then(|info| info.avatar_url) {
                avatars.insert(key.clone(), Some(url));
            }
            false
        });
    }

    /// Resolves one account's avatar: the cached profile, then a background
    /// fetch when the cache has nothing fresh.
    #[allow(clippy::too_many_arguments)]
    fn resolve_avatar(
        &mut self,
        jobs: &Jobs,
        registry: &PlatformRegistry,
        stores: &ClientStores,
        caches: &Arc<ProfileCaches>,
        clock: &Clock,
        platform_id: &str,
        account_id: &str,
    ) {
        let key = format!("{platform_id}:{account_id}");
        if self.avatars.contains_key(&key) {
            return;
        }
        self.avatars.insert(key.clone(), None);
        let Some(adapter) = registry.adapter(platform_id) else {
            return;
        };
        let expiry = caches.expiry(stores.cache_duration_ms(), clock.now_ms());
        if let Some(cached) =
            caches.cached_profile(platform_id, stores.storage(), account_id, &expiry)
        {
            if let Some(url) = cached.url {
                self.avatars.insert(key.clone(), Some(url));
                if !cached.expired {
                    return;
                }
            }
        }
        if !has_profile_info(&adapter) {
            return;
        }
        let caches = Arc::clone(caches);
        let clock = clock.clone();
        let account = account_id.to_string();
        let job = jobs.run(move |backend| {
            caches.profile_info(&adapter, backend, &account, &|| clock.now_ms())
        });
        self.profiles.push((key, platform_id.to_string(), job));
    }
}

/// The persona card's menu: edit, the colour swatches, delete, one group
/// each, separated.
pub fn persona_menu(persona: &Persona) -> Vec<AppMenuEntry> {
    let swatches = ACCOUNT_CARD_COLOR_PRESETS
        .iter()
        .map(|preset| AppMenuSwatch {
            id: preset.id.to_string(),
            label: Text::key(color_label_key(preset.id).unwrap_or(preset.id)),
            color: preset.color.to_string(),
            active: persona.color == preset.color,
            command: AppMenuCommand::Custom(format!("{COLOR}{}:{}", persona.id, preset.color)),
        })
        .collect();
    vec![
        AppMenuEntry::item(
            "persona.edit",
            Text::key("personas.edit"),
            AppMenuCommand::Custom(format!("{EDIT}{}", persona.id)),
        ),
        AppMenuEntry::Separator,
        AppMenuEntry::Swatches {
            id: "persona.color".to_string(),
            label: Text::key("context.menu.cardColor"),
            swatches,
        },
        AppMenuEntry::Separator,
        AppMenuEntry::item(
            "persona.shortcut",
            Text::key("context.menu.setGlobalShortcut"),
            AppMenuCommand::Custom(format!("{SHORTCUT}{}", persona.id)),
        ),
        AppMenuEntry::Separator,
        AppMenuEntry::item(
            "persona.delete",
            Text::key("personas.delete"),
            AppMenuCommand::Custom(format!("{DELETE}{}", persona.id)),
        ),
    ]
}

fn platform_name(b: &Booted, id: &str) -> String {
    b.accounts
        .registry
        .definition(id)
        .map_or_else(|| id.to_owned(), |def| def.name.clone())
}

/// The tab's switch, or one that outlived its tab.
pub(super) fn switching_platform(b: &Booted) -> Option<String> {
    let loading = &b.accounts.loading;
    loading.switching_platform().map(str::to_owned).or_else(|| {
        let switching = loading.loader.switching();
        switching.then(|| platform_name(b, &b.nav.active_tab))
    })
}

/// The personas half of the model.
#[derive(Default)]
pub struct PersonasState {
    /// The switch confirm.
    pub switch: PersonaSwitch,
    /// The mounted panel.
    pub panel: Option<PersonasPanel>,
    /// The pending delete confirm: its ticket and the persona.
    delete: Option<(ConfirmTicket, String)>,
}

impl AppModel {
    /// Mounts or drops the panel with the tab, lands its jobs and a finished
    /// switch.
    pub(super) fn tick_personas(&mut self, ctx: &Context) {
        let jobs = &self.jobs;
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        b.personas.refresh(&b.stores);
        match (&mut self.personas.panel, b.nav.show_personas) {
            (None, true) => {
                let platforms = persona_platforms(b);
                self.personas.panel =
                    Some(PersonasPanel::open(jobs, &b.accounts.registry, platforms));
            }
            (Some(_), false) => self.personas.panel = None,
            _ => {}
        }
        if let Some(panel) = self.personas.panel.as_mut() {
            panel.hidden = b.accounts.loading.loader.hidden().to_vec();
            let loading = panel.accounts_loading;
            let caches = Arc::clone(b.accounts.loading.caches());
            panel.tick(
                jobs,
                &b.accounts.registry,
                &mut b.stores,
                &caches,
                &b.accounts.clock,
            );
            if loading && !panel.accounts_loading {
                for (id, accounts) in &panel.accounts_by_platform {
                    if !panel.account_load_failed.contains(id) {
                        b.accounts.palette_lists.remember(id, accounts);
                    }
                }
            }
            if !panel.settled() {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
            if let Some(wizard) = panel.editing.as_mut() {
                if wizard.poll_image() {
                    // `showToast(t("personas.imageError"), { type: "error" })`.
                    self.toasts.push(
                        Toast::new(Text::key("personas.imageError"), ToastKind::Error),
                        std::time::Instant::now(),
                    );
                }
                if wizard.picking_image() {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
        }
        if let Some((persona, mut result)) = b.personas.poll_switch() {
            if persona
                .assignments
                .iter()
                .any(|a| b.personas.status(&persona.id, a) == Some(PersonaStep::Locked))
            {
                b.secure.handle_backend_locked();
            }
            let platforms = persona_platforms(b);
            // The game's own message stands in for "Steam failed".
            let game = result.as_mut().and_then(|r| r.take_running_game());
            let mut effects = PersonaSwitch::finish_switch(&persona, result.as_ref(), &platforms);
            if let Some(game) = game {
                if result.is_some_and(|r| r.failed.is_empty()) {
                    effects.retain(|effect| {
                        !matches!(effect, accshift_app::actions::AppEffect::Toast(_))
                    });
                }
                let mut steam = persona.clone();
                steam.assignments.retain(|a| a.platform_id == "steam");
                if !self.ask_to_quit_game(ctx, &game, Held::Persona(steam)) {
                    self.report_running_game(&game);
                }
            }
            self.apply_effects(ctx, effects);
            for assignment in &persona.assignments {
                self.reconcile_active(&assignment.platform_id);
            }
        } else if b.personas.switching() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    pub(super) fn apply_personas(&mut self, ctx: &Context, event: PersonasEvent) {
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        match event {
            PersonasEvent::Switch(id) => self.request_persona(ctx, &id, None),
            PersonasEvent::Resume(id, platform) => self.request_persona(ctx, &id, Some(&platform)),
            PersonasEvent::ContextMenu(id, at) => {
                if b.personas.switching_persona_id().is_some() {
                    return;
                }
                let Some(persona) = b.personas.personas().iter().find(|p| p.id == id) else {
                    return;
                };
                self.dialogs
                    .open_custom_context_menu(at.x, at.y, persona_menu(persona));
                self.menu_open_id += 1;
                self.forget_menu(ctx);
            }
            PersonasEvent::New => {
                if let Some(panel) = self.personas.panel.as_mut() {
                    panel.edit(None);
                }
            }
            PersonasEvent::Save => self.save_persona(),
        }
    }

    fn persona_blocked(&mut self) -> bool {
        let Some(b) = self.booted.as_ref() else {
            return true;
        };
        if b.secure.is_pin_locked() || !b.stores.settings().personas_enabled {
            return true;
        }
        self.refuse_while_switching()
    }

    /// Toasts which platforms a running switch holds, whichever part of the
    /// app started it. False when none runs.
    pub(super) fn refuse_while_switching(&mut self) -> bool {
        let Some(b) = self.booted.as_ref() else {
            return false;
        };
        let persona = b.personas.switching_persona().map(|persona| {
            let ids = persona.assignments.iter().map(|a| &a.platform_id);
            let names: Vec<String> = ids.map(|id| platform_name(b, id)).collect();
            names.join(", ")
        });
        let menu = self.menu_switch.as_ref();
        let Some(platform) = switching_platform(b)
            .or_else(|| menu.map(|switch| platform_name(b, switch.platform)))
            .or(persona)
        else {
            return false;
        };
        let text = Text::with("personas.switchBusy", [("platform", platform)]);
        self.toasts
            .push(Toast::new(text, ToastKind::Info), std::time::Instant::now());
        true
    }

    /// The same toast for a switch that still waits for an add.
    pub(super) fn refuse_while_waiting(&mut self) -> bool {
        let (Some(b), Some(waiting)) = (self.booted.as_ref(), self.waiting_switch.as_ref()) else {
            return false;
        };
        let platform = platform_name(b, &waiting.platform);
        let text = Text::with("personas.switchBusy", [("platform", platform)]);
        self.toasts
            .push(Toast::new(text, ToastKind::Info), std::time::Instant::now());
        true
    }

    fn persona_plan(&self, persona: Persona) -> Option<PersonaPlan> {
        let b = self.booted.as_ref()?;
        // A shortcut can fire while a platform toggle is still debounced.
        let settings = self
            .settings_panel
            .as_ref()
            .map_or(b.stores.settings(), |p| &p.draft);
        Some(PersonaPlan::new(
            &b.accounts.registry,
            b.accounts.runtime_os,
            settings,
            persona,
        ))
    }

    fn skipped_platforms(&mut self, plan: &PersonaPlan) {
        if plan.skipped.is_empty() {
            return;
        }
        self.toasts.push(
            Toast::new(
                Text::with(
                    "personas.switchSkipped",
                    [("skipped", plan.skipped.join(", "))],
                ),
                ToastKind::Info,
            ),
            std::time::Instant::now(),
        );
        if plan.persona.assignments.is_empty() {
            if self.settings_panel.is_none() {
                self.toggle_settings_panel();
            }
            self.focus_platform_search();
        }
    }

    fn request_persona(&mut self, ctx: &Context, id: &str, resume: Option<&str>) {
        if self.persona_blocked() {
            return;
        }
        let Some(b) = self.booted.as_ref() else {
            return;
        };
        let Some(original) = b.personas.personas().iter().find(|p| p.id == id) else {
            return;
        };
        let mut target = original.clone();
        if let Some(platform) = resume {
            target.assignments.retain(|a| a.platform_id == platform);
            let Some(a) = target.assignments.first() else {
                return;
            };
            match b.personas.status(id, a) {
                None | Some(PersonaStep::Done) => return,
                Some(PersonaStep::Missing) => {
                    if let Some(panel) = self.personas.panel.as_mut() {
                        let mut wizard = PersonaWizard::new(Some(original.clone()), panel);
                        wizard.picking = Some(platform.to_owned());
                        panel.editing = Some(wizard);
                    }
                    return;
                }
                _ => {}
            }
        }
        let Some(plan) = self.persona_plan(target) else {
            return;
        };
        if plan.persona.assignments.is_empty() && !plan.skipped.is_empty() {
            self.skipped_platforms(&plan);
            return;
        }
        let effects = self.personas.switch.handle_switch_persona(
            &mut self.dialogs,
            &b.accounts.registry,
            plan,
            b.personas.switching(),
            switching_platform(b).is_some(),
        );
        self.apply_effects(ctx, effects);
    }

    /// An edit patches the persona, a new one is created
    /// uncoloured; the grid comes back either way.
    fn save_persona(&mut self) {
        let (Some(b), Some(panel)) = (self.booted.as_mut(), self.personas.panel.as_mut()) else {
            return;
        };
        let Some(wizard) = panel.editing.as_ref() else {
            return;
        };
        if !wizard.can_save(panel) {
            return;
        }
        let name = wizard.name.trim().to_string();
        let image = wizard.image.clone();
        let assignments = wizard.assignments(panel);
        match wizard.persona.as_ref() {
            Some(persona) => {
                let patch = PersonaPatch {
                    name: Some(name),
                    color: None,
                    image: Some(image),
                    assignments: Some(assignments),
                };
                b.personas.update(&mut b.stores, &persona.id, &patch);
            }
            None => {
                b.personas.create(
                    &mut b.stores,
                    PersonaInput {
                        name,
                        color: String::new(),
                        image,
                        assignments,
                    },
                );
            }
        }
        panel.editing = None;
    }

    /// Escape with the wizard open: `wizard.handleEscape()`.
    pub(super) fn wizard_escape(&mut self, ctx: &Context) {
        let now = ctx.input(|i| i.time);
        let Some(panel) = self.personas.panel.as_mut() else {
            return;
        };
        let Some(mut wizard) = panel.editing.take() else {
            return;
        };
        if !wizard.handle_escape(panel, now) {
            panel.editing = Some(wizard);
        }
        ctx.request_repaint();
    }

    /// A persona menu entry. False when `id` is not one.
    pub(super) fn apply_persona_menu(&mut self, ctx: &Context, id: &str) -> bool {
        let Some(b) = self.booted.as_mut() else {
            return false;
        };
        if let Some(persona_id) = id.strip_prefix(EDIT) {
            let persona = b
                .personas
                .personas()
                .iter()
                .find(|p| p.id == persona_id)
                .cloned();
            if let (Some(persona), Some(panel)) = (persona, self.personas.panel.as_mut()) {
                panel.edit(Some(persona));
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix(COLOR) {
            if let Some((persona_id, color)) = rest.split_once(':') {
                let patch = PersonaPatch {
                    color: Some(color.to_string()),
                    ..PersonaPatch::default()
                };
                b.personas.update(&mut b.stores, persona_id, &patch);
            }
            return true;
        }
        if let Some(persona_id) = id.strip_prefix(SHORTCUT) {
            self.open_shortcut_capture(accshift_app::shortcuts::ShortcutTarget::Persona {
                persona_id: persona_id.to_string(),
            });
            return true;
        }
        if let Some(persona_id) = id.strip_prefix(DELETE) {
            let Some(persona) = b.personas.personas().iter().find(|p| p.id == persona_id) else {
                return true;
            };
            let mut effects = Vec::new();
            let ticket = self.dialogs.request_confirm(
                ConfirmConfig {
                    title: Text::key("personas.deleteTitle"),
                    message: Text::with(
                        "personas.deleteMessage",
                        [("name", TranslationValue::from(persona.name.clone()))],
                    ),
                    confirm_label: Some(Text::key("personas.delete")),
                    confirm_color: Some("var(--danger, #ef4444)".to_string()),
                },
                &mut effects,
            );
            self.personas.delete = Some((ticket, persona_id.to_string()));
            self.apply_effects(ctx, effects);
            return true;
        }
        false
    }

    /// A settled confirm: the switch or the delete it was asked for.
    pub(super) fn settle_persona_confirm(&mut self, ticket: ConfirmTicket, allowed: bool) {
        if let Some(persona) = self.personas.switch.confirm_settled(ticket, allowed) {
            self.start_persona(persona);
            return;
        }
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        if let Some((_, id)) = self
            .personas
            .delete
            .take_if(|(pending, _)| *pending == ticket)
        {
            if allowed {
                b.personas.remove(&mut b.stores, &id);
            }
        }
    }

    /// The confirmed switch, once no forget runs on its launchers.
    pub(super) fn start_persona(&mut self, persona: Persona) {
        if self.persona_blocked() {
            return;
        }
        for a in &persona.assignments {
            self.settle_forget(&a.platform_id, Some(&a.account_id));
        }
        let again = persona.clone();
        if self.after_forgets(move |app, _| app.start_persona(again)) {
            return;
        }
        let Some(plan) = self.persona_plan(persona) else {
            return;
        };
        self.skipped_platforms(&plan);
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        if !b.stores.personas().iter().any(|saved| {
            saved.id == plan.persona.id
                && plan
                    .persona
                    .assignments
                    .iter()
                    .all(|a| saved.assignments.contains(a))
        }) {
            return;
        }
        b.personas.start_switch(
            &self.jobs,
            &b.accounts.registry,
            b.accounts.runtime_os,
            b.stores.settings(),
            plan.persona,
            switching_platform(b).is_some(),
        );
    }
}

/// `personaSwitch.personaPlatforms`.
fn persona_platforms(b: &Booted) -> Vec<PersonaPlatform> {
    accshift_app::actions::personas::persona_platforms(
        &b.accounts.registry,
        b.accounts.runtime_os,
        b.stores.settings(),
    )
}

/// The controller of a fresh boot.
pub fn controller(stores: &ClientStores) -> PersonaController {
    PersonaController::new(stores)
}
