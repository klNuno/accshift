//! Personas: the persona actions and the persona switch, run on the mock
//! backend through a scripted wrapper.

mod support;

use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::actions::dialogs::AppDialogs;
use accshift_app::actions::personas::{
    persona_platforms, switch_steps, switch_to_persona_blocking, PersonaController, PersonaPlan,
    PersonaPlatform, PersonaStep, PersonaSwitch, PersonaSwitchFailure, PersonaSwitchResult,
};
use accshift_app::actions::AppEffect;
use accshift_app::jobs::Jobs;
use accshift_app::personas::{Persona, PersonaAssignment, PersonaInput, PersonaPatch};
use accshift_app::platforms::{PlatformAccount, PlatformRegistry, RuntimeOs};
use accshift_app::storage;
use accshift_app::stores::{ClientStores, StoreContext};
use accshift_app::text::Text;
use accshift_app::Backend;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::scripted::Scripted;

fn persona(assignments: &[(&str, &str)]) -> Persona {
    Persona {
        id: "persona-1".into(),
        name: "Main".into(),
        color: String::new(),
        image: None,
        assignments: assignments
            .iter()
            .map(|(platform_id, account_id)| PersonaAssignment {
                platform_id: (*platform_id).into(),
                account_id: (*account_id).into(),
            })
            .collect(),
    }
}

fn plan(target: Persona) -> PersonaPlan {
    let backend = support::mock("demo");
    PersonaPlan::new(
        &PlatformRegistry::shipped(),
        RuntimeOs::Windows,
        stores_of(&backend).settings(),
        target,
    )
}

fn steam_accounts(backend: &dyn Backend, registry: &PlatformRegistry) -> Vec<PlatformAccount> {
    registry
        .adapter("steam")
        .unwrap()
        .load_accounts(backend)
        .unwrap()
}

fn stores_of(backend: &dyn Backend) -> ClientStores {
    let (storage, _) = storage::initialize(backend, None, None, true);
    ClientStores::new(storage, StoreContext::shipped())
}

// The persona actions.

#[test]
fn switches_with_the_adapters_resolved_account() {
    // The dev scenario's Steam accounts have login names; demo's are blank.
    let backend = support::scripted("dev");
    let registry = PlatformRegistry::shipped();
    let account = steam_accounts(&backend, &registry)
        .into_iter()
        .find(|account| !account.username.is_empty() && account.username != account.id)
        .expect("a Steam account with a login name");
    let settings = stores_of(&backend).settings().clone();
    let steps = switch_steps(&registry, &persona(&[("steam", &account.id)]));
    backend.clear_log();

    let result = switch_to_persona_blocking(&backend, &steps, &settings);

    assert_eq!(
        result,
        Some(PersonaSwitchResult {
            succeeded: vec!["steam".into()],
            failed: vec![]
        })
    );
    // Steam switches by login name, never by the steam id.
    let calls = backend.calls("platform_switch_account");
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].contains(&format!("{:?}", account.username)),
        "{calls:?}"
    );
}

#[test]
fn fails_the_assignment_instead_of_switching_an_unresolved_id() {
    let backend = support::scripted("demo");
    let registry = PlatformRegistry::shipped();
    let settings = stores_of(&backend).settings().clone();
    let steps = switch_steps(&registry, &persona(&[("steam", "steam-id")]));
    backend.clear_log();

    let result = switch_to_persona_blocking(&backend, &steps, &settings).unwrap();

    assert!(backend.calls("platform_switch_account").is_empty());
    assert!(result.succeeded.is_empty());
    assert_eq!(result.failed[0].platform_id, "steam");
    assert!(result.failed[0].error.contains("steam/steam-id"));
}

#[test]
fn reports_the_switch_in_flight_until_every_platform_is_done() {
    let backend = Arc::new(support::scripted("demo"));
    let registry = PlatformRegistry::shipped();
    let account = steam_accounts(backend.as_ref(), &registry).remove(0);
    let settings = stores_of(backend.as_ref()).settings().clone();
    let jobs = Jobs::new(backend.clone() as Arc<dyn Backend>, 1, || {});
    let mut controller = PersonaController::new(&stores_of(backend.as_ref()));
    let target = persona(&[("steam", &account.id)]);

    assert!(controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        &settings,
        target.clone(),
        false
    ));
    assert!(controller.switching());
    assert_eq!(controller.switching_persona_id(), Some("persona-1"));
    // A second start while one runs is refused.
    assert!(!controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        &settings,
        target,
        false
    ));

    let deadline = Instant::now() + Duration::from_secs(10);
    let (done, result) = loop {
        if let Some(done) = controller.poll_switch() {
            break done;
        }
        assert!(Instant::now() < deadline, "switch never finished");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(done.id, "persona-1");
    assert_eq!(result.unwrap().succeeded, vec!["steam".to_string()]);
    assert!(!controller.switching());
    assert_eq!(controller.poll_switch(), None);
}

