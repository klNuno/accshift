//! Personas: the saved list, the sequential switch over every assigned
//! platform, the panel and the confirmed switch with its toast.

use super::dialogs::{AppDialogs, ConfirmConfig, ConfirmTicket};
use super::AppEffect;
use crate::accounts::{Toast, ToastKind};
use crate::backend::Backend;
use crate::jobs::{Jobs, Pending, Poll};
use crate::personas::{Persona, PersonaAssignment, PersonaInput, PersonaPatch};
use crate::platforms::{PlatformAdapter, PlatformRegistry, RuntimeOs};
use crate::settings::AppSettings;
use crate::stores::ClientStores;
use crate::text::Text;
use accshift_core::platforms::descriptor::switched_without_launcher;
use accshift_core::platforms::steam::switch_params::CloseGame;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Session-only card state. Never keep raw backend errors in the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonaStep {
    Done,
    Failed,
    SignInRequired,
    Missing,
    Locked,
    Unattempted,
}

/// One platform a persona switch could not land.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonaSwitchFailure {
    pub platform_id: String,
    pub error: String,
    pub status: PersonaStep,
}

/// How a persona switch went, platform by platform.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonaSwitchResult {
    pub succeeded: Vec<String>,
    pub failed: Vec<PersonaSwitchFailure>,
}

impl PersonaSwitchResult {
    /// The game that held Steam back, taken out of the failures.
    pub fn take_running_game(&mut self) -> Option<String> {
        let name = |failure: &PersonaSwitchFailure| {
            let name = accshift_core::platforms::steam::running_game_name(&failure.error);
            name.map(str::to_string)
        };
        let index = self.failed.iter().position(|f| name(f).is_some())?;
        name(&self.failed.remove(index))
    }
}

/// One assignment with its adapter, resolved on the UI thread.
#[derive(Clone)]
pub struct SwitchStep {
    pub platform_id: String,
    pub account_id: String,
    pub adapter: Option<Arc<PlatformAdapter>>,
    /// The user agreed to close the running Steam game.
    pub close_game: CloseGame,
}

/// The steps of a persona, in assignment order. A platform this launch did
/// not load is left out; its stored assignment stays for when it is back.
pub fn switch_steps(registry: &PlatformRegistry, persona: &Persona) -> Vec<SwitchStep> {
    persona
        .assignments
        .iter()
        .filter(|assignment| registry.definition(&assignment.platform_id).is_some())
        .map(|assignment| SwitchStep {
            platform_id: assignment.platform_id.clone(),
            account_id: assignment.account_id.clone(),
            adapter: registry.adapter(&assignment.platform_id),
            close_game: CloseGame::NO,
        })
        .collect()
}

/// The persona switch, blocking, for the job pool: one platform at a time
/// through its adapter (Steam switches by account name, not id). A failure
/// does not stop the others; a PIN lock stops everything, and `None` when
/// nothing had been reported yet.
pub fn switch_to_persona_blocking(
    backend: &dyn Backend,
    steps: &[SwitchStep],
    settings: &AppSettings,
) -> Option<PersonaSwitchResult> {
    let mut result = PersonaSwitchResult::default();
    for step in steps {
        if !settings.enabled_platforms.contains(&step.platform_id) {
            continue;
        }
        let outcome = match &step.adapter {
            None => Err((
                PersonaStep::Failed,
                format!("Error: Platform adapter unavailable: {}", step.platform_id),
            )),
            Some(adapter) => switch_one(backend, adapter, step, settings),
        };
        match outcome {
            Ok(()) => result.succeeded.push(step.platform_id.clone()),
            Err((status, error)) => {
                if status == PersonaStep::Locked
                    && result.succeeded.is_empty()
                    && result.failed.is_empty()
                {
                    return None;
                }
                result.failed.push(PersonaSwitchFailure {
                    platform_id: step.platform_id.clone(),
                    error,
                    status,
                });
                if status == PersonaStep::Locked {
                    break;
                }
            }
        }
    }
    Some(result)
}

fn switch_one(
    backend: &dyn Backend,
    adapter: &PlatformAdapter,
    step: &SwitchStep,
    settings: &AppSettings,
) -> Result<(), (PersonaStep, String)> {
    let failure = |error: crate::error::BackendError| {
        let status = if error.is_pin_locked() {
            PersonaStep::Locked
        } else if step.platform_id == "riot"
            && error.message == accshift_core::platforms::RIOT_SIGN_IN_REQUIRED
        {
            PersonaStep::SignInRequired
        } else {
            PersonaStep::Failed
        };
        (status, error.message)
    };
    let accounts = adapter.load_accounts(backend).map_err(failure)?;
    let account = accounts
        .iter()
        .find(|account| account.id == step.account_id)
        .ok_or_else(|| {
            (
                PersonaStep::Missing,
                format!(
                    "Error: Persona account unavailable: {}/{}",
                    step.platform_id, step.account_id
                ),
            )
        })?;
    match adapter.switch_account(backend, account, settings, &step.close_game) {
        // The account is the one asked for: only its launcher stayed closed.
        Err(error) if switched_without_launcher(&error.message).is_some() => Ok(()),
        result => result.map_err(failure),
    }
}

/// The saved personas and the running switch.
pub struct PersonaController {
    personas: Vec<Persona>,
    switching: Option<(Persona, Pending<Option<PersonaSwitchResult>>)>,
    reports: BTreeMap<String, Vec<(PersonaAssignment, PersonaStep)>>,
}

impl PersonaController {
    pub fn new(stores: &ClientStores) -> Self {
        Self {
            personas: stores.personas().to_vec(),
            switching: None,
            reports: BTreeMap::new(),
        }
    }

    pub fn personas(&self) -> &[Persona] {
        &self.personas
    }

    pub fn status(&self, id: &str, assignment: &PersonaAssignment) -> Option<PersonaStep> {
        let (previous, status) = self
            .reports
            .get(id)?
            .iter()
            .find(|(a, _)| a.platform_id == assignment.platform_id)?;
        Some(if previous == assignment {
            *status
        } else {
            PersonaStep::Unattempted
        })
    }

    /// A retry replaces only its own row, including after changing a missing account.
    pub fn record(&mut self, id: &str, assignment: &PersonaAssignment, status: PersonaStep) {
        let rows = self.reports.entry(id.to_owned()).or_default();
        rows.retain(|(a, _)| a.platform_id != assignment.platform_id);
        rows.push((assignment.clone(), status));
    }

    /// The persona being switched to.
    pub fn switching_persona_id(&self) -> Option<&str> {
        self.switching_persona().map(|persona| persona.id.as_str())
    }

    /// The persona being switched to, as it was when the switch started.
    pub fn switching_persona(&self) -> Option<&Persona> {
        self.switching.as_ref().map(|(persona, _)| persona)
    }

    /// Whether a persona switch runs: updates and regular switches wait for
    /// it.
    pub fn switching(&self) -> bool {
        self.switching.is_some()
    }

    /// Rereads the list from the stores.
    pub fn refresh(&mut self, stores: &ClientStores) {
        self.personas = stores.personas().to_vec();
    }

    pub fn create(&mut self, stores: &mut ClientStores, input: PersonaInput) -> Persona {
        let persona = stores.create_persona(input);
        self.refresh(stores);
        persona
    }

    pub fn update(&mut self, stores: &mut ClientStores, id: &str, patch: &PersonaPatch) {
        stores.update_persona(id, patch);
        self.refresh(stores);
    }

    pub fn remove(&mut self, stores: &mut ClientStores, id: &str) {
        self.reports.remove(id);
        stores.delete_persona(id);
        self.refresh(stores);
    }

    /// Starts a persona switch: false when a switch already runs or a regular
    /// account switch holds the clients.
    pub fn start_switch(
        &mut self,
        jobs: &Jobs,
        registry: &PlatformRegistry,
        os: RuntimeOs,
        settings: &AppSettings,
        persona: Persona,
        account_switching: bool,
    ) -> bool {
        !account_switching && self.start(jobs, registry, os, settings, persona, CloseGame::NO)
    }

    /// [`Self::start_switch`] for the Steam step of a persona, once the user
    /// agreed to close the running game.
    pub fn start_closing_game(
        &mut self,
        jobs: &Jobs,
        registry: &PlatformRegistry,
        os: RuntimeOs,
        settings: &AppSettings,
        persona: Persona,
        close_game: CloseGame,
    ) -> bool {
        self.start(jobs, registry, os, settings, persona, close_game)
    }