#[test]
fn stops_quietly_when_the_backend_is_locked_by_the_pin() {
    let backend = support::scripted("demo");
    let registry = PlatformRegistry::shipped();
    let account = steam_accounts(&backend, &registry).remove(0);
    let settings = stores_of(&backend).settings().clone();
    backend.push(
        "platform_switch_account",
        Err("pin_locked: Accshift is locked. Enter the PIN to switch accounts."),
    );
    let steps = switch_steps(
        &registry,
        &persona(&[("steam", &account.id), ("riot", "riot-1")]),
    );
    backend.clear_log();

    assert_eq!(
        switch_to_persona_blocking(&backend, &steps, &settings),
        None
    );
    assert_eq!(backend.calls("platform_switch_account").len(), 1);
}

#[test]
fn a_pin_lock_after_a_landed_platform_reports_and_stops() {
    let backend = support::scripted("demo");
    let registry = PlatformRegistry::shipped();
    let account = steam_accounts(&backend, &registry).remove(0);
    let settings = stores_of(&backend).settings().clone();
    let steps = switch_steps(
        &registry,
        &persona(&[
            ("steam", &account.id),
            ("riot", "riot-1"),
            ("riot", "riot-2"),
        ]),
    );
    backend.push("platform_switch_account", Ok(Value::Null));
    backend.push("platform_switch_account", Err("pin_locked: locked"));

    let result = switch_to_persona_blocking(&backend, &steps, &settings).unwrap();
    assert_eq!(result.succeeded, vec!["steam".to_string()]);
    assert_eq!(
        result.failed,
        vec![PersonaSwitchFailure {
            platform_id: "riot".into(),
            error: "pin_locked: locked".into(),
            status: PersonaStep::Locked,
        }]
    );
}

// Regression: the toast named Steam as failed under the question about its
// running game.
#[test]
fn a_running_game_is_taken_out_of_the_failures() {
    let fail = |id: &str, error: &str| PersonaSwitchFailure {
        platform_id: id.into(),
        error: error.into(),
        status: PersonaStep::Failed,
    };
    let mut result = PersonaSwitchResult {
        succeeded: vec![],
        failed: vec![
            fail("steam", "A Steam game is running: Portal 2"),
            fail("riot", "x"),
        ],
    };
    assert_eq!(result.take_running_game().as_deref(), Some("Portal 2"));
    assert_eq!(result.failed, [fail("riot", "x")]);
    assert_eq!(result.take_running_game(), None);
}

#[test]
fn keeps_the_assignment_of_a_platform_this_launch_did_not_load() {
    // A user descriptor that failed to load is missing from the context.
    let backend = support::scripted("demo");
    let mut stores = stores_of(&backend);
    let stored = serde_json::json!([{
        "id": "p1",
        "name": "Main",
        "assignments": [
            { "platformId": "steam", "accountId": "s1" },
            { "platformId": "my-launcher", "accountId": "m1" },
        ],
    }]);
    let loaded = accshift_app::personas::sanitize_personas(&stored);
    assert_eq!(loaded[0].assignments.len(), 2);

    // A later write of the list keeps it on disk.
    let created = stores.create_persona(PersonaInput {
        name: "Alt".into(),
        assignments: loaded[0].assignments.clone(),
        ..PersonaInput::default()
    });
    let kept = stores
        .personas()
        .iter()
        .find(|persona| persona.id == created.id)
        .expect("the persona is stored");
    assert!(kept
        .assignments
        .iter()
        .any(|assignment| assignment.platform_id == "my-launcher"));

    // The switch leaves the unloaded platform out.
    let steps = switch_steps(&PlatformRegistry::shipped(), &loaded[0]);
    let platforms: Vec<&str> = steps.iter().map(|step| step.platform_id.as_str()).collect();
    assert_eq!(platforms, ["steam"]);
}