    fn start(
        &mut self,
        jobs: &Jobs,
        registry: &PlatformRegistry,
        os: RuntimeOs,
        settings: &AppSettings,
        persona: Persona,
        close_game: CloseGame,
    ) -> bool {
        if self.switching.is_some() {
            return false;
        }
        let persona = PersonaPlan::new(registry, os, settings, persona).persona;
        let mut steps = switch_steps(registry, &persona);
        for step in &mut steps {
            step.close_game.clone_from(&close_game);
        }
        if steps.is_empty() {
            return false;
        }
        let settings = settings.clone();
        let pending =
            jobs.run(move |backend| switch_to_persona_blocking(backend, &steps, &settings));
        self.switching = Some((persona, pending));
        true
    }

    /// The finished switch, once: the persona and its result (`None` when the
    /// PIN lock stopped it before anything landed). Clears the switching id.
    pub fn poll_switch(&mut self) -> Option<(Persona, Option<PersonaSwitchResult>)> {
        let (_, pending) = self.switching.as_mut()?;
        let (result, locked_first) = match pending.poll() {
            Poll::Waiting => return None,
            Poll::Ready(None) => (None, true),
            Poll::Ready(result) => (result, false),
            Poll::Gone => (None, false),
        };
        let (persona, _) = self.switching.take()?;
        for (index, assignment) in persona.assignments.iter().enumerate() {
            let status = match &result {
                Some(r) if r.succeeded.contains(&assignment.platform_id) => PersonaStep::Done,
                Some(r) => r
                    .failed
                    .iter()
                    .find(|f| f.platform_id == assignment.platform_id)
                    .map_or(PersonaStep::Unattempted, |f| f.status),
                None if locked_first && index == 0 => PersonaStep::Locked,
                None => PersonaStep::Unattempted,
            };
            self.record(&persona.id, assignment, status);
        }
        Some((persona, result))
    }
}

/// A persona slot of the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonaPlatform {
    pub id: String,
    pub name: String,
    pub accent: String,
}

/// The platforms a persona can use: implemented, usable on this OS and
/// enabled.
pub fn persona_platforms(
    registry: &PlatformRegistry,
    os: RuntimeOs,
    settings: &AppSettings,
) -> Vec<PersonaPlatform> {
    registry
        .defs()
        .iter()
        .filter(|def| {
            def.implemented
                && def.supported_os.contains(&os)
                && settings.enabled_platforms.contains(&def.id)
        })
        .map(|def| PersonaPlatform {
            id: def.id.clone(),
            name: def.name.clone(),
            accent: def.accent.clone(),
        })
        .collect()
}

/// Filter a copy at both the request and execution boundaries. A platform
/// enabled after confirmation must never enlarge the approved list.
pub struct PersonaPlan {
    pub persona: Persona,
    pub skipped: Vec<String>,
}

impl PersonaPlan {
    pub fn new(
        registry: &PlatformRegistry,
        os: RuntimeOs,
        settings: &AppSettings,
        mut persona: Persona,
    ) -> Self {
        let platforms = persona_platforms(registry, os, settings);
        let mut skipped = Vec::new();
        persona.assignments.retain(|a| {
            if platforms.iter().any(|p| p.id == a.platform_id) {
                return true;
            }
            if let Some(def) = registry.definition(&a.platform_id) {
                skipped.push(def.name.clone());
            }
            false
        });
        Self { persona, skipped }
    }
}

/// The personas panel and the confirmed switch.
#[derive(Debug, Clone, Default)]
pub struct PersonaSwitch {
    pub show_personas: bool,
    awaiting_confirm: Option<(ConfirmTicket, Persona)>,
}

impl PersonaSwitch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the panel, closing settings and bulk edit; nothing when
    /// personas are off.
    pub fn open_personas(&mut self, personas_enabled: bool, settings_open: bool) -> Vec<AppEffect> {
        if !personas_enabled {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if settings_open {
            effects.push(AppEffect::CloseSettingsPanel);
        }
        effects.push(AppEffect::CloseBulkEdit);
        self.show_personas = true;
        effects
    }

    /// Asks for confirmation (several game clients relaunch). Nothing while
    /// any switch runs.
    pub fn handle_switch_persona(
        &mut self,
        dialogs: &mut AppDialogs,
        registry: &PlatformRegistry,
        plan: PersonaPlan,
        personas_switching: bool,
        account_switching: bool,
    ) -> Vec<AppEffect> {
        let mut effects = Vec::new();
        if personas_switching || account_switching {
            return effects;
        }
        let PersonaPlan { persona, skipped } = plan;
        let names = persona
            .assignments
            .iter()
            .filter_map(|a| registry.definition(&a.platform_id))
            .map(|def| def.name.as_str())
            .collect::<Vec<_>>();
        if names.is_empty() {
            effects.push(AppEffect::Toast(Toast::new(
                Text::with("personas.switchFailed", [("name", persona.name.clone())]),
                ToastKind::Error,
            )));
            return effects;
        }
        let mut params = vec![
            ("name", persona.name.clone()),
            ("platforms", names.join(", ")),
        ];
        let key = if skipped.is_empty() {
            "personas.switchConfirmMessage"
        } else {
            params.push(("skipped", skipped.join(", ")));
            "personas.switchConfirmSkipped"
        };
        let ticket = dialogs.request_confirm(
            ConfirmConfig {
                title: Text::key("personas.switchConfirmTitle"),
                message: Text::with(key, params),
                confirm_label: Some(Text::key("personas.switchConfirmAction")),
                confirm_color: None,
            },
            &mut effects,
        );
        self.awaiting_confirm = Some((ticket, persona));
        effects
    }

    /// Second half, on [`AppEffect::ConfirmSettled`]: the persona to hand to
    /// [`PersonaController::start_switch`] when the ticket is ours and was
    /// accepted.
    pub fn confirm_settled(&mut self, ticket: ConfirmTicket, allowed: bool) -> Option<Persona> {
        let (awaited, _) = self.awaiting_confirm.as_ref()?;
        if *awaited != ticket {
            return None;
        }
        let (_, persona) = self.awaiting_confirm.take()?;
        allowed.then_some(persona)
    }

    /// The end of a switch: the telemetry counters, then the outcome toast
    /// (all landed, none, or which platforms failed).
    pub fn finish_switch(
        persona: &Persona,
        result: Option<&PersonaSwitchResult>,
        platforms: &[PersonaPlatform],
    ) -> Vec<AppEffect> {
        let Some(result) = result else {
            return Vec::new();
        };
        let mut effects = vec![AppEffect::TrackPersonaSwitch {
            platforms: persona.assignments.len() as u64,
            succeeded: result.succeeded.len() as u64,
        }];
        let name = persona.name.clone();
        // A successful retry says nothing about the other platforms.
        let toast = if persona.assignments.len() == 1 && result.succeeded.len() == 1 {
            let id = &result.succeeded[0];
            let platform = platforms
                .iter()
                .find(|p| &p.id == id)
                .map_or(id, |p| &p.name);
            Toast::new(
                Text::with("personas.stepDone", [("platform", platform.as_str())]),
                ToastKind::Success,
            )
        } else if result.failed.is_empty() {
            Toast::new(
                Text::with("personas.switched", [("name", name)]),
                ToastKind::Success,
            )
        } else if result.failed.len() == 1 && result.failed[0].status == PersonaStep::SignInRequired
        {
            Toast::new(
                Text::with("personas.stepSignIn", [("platform", "Riot")]),
                ToastKind::Info,
            )
        } else if result.succeeded.is_empty() {
            Toast::new(
                Text::with("personas.switchFailed", [("name", name)]),
                ToastKind::Error,
            )
        } else {
            let failed = result
                .failed
                .iter()
                .map(|failure| {
                    platforms
                        .iter()
                        .find(|platform| platform.id == failure.platform_id)
                        .map_or(failure.platform_id.clone(), |platform| {
                            platform.name.clone()
                        })
                })
                .collect::<Vec<_>>()
                .join(", ");
            Toast::new(
                Text::with(
                    "personas.switchPartial",
                    [("name", name), ("failed", failed)],
                ),
                ToastKind::Default,
            )
        };
        effects.push(AppEffect::Toast(toast));
        effects
    }
}