#[test]
fn disabled_persona_platforms_do_not_start_until_reenabled() {
    let backend = Arc::new(support::scripted("demo"));
    let registry = PlatformRegistry::shipped();
    let stores = stores_of(backend.as_ref());
    let mut settings = stores.settings().clone();
    let jobs = Jobs::new(backend.clone() as Arc<dyn Backend>, 1, || {});
    let mut controller = PersonaController::new(&stores);
    let target = persona(&[("riot", "riot-2")]);
    settings.enabled_platforms = vec!["steam".into()];
    backend.clear_log();
    assert!(!controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        &settings,
        target.clone(),
        false
    ));
    assert!(backend.calls("platform_switch_account").is_empty());
    settings.enabled_platforms.push("riot".into());
    assert!(controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        &settings,
        target,
        false
    ));
    drop(jobs);
    assert_eq!(backend.calls("platform_switch_account").len(), 1);
}

#[test]
fn persona_report_merges_a_single_retry_without_replaying_successes() {
    let backend = Arc::new(support::scripted("demo"));
    let registry = PlatformRegistry::shipped();
    let stores = stores_of(backend.as_ref());
    let jobs = Jobs::new(backend.clone() as Arc<dyn Backend>, 1, || {});
    let mut controller = PersonaController::new(&stores);
    let target = persona(&[
        ("riot", "riot-2"),
        ("steam", "76561198000000002"),
        ("roblox", "1000000002"),
    ]);
    backend.push("platform_switch_account", Ok(Value::Null));
    backend.push("platform_switch_account", Err("Steam is still running"));
    backend.push("platform_switch_account", Ok(Value::Null));
    let run = |ctl: &mut PersonaController, p| {
        assert!(ctl.start_switch(
            &jobs,
            &registry,
            RuntimeOs::Windows,
            stores.settings(),
            p,
            false
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        while ctl.poll_switch().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    run(&mut controller, target.clone());
    let statuses = |ctl: &PersonaController| {
        target
            .assignments
            .iter()
            .map(|a| ctl.status(&target.id, a).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        statuses(&controller),
        [PersonaStep::Done, PersonaStep::Failed, PersonaStep::Done]
    );
    assert_eq!(backend.calls("platform_switch_account").len(), 3);
    backend.clear_log();
    run(&mut controller, persona(&[("steam", "76561198000000002")]));
    let calls = backend.calls("platform_switch_account");
    assert_eq!(calls.len(), 1);
    assert!(calls[0].contains("steam"));
    assert_eq!(statuses(&controller), [PersonaStep::Done; 3]);

    // A manual Riot sign-in cannot be reported as a generic failure or success.
    backend.push(
        "platform_switch_account",
        Err(accshift_core::platforms::RIOT_SIGN_IN_REQUIRED),
    );
    run(&mut controller, persona(&[("riot", "riot-2")]));
    assert_eq!(statuses(&controller)[0], PersonaStep::SignInRequired);

    // Only the launcher stayed closed: the account is the one asked for.
    backend.push(
        "platform_switch_account",
        Err("The account is switched, but its launcher did not start: Could not launch it"),
    );
    run(&mut controller, persona(&[("riot", "riot-2")]));
    assert_eq!(statuses(&controller)[0], PersonaStep::Done);

    // A new interrupted run must replace the old successes, including
    // platforms never reached. A retry of Steam cannot also start Roblox.
    backend.clear_log();
    backend.push("platform_switch_account", Ok(Value::Null));
    backend.push("platform_switch_account", Err("pin_locked: locked"));
    run(&mut controller, target.clone());
    assert_eq!(
        statuses(&controller),
        [
            PersonaStep::Done,
            PersonaStep::Locked,
            PersonaStep::Unattempted
        ]
    );
    assert_eq!(backend.calls("platform_switch_account").len(), 2);
    backend.clear_log();
    run(&mut controller, persona(&[("steam", "76561198000000002")]));
    assert_eq!(
        statuses(&controller),
        [
            PersonaStep::Done,
            PersonaStep::Done,
            PersonaStep::Unattempted
        ]
    );
    assert_eq!(backend.calls("platform_switch_account").len(), 1);
}

#[test]
fn persona_confirmation_names_disabled_platforms_and_never_approves_them() {
    let backend = support::mock("demo");
    let registry = PlatformRegistry::shipped();
    let mut settings = stores_of(&backend).settings().clone();
    settings.enabled_platforms = vec!["steam".into()];
    let target = persona(&[("steam", "s1"), ("riot", "r1")]);
    let plan = PersonaPlan::new(&registry, RuntimeOs::Windows, &settings, target.clone());
    let mut switch = PersonaSwitch::new();
    let mut dialogs = AppDialogs::new();
    switch.handle_switch_persona(&mut dialogs, &registry, plan, false, false);
    assert_eq!(
        dialogs.confirm_dialog().unwrap().message,
        Text::with(
            "personas.switchConfirmSkipped",
            [
                ("name", "Main"),
                ("platforms", "Steam"),
                ("skipped", "Riot Games")
            ]
        )
    );
    let approved = switch
        .confirm_settled(dialogs.pending_confirm().unwrap(), true)
        .unwrap();
    assert_eq!(approved.assignments, target.assignments[..1]);
    settings.enabled_platforms = vec!["riot".into()];
    assert!(
        PersonaPlan::new(&registry, RuntimeOs::Windows, &settings, approved)
            .persona
            .assignments
            .is_empty()
    );
    assert_eq!(target.assignments.len(), 2);
}

#[test]
fn persona_pin_stop_keeps_earlier_failures_and_leaves_later_steps_unattempted() {
    let backend = support::scripted("demo");
    let registry = PlatformRegistry::shipped();
    let settings = stores_of(&backend).settings().clone();
    let steps = switch_steps(
        &registry,
        &persona(&[
            ("steam", "missing"),
            ("riot", "riot-2"),
            ("roblox", "never"),
        ]),
    );
    backend.push("platform_switch_account", Err("pin_locked: locked"));
    let result = switch_to_persona_blocking(&backend, &steps, &settings)
        .expect("a PIN interruption lost the preceding Steam failure");
    assert_eq!(result.failed.len(), 2);
    assert_eq!(result.failed[0].platform_id, "steam");
    assert_eq!(result.failed[1].platform_id, "riot");
    assert_eq!(backend.calls("platform_switch_account").len(), 1);
}

#[test]
fn refuses_to_start_while_an_account_switch_is_running() {
    let backend = Arc::new(support::scripted("demo"));
    let registry = PlatformRegistry::shipped();
    let settings = stores_of(backend.as_ref()).settings().clone();
    let jobs = Jobs::new(backend.clone() as Arc<dyn Backend>, 1, || {});
    let mut controller = PersonaController::new(&stores_of(backend.as_ref()));
    backend.clear_log();

    assert!(!controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        &settings,
        persona(&[]),
        true
    ));
    assert!(!controller.switching());
    assert_eq!(controller.poll_switch(), None);
}

#[test]
fn a_persona_without_known_steps_does_not_start_a_job() {
    let backend = Arc::new(support::scripted("demo"));
    let registry = PlatformRegistry::shipped();
    let stores = stores_of(backend.as_ref());
    let jobs = Jobs::new(backend as Arc<dyn Backend>, 1, || {});
    let mut controller = PersonaController::new(&stores);
    assert!(!controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        stores.settings(),
        persona(&[("missing", "m1")]),
        false
    ));
    assert!(!controller.switching());
    assert_eq!(controller.poll_switch(), None);
}

#[test]
fn a_persona_without_known_steps_shows_failure_instead_of_a_confirmation() {
    let mut switch = PersonaSwitch::new();
    let mut dialogs = AppDialogs::new();
    let effects = switch.handle_switch_persona(
        &mut dialogs,
        &PlatformRegistry::shipped(),
        plan(persona(&[("missing", "m1")])),
        false,
        false,
    );
    assert_eq!(
        effects,
        vec![AppEffect::Toast(Toast::new(
            Text::with("personas.switchFailed", [("name", "Main")]),
            ToastKind::Error,
        ))]
    );
    assert!(dialogs.confirm_dialog().is_none());
}

#[test]
fn persona_confirmation_counts_only_known_steps() {
    let mut switch = PersonaSwitch::new();
    let mut dialogs = AppDialogs::new();
    switch.handle_switch_persona(
        &mut dialogs,
        &PlatformRegistry::shipped(),
        plan(persona(&[("steam", "s1"), ("missing", "m1")])),
        false,
        false,
    );
    assert_eq!(
        dialogs.confirm_dialog().unwrap().message,
        Text::with(
            "personas.switchConfirmMessage",
            [
                ("name", accshift_app::i18n::TranslationValue::from("Main")),
                (
                    "platforms",
                    accshift_app::i18n::TranslationValue::from("Steam")
                ),
            ],
        )
    );
}

#[test]
fn persona_telemetry_counts_only_known_steps_without_erasing_saved_assignments() {
    let backend = Arc::new(support::scripted("demo"));
    let registry = PlatformRegistry::shipped();
    let account = steam_accounts(backend.as_ref(), &registry).remove(0);
    let mut stores = stores_of(backend.as_ref());
    let target = stores.create_persona(PersonaInput {
        name: "Main".into(),
        assignments: persona(&[("steam", &account.id), ("missing", "m1")]).assignments,
        ..PersonaInput::default()
    });
    let jobs = Jobs::new(backend as Arc<dyn Backend>, 1, || {});
    let mut controller = PersonaController::new(&stores);
    assert!(controller.start_switch(
        &jobs,
        &registry,
        RuntimeOs::Windows,
        stores.settings(),
        target.clone(),
        false
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    let (done, result) = loop {
        if let Some(done) = controller.poll_switch() {
            break done;
        }
        assert!(Instant::now() < deadline, "switch never finished");
        std::thread::sleep(Duration::from_millis(5));
    };
    let effects = PersonaSwitch::finish_switch(&done, result.as_ref(), &[]);
    assert_eq!(
        effects[0],
        AppEffect::TrackPersonaSwitch {
            platforms: 1,
            succeeded: 1
        }
    );
    assert_eq!(
        stores
            .personas()
            .iter()
            .find(|p| p.id == target.id)
            .unwrap()
            .assignments
            .len(),
        2
    );
}

#[test]
fn controller_keeps_its_list_in_step_with_the_store() {
    let backend = support::mock("demo");
    let mut stores = stores_of(&backend);
    let mut controller = PersonaController::new(&stores);
    let before = controller.personas().len();
    let created = controller.create(
        &mut stores,
        PersonaInput {
            name: "Work".into(),
            color: String::new(),
            image: None,
            assignments: vec![],
        },
    );
    assert_eq!(controller.personas().len(), before + 1);
    controller.update(
        &mut stores,
        &created.id,
        &PersonaPatch {
            name: Some("Office".into()),
            ..PersonaPatch::default()
        },
    );
    assert!(controller.personas().iter().any(|p| p.name == "Office"));
    controller.remove(&mut stores, &created.id);
    assert_eq!(controller.personas().len(), before);
}

// The persona switch.

#[test]
fn offers_the_implemented_enabled_platforms_of_this_os_as_slots() {
    let backend = support::mock("demo");
    let registry = PlatformRegistry::shipped();
    let mut settings = stores_of(&backend).settings().clone();
    settings.enabled_platforms = registry.defs().iter().map(|def| def.id.clone()).collect();
    let all = persona_platforms(&registry, RuntimeOs::Windows, &settings);
    let expected: Vec<PersonaPlatform> = registry
        .defs()
        .iter()
        .filter(|def| def.implemented && def.supported_os.contains(&RuntimeOs::Windows))
        .map(|def| PersonaPlatform {
            id: def.id.clone(),
            name: def.name.clone(),
            accent: def.accent.clone(),
        })
        .collect();
    assert_eq!(all, expected);
    assert!(all.iter().any(|platform| platform.id == "steam"));

    settings.enabled_platforms = vec!["riot".into(), "steam".into()];
    let ids: Vec<String> = persona_platforms(&registry, RuntimeOs::Windows, &settings)
        .into_iter()
        .map(|platform| platform.id)
        .collect();
    // Registry order, not settings order.
    assert_eq!(ids, ["steam", "riot"]);
}

#[test]
fn opens_the_panel_after_closing_settings_and_bulk_edit() {
    let mut switch = PersonaSwitch::new();
    assert_eq!(
        switch.open_personas(true, true),
        vec![AppEffect::CloseSettingsPanel, AppEffect::CloseBulkEdit]
    );
    assert!(switch.show_personas);
    switch.show_personas = false;
    assert!(switch.open_personas(false, false).is_empty());
    assert!(!switch.show_personas);
}

#[test]
fn does_nothing_without_a_confirmation() {
    let mut switch = PersonaSwitch::new();
    let mut dialogs = AppDialogs::new();
    let target = persona(&[("steam", "s1"), ("riot", "r1")]);
    assert!(switch
        .handle_switch_persona(
            &mut dialogs,
            &PlatformRegistry::shipped(),
            plan(target.clone()),
            false,
            false
        )
        .is_empty());
    let dialog = dialogs.confirm_dialog().unwrap();
    assert_eq!(
        dialog.message,
        Text::with(
            "personas.switchConfirmMessage",
            [
                ("name", accshift_app::i18n::TranslationValue::from("Main")),
                (
                    "platforms",
                    accshift_app::i18n::TranslationValue::from("Steam, Riot Games")
                )
            ]
        )
    );
    let settled = dialogs.close_confirm_dialog();
    let [AppEffect::ConfirmSettled { ticket, allowed }] = settled.as_slice() else {
        panic!("{settled:?}");
    };
    assert_eq!(switch.confirm_settled(*ticket, *allowed), None);

    // Busy: no dialog at all.
    let mut dialogs = AppDialogs::new();
    switch.handle_switch_persona(
        &mut dialogs,
        &PlatformRegistry::shipped(),
        plan(target.clone()),
        true,
        false,
    );
    switch.handle_switch_persona(
        &mut dialogs,
        &PlatformRegistry::shipped(),
        plan(target.clone()),
        false,
        true,
    );
    assert!(dialogs.confirm_dialog().is_none());

    // Accepted: the persona comes back for the controller.
    let mut dialogs = AppDialogs::new();
    switch.handle_switch_persona(
        &mut dialogs,
        &PlatformRegistry::shipped(),
        plan(target.clone()),
        false,
        false,
    );
    let ticket = dialogs.pending_confirm().unwrap();
    assert_eq!(switch.confirm_settled(ticket, true), Some(target));
}

#[test]
fn toasts_success_total_failure_and_a_partial_switch_by_platform_name() {
    let platforms = vec![
        PersonaPlatform {
            id: "steam".into(),
            name: "Steam".into(),
            accent: "#1".into(),
        },
        PersonaPlatform {
            id: "riot".into(),
            name: "Riot".into(),
            accent: "#2".into(),
        },
    ];
    let target = persona(&[("steam", "s1"), ("riot", "r1")]);
    let fail = |id: &str| PersonaSwitchFailure {
        platform_id: id.into(),
        error: "x".into(),
        status: PersonaStep::Failed,
    };

    let retry = PersonaSwitch::finish_switch(
        &persona(&[("steam", "s1")]),
        Some(&PersonaSwitchResult {
            succeeded: vec!["steam".into()],
            failed: vec![],
        }),
        &platforms,
    );
    assert_eq!(
        retry[1],
        AppEffect::Toast(Toast::new(
            Text::with("personas.stepDone", [("platform", "Steam")]),
            ToastKind::Success,
        ))
    );

    let ok = PersonaSwitch::finish_switch(
        &target,
        Some(&PersonaSwitchResult {
            succeeded: vec!["steam".into(), "riot".into()],
            failed: vec![],
        }),
        &platforms,
    );
    assert_eq!(
        ok,
        vec![
            AppEffect::TrackPersonaSwitch {
                platforms: 2,
                succeeded: 2
            },
            AppEffect::Toast(Toast::new(
                Text::with("personas.switched", [("name", "Main")]),
                ToastKind::Success
            ))
        ]
    );

    let failed = PersonaSwitch::finish_switch(
        &target,
        Some(&PersonaSwitchResult {
            succeeded: vec![],
            failed: vec![fail("steam"), fail("riot")],
        }),
        &platforms,
    );
    assert_eq!(
        failed[1],
        AppEffect::Toast(Toast::new(
            Text::with("personas.switchFailed", [("name", "Main")]),
            ToastKind::Error
        ))
    );

    let partial = PersonaSwitch::finish_switch(
        &target,
        Some(&PersonaSwitchResult {
            succeeded: vec!["steam".into()],
            failed: vec![fail("riot"), fail("gog")],
        }),
        &platforms,
    );
    assert_eq!(
        partial[1],
        AppEffect::Toast(Toast::new(
            Text::with(
                "personas.switchPartial",
                [("name", "Main"), ("failed", "Riot, gog")]
            ),
            ToastKind::Default
        ))
    );

    assert!(PersonaSwitch::finish_switch(&target, None, &platforms).is_empty());
}

#[test]
fn telemetry_counter_reaches_the_backend() {
    let backend = support::scripted("demo");
    let _ = backend.telemetry_track_persona_switch(2, 1);
    assert_eq!(backend.calls("telemetry_track_persona_switch"), ["(2, 1)"]);
    let _ = Scripted::new(support::mock("demo"));
}
