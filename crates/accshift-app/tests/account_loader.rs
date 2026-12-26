//! The account loader: each backend call is split into its begin and finish
//! halves, so a test can finish them in any order it needs.

use accshift_app::accounts::avatars::ProfileSource;
use accshift_app::accounts::loader::{
    AccountLoader, AddOutcome, LoadOptions, LoaderHooks, SwitchStatus,
};
use accshift_app::error::BackendError;
use accshift_app::i18n::Locale;
use accshift_app::platforms::warnings::WarningPresentation;
use accshift_app::platforms::{
    AddAccountResult, AddFlowStatus, CachedPlatformProfile, PlatformAccount, StartupSnapshot,
};
use accshift_app::text::Text;
use accshift_core::lock::LockError;
use std::collections::BTreeMap;

struct Hooks(&'static str);

impl ProfileSource for Hooks {
    fn cached_profile(&self, _account_id: &str) -> Option<CachedPlatformProfile> {
        None
    }
    fn has_profile_info(&self) -> bool {
        false
    }
}

impl LoaderHooks for Hooks {
    fn platform_id(&self) -> &str {
        self.0
    }
    fn no_accounts_toast(&self) -> Option<Text> {
        None
    }
    fn switch_error_toast(&self, _message: &str) -> Option<Text> {
        None
    }
    fn cached_warning_states(&self) -> Option<BTreeMap<String, WarningPresentation>> {
        None
    }
    fn has_warnings(&self) -> bool {
        false
    }
}

fn account(id: &str, name: &str) -> PlatformAccount {
    PlatformAccount {
        id: id.into(),
        display_name: name.into(),
        username: id.into(),
        last_login_at_sec: None,
        previous_session: false,
    }
}

fn alice() -> PlatformAccount {
    account("alice", "Alice")
}

fn bob() -> PlatformAccount {
    account("bob", "Bob")
}

fn snapshot(
    accounts: Vec<PlatformAccount>,
    current: &str,
) -> Result<StartupSnapshot, BackendError> {
    Ok(StartupSnapshot {
        accounts,
        current_account: current.into(),
    })
}

// ------------------------------------------------------------ add flow

#[test]
fn coalesces_duplicate_add_requests_while_setup_is_starting() {
    let hooks = Hooks("steam");
    let mut loader = AccountLoader::new(Some("steam".into()));

    let first = loader.begin_add().expect("first add starts");
    assert!(loader.begin_add().is_none(), "the duplicate is dropped");
    assert!(loader.adding());

    let outcome = loader.finish_add(
        &first,
        Ok(AddAccountResult {
            setup_status: Some(AddFlowStatus {
                setup_id: "setup-1".into(),
                state: "waiting_for_login".into(),
                account_id: None,
                account_display_name: None,
                error_message: None,
                already_listed: false,
            }),
        }),
        "Steam",
        false,
        &hooks,
    );

    assert!(matches!(outcome, AddOutcome::SetupStarted(status) if status.setup_id == "setup-1"));
    assert!(!loader.adding());
}

// ------------------------------------------------------------ load and switch

fn riot_loader() -> AccountLoader {
    AccountLoader::new(Some("riot".into()))
}

#[test]
fn clears_loading_when_a_switch_lands_while_a_load_is_in_flight() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();

    let load = loader.begin_load(&hooks, LoadOptions::default());
    assert!(loader.loading());
    let switch = loader.begin_switch(&bob()).expect("switch starts");
    loader.finish_switch(&switch, Ok(()), &hooks);
    loader.finish_load(
        &load,
        snapshot(vec![alice(), bob()], "alice"),
        &hooks,
        None,
        0.0,
    );

    assert!(!loader.loading());
    assert_eq!(loader.accounts(), [alice(), bob()]);
}

#[test]
fn keeps_the_switched_account_over_a_snapshot_read_before_the_switch() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();

    let load = loader.begin_load(&hooks, LoadOptions::default());
    let switch = loader.begin_switch(&bob()).unwrap();
    loader.finish_switch(&switch, Ok(()), &hooks);
    loader.finish_load(
        &load,
        snapshot(vec![alice(), bob()], "alice"),
        &hooks,
        None,
        0.0,
    );

    assert_eq!(loader.current_account(), "bob");
}

#[test]
fn keeps_the_account_a_load_read_when_the_switch_is_refused() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();

    let load = loader.begin_load(&hooks, LoadOptions::default());
    let switch = loader.begin_switch(&bob()).unwrap();
    let outcome = loader.finish_switch(
        &switch,
        Err(BackendError::new("pin_locked: locked")),
        &hooks,
    );
    loader.finish_load(
        &load,
        snapshot(vec![alice(), bob()], "alice"),
        &hooks,
        None,
        0.0,
    );

    assert_eq!(outcome.report.status, SwitchStatus::Locked);
    assert!(
        outcome.report.feedback.is_none(),
        "a PIN refusal shows no toast"
    );
    assert_eq!(loader.current_account(), "alice");
}

#[test]
fn still_lets_a_newer_load_supersede_an_older_one() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();

    let older = loader.begin_load(&hooks, LoadOptions::default());
    let newer = loader.begin_load(&hooks, LoadOptions::default());
    loader.finish_load(&newer, snapshot(vec![bob()], "bob"), &hooks, None, 0.0);
    let stale = loader.finish_load(&older, snapshot(vec![alice()], "alice"), &hooks, None, 0.0);

    assert!(!stale.applied);
    assert_eq!(loader.accounts(), [bob()]);
    assert_eq!(loader.current_account(), "bob");
    assert!(!loader.loading());
}

// ------------------------------------------------------------ platform change

#[test]
fn changing_tabs_releases_both_phases_of_an_add() {
    let steam = Hooks("steam");
    let riot = Hooks("riot");
    for waiting_for_reload in [false, true] {
        let mut loader = AccountLoader::new(Some("steam".into()));
        let add = loader.begin_add().unwrap();
        let old_reload = if waiting_for_reload {
            let AddOutcome::Reload(load) =
                loader.finish_add(&add, Ok(AddAccountResult::default()), "Steam", true, &steam)
            else {
                panic!("expected the add's reload")
            };
            Some(load)
        } else {
            None
        };
        loader.set_adapter(Some("riot".into()));
        loader.clear_for_platform_change();
        assert!(!loader.adding(), "a new tab must be able to add");
        let _new_add = loader.begin_add().expect("an add on the new tab starts");
        if let Some(old_reload) = old_reload {
            loader.finish_load(
                &old_reload,
                snapshot(vec![alice()], "alice"),
                &riot,
                None,
                0.0,
            );
            assert!(loader.adding(), "the old reload cannot release the new add");
        }
    }
}

#[test]
fn late_add_results_leave_the_new_tab_alone_and_returning_reloads_the_added_account() {
    let steam = Hooks("steam");
    let riot = Hooks("riot");
    let setup = AddAccountResult {
        setup_status: Some(AddFlowStatus {
            setup_id: "old-setup".into(),
            state: "waiting_for_login".into(),
            account_id: None,
            account_display_name: None,
            error_message: None,
            already_listed: false,
        }),
    };
    for result in [
        Ok(AddAccountResult::default()),
        Ok(setup),
        Err(BackendError::new("old error")),
    ] {
        let mut loader = AccountLoader::new(Some("steam".into()));
        let add = loader.begin_add().unwrap();
        loader.set_adapter(Some("riot".into()));
        loader.clear_for_platform_change();
        let riot_load = loader.begin_load(&riot, LoadOptions::default());
        let outcome = loader.finish_add(&add, result.clone(), "Steam", true, &steam);
        match result {
            Err(_) => assert!(matches!(outcome, AddOutcome::Failed(_))),
            Ok(result) => assert_eq!(
                outcome,
                result
                    .setup_status
                    .map_or(AddOutcome::Done, AddOutcome::SetupStarted)
            ),
        }
        assert_eq!(loader.error(), None);
        assert!(
            loader
                .finish_load(&riot_load, snapshot(vec![bob()], "bob"), &riot, None, 0.0)
                .applied
        );
        assert_eq!(loader.accounts(), [bob()]);

        // The completed backend add is not cancelled: the next visit reads
        // the saved list, including its new account, as a fresh snapshot.
        loader.set_adapter(Some("steam".into()));
        loader.clear_for_platform_change();
        let returned = loader.begin_load(&steam, LoadOptions::default());
        let added = account("new", "New account");
        assert!(
            loader
                .finish_load(
                    &returned,
                    snapshot(vec![alice(), added.clone()], "new"),
                    &steam,
                    None,
                    0.0
                )
                .applied
        );
        assert_eq!(loader.accounts(), [alice(), added]);
        assert_eq!(loader.current_account(), "new");

        // An even older add cannot complete an add from the new visit.
        let _new_add = loader.begin_add().unwrap();
        assert_eq!(
            loader.finish_add(&add, Ok(AddAccountResult::default()), "Steam", true, &steam),
            AddOutcome::Done
        );
        assert!(loader.adding());
    }
}

#[test]
fn names_the_platform_the_accounts_came_from_not_the_one_active_at_the_end() {
    // The tab moved to another platform while Steam's load ran: the folder
    // sync after the load must target Steam.
    let steam = Hooks("steam");
    let riot = Hooks("riot");
    let mut loader = AccountLoader::new(Some("steam".into()));

    let load = loader.begin_load(&steam, LoadOptions::default());
    loader.set_adapter(Some("riot".into()));
    let outcome = loader.finish_load(&load, snapshot(vec![alice()], "alice"), &riot, None, 0.0);

    assert_eq!(outcome.after_load.as_deref(), Some("steam"));
}

// ------------------------------------------------------------ failures

#[test]
fn switch_result_manual_login_clears_the_previous_active_account() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();
    let load = loader.begin_load(&hooks, LoadOptions::default());
    loader.finish_load(
        &load,
        snapshot(vec![alice(), bob()], "alice"),
        &hooks,
        None,
        0.0,
    );
    let ticket = loader.begin_switch(&bob()).unwrap();
    let outcome = loader.finish_switch(
        &ticket,
        Err(accshift_core::platforms::RIOT_SIGN_IN_REQUIRED.into()),
        &hooks,
    );
    assert_eq!(outcome.report.status, SwitchStatus::SignInRequired);
    assert_eq!(loader.current_account(), "");
    assert_eq!(loader.error(), None);
    assert_eq!(
        outcome.report.feedback.unwrap().text.key_str(),
        Some("riot.switchSignInRequired")
    );
}

#[test]
fn switch_result_without_a_launcher_marks_the_new_account() {
    for (why, key) in [
        ("Could not launch Petit Planet", "toast.switchedNotStarted"),
        (
            "Could not locate Petit Planet executable",
            "toast.addAccountClientMissing",
        ),
    ] {
        let hooks = Hooks("petitplanet");
        let mut loader = AccountLoader::new(Some("petitplanet".into()));
        let load = loader.begin_load(&hooks, LoadOptions::default());
        loader.finish_load(
            &load,
            snapshot(vec![alice(), bob()], "alice"),
            &hooks,
            None,
            0.0,
        );
        let ticket = loader.begin_switch(&bob()).unwrap();
        let error = format!("The account is switched, but its launcher did not start: {why}");
        let outcome = loader.finish_switch(&ticket, Err(BackendError::new(error)), &hooks);
        assert_eq!(outcome.report.status, SwitchStatus::NotStarted);
        assert_eq!(loader.current_account(), "bob");
        assert_eq!(
            outcome.report.feedback.unwrap().text.key_str(),
            Some(key),
            "{why}"
        );
    }
}

#[test]
fn switch_result_refusal_does_not_report_a_load_error() {
    let hooks = Hooks("steam");
    let mut loader = AccountLoader::new(Some("steam".into()));
    let load = loader.begin_load(&hooks, LoadOptions::default());
    loader.finish_load(
        &load,
        snapshot(vec![alice(), bob()], "alice"),
        &hooks,
        None,
        0.0,
    );
    let ticket = loader.begin_switch(&bob()).unwrap();
    let outcome = loader.finish_switch(&ticket, Err("Steam is still running".into()), &hooks);
    assert_eq!(loader.error(), None);
    assert_eq!(loader.accounts(), [alice(), bob()]);
    assert_eq!(loader.current_account(), "alice");
    assert_eq!(
        outcome.report.status,
        SwitchStatus::Failed("Steam is still running".into())
    );
    assert_eq!(
        outcome.report.feedback.unwrap().text,
        Text::with("toast.switchSteamRunning", [("account", "Bob")])
    );
}

#[test]
fn switch_result_failed_add_keeps_the_grid_and_the_current_account() {
    let hooks = Hooks("steam");
    let mut loader = AccountLoader::new(Some("steam".into()));
    let load = loader.begin_load(&hooks, LoadOptions::default());
    loader.finish_load(&load, snapshot(vec![alice()], "alice"), &hooks, None, 0.0);
    let add = loader.begin_add().unwrap();
    let outcome = loader.finish_add(
        &add,
        Err("Steam is still running".into()),
        "Steam",
        false,
        &hooks,
    );
    assert!(matches!(outcome, AddOutcome::Failed(_)));
    assert_eq!(loader.error(), None);
    assert_eq!(loader.current_account(), "alice");
}

#[test]
fn switch_result_after_tab_change_does_not_apply_to_a_new_switch() {
    for success in [true, false] {
        let mut loader = riot_loader();
        let old = loader.begin_switch(&bob()).unwrap();
        loader.clear_for_platform_change();
        loader.set_adapter(Some("steam".into()));
        let hooks = Hooks("steam");
        let load = loader.begin_load(&hooks, LoadOptions::default());
        loader.finish_load(
            &load,
            snapshot(vec![alice(), bob()], "alice"),
            &hooks,
            None,
            0.0,
        );
        let new = loader.begin_switch(&bob()).unwrap();
        let result = if success {
            Ok(())
        } else {
            Err("refused".into())
        };
        let outcome = loader.finish_switch(&old, result, &Hooks("riot"));
        assert_eq!(outcome.report.status == SwitchStatus::Switched, success);
        assert!(!outcome.report.applied);
        assert_eq!(outcome.report.platform_id, "riot");
        assert_eq!(outcome.report.account_id, "bob");
        assert_ne!(outcome.report.switch_id, new.switch_id);
        let feedback = outcome.report.feedback.unwrap();
        if !success {
            let message = feedback.text.resolve(Default::default());
            assert!(
                !message.contains("refused") && message.contains("Bob"),
                "{message}"
            );
        }
        assert!(outcome.fetch_profile.is_none());
        assert_eq!(loader.current_account(), "alice");
        assert!(loader.switching());
        assert_eq!(loader.error(), None);
        assert_eq!(
            loader.finish_switch(&new, Ok(()), &hooks).report.status,
            SwitchStatus::Switched
        );
        assert_eq!(loader.current_account(), "bob");
    }
}

#[test]
fn switch_result_real_load_error_has_only_the_banner() {
    let hooks = Hooks("steam");
    let mut loader = AccountLoader::new(Some("steam".into()));
    let load = loader.begin_load(&hooks, LoadOptions::default());
    let outcome = loader.finish_load(
        &load,
        Err("Could not locate Steam installation".into()),
        &hooks,
        None,
        60_000.0,
    );
    assert!(loader.error().is_some());
    assert!(outcome.toasts.is_empty());
}

#[test]
fn a_failed_load_clears_the_list_and_keeps_the_error() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();
    let first = loader.begin_load(&hooks, LoadOptions::default());
    loader.finish_load(&first, snapshot(vec![alice()], "alice"), &hooks, None, 0.0);

    let second = loader.begin_load(&hooks, LoadOptions::default());
    let outcome = loader.finish_load(&second, Err(BackendError::new("boom")), &hooks, None, 0.0);

    assert!(outcome.after_load.is_none());
    assert!(loader.accounts().is_empty());
    assert_eq!(loader.current_account(), "");
    assert_eq!(loader.error(), Some("boom"));
}

#[test]
fn an_add_without_setup_reloads_silently_and_holds_adding_until_it_lands() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();
    let add = loader.begin_add().unwrap();

    let AddOutcome::Reload(load) =
        loader.finish_add(&add, Ok(AddAccountResult::default()), "Riot", true, &hooks)
    else {
        panic!("expected a reload");
    };
    assert!(load.options.silent);
    assert!(loader.adding());

    loader.finish_load(&load, snapshot(vec![alice()], "alice"), &hooks, None, 0.0);
    assert!(!loader.adding());
}

#[test]
fn a_missing_client_gets_its_own_add_toast() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();
    let add = loader.begin_add().unwrap();
    let outcome = loader.finish_add(
        &add,
        Err(BackendError::new("Could not locate Riot Client executable")),
        "Riot",
        true,
        &hooks,
    );
    let AddOutcome::Failed(toast) = outcome else {
        panic!("expected a failure toast");
    };
    assert_eq!(
        toast.text,
        Text::with("toast.addAccountClientMissing", [("platform", "Riot")])
    );
}

/// [`Hooks`] with the shipped Riot adapter's add toasts.
struct RiotAdapterHooks(accshift_app::platforms::adapter::PlatformAdapter);

impl ProfileSource for RiotAdapterHooks {
    fn cached_profile(&self, _account_id: &str) -> Option<CachedPlatformProfile> {
        None
    }
    fn has_profile_info(&self) -> bool {
        false
    }
}

impl LoaderHooks for RiotAdapterHooks {
    fn platform_id(&self) -> &str {
        "riot"
    }
    fn no_accounts_toast(&self) -> Option<Text> {
        None
    }
    fn switch_error_toast(&self, message: &str) -> Option<Text> {
        self.0.switch_error_toast(message)
    }
    fn add_error_toast(&self, message: &str) -> Option<Text> {
        self.0.add_error_toast(message)
    }
    fn cached_warning_states(&self) -> Option<BTreeMap<String, WarningPresentation>> {
        None
    }
    fn has_warnings(&self) -> bool {
        false
    }
}

#[test]
fn a_league_refusal_at_setup_start_gets_its_own_add_toast() {
    let hooks = RiotAdapterHooks(
        accshift_app::platforms::adapter::PlatformAdapter::shipped("riot").unwrap(),
    );
    for (message, key) in [
        (
            "League of Legends is in champion select: finish or leave champion select before starting Riot account setup.",
            "riot.leagueInChampSelect",
        ),
        (
            "League of Legends is in an active match (InProgress): finish or leave the match before starting Riot account setup.",
            "riot.leagueGameActive",
        ),
    ] {
        let mut loader = riot_loader();
        let add = loader.begin_add().unwrap();
        let outcome =
            loader.finish_add(&add, Err(BackendError::new(message)), "Riot", true, &hooks);
        let AddOutcome::Failed(toast) = outcome else {
            panic!("expected a failure toast");
        };
        assert_eq!(toast.text, Text::key(key), "{message}");
    }

    // Any other setup failure keeps the generic toast.
    let mut loader = riot_loader();
    let add = loader.begin_add().unwrap();
    let AddOutcome::Failed(toast) = loader.finish_add(
        &add,
        Err(BackendError::new("Could not save the current Riot session")),
        "Riot",
        true,
        &hooks,
    ) else {
        panic!("expected a failure toast");
    };
    assert_eq!(toast.text, Text::key("toast.addAccountFailed"));
}

/// A failed switch names its cause and what to do in the user's language: the
/// raw message is English and stays out of the toast.
#[test]
fn switch_result_failure_names_a_known_cause() {
    let cases = [
        (
            "Could not locate Epic Games Launcher executable".to_string(),
            "toast.addAccountClientMissing",
        ),
        (LockError::Contended.to_string(), "toast.lockOtherInstance"),
        (LockError::Busy.to_string(), "toast.lockBusy"),
        ("os error 5".to_string(), "toast.switchTargetFailed"),
    ];
    for (message, key) in cases {
        let hooks = Hooks("epic");
        let mut loader = AccountLoader::new(Some("epic".into()));
        let load = loader.begin_load(&hooks, LoadOptions::default());
        loader.finish_load(&load, snapshot(vec![bob()], ""), &hooks, None, 0.0);
        let ticket = loader.begin_switch(&bob()).unwrap();
        let error = BackendError::new(message.clone());
        let outcome = loader.finish_switch(&ticket, Err(error), &hooks);
        let text = outcome.report.feedback.unwrap().text;
        assert_eq!(text.key_str(), Some(key), "{message}");
        for locale in [Locale::En, Locale::Fr] {
            assert!(!text.resolve(locale).contains(&message), "{message}");
        }
    }
}

#[test]
fn a_hidden_account_stays_out_of_every_load_and_comes_back_whole() {
    let hooks = Hooks("riot");
    let mut loader = riot_loader();
    let load = |loader: &mut AccountLoader| {
        let ticket = loader.begin_load(&hooks, LoadOptions::default());
        let read = snapshot(vec![alice(), bob()], "bob");
        loader.finish_load(&ticket, read, &hooks, None, 0.0);
    };
    load(&mut loader);

    loader.set_hidden(vec![("riot".into(), "bob".into())]);
    assert_eq!(loader.accounts(), [alice()]);
    load(&mut loader);
    assert_eq!(loader.accounts(), [alice()], "a refresh showed it");
    assert!(loader.account("bob").is_none());
    assert_eq!(loader.loaded_accounts(), [alice(), bob()]);

    loader.set_hidden(Vec::new());
    assert_eq!(loader.accounts(), [alice(), bob()]);
    assert_eq!(loader.current_account_id(), Some("bob"));

    // The same id on another platform is another account.
    loader.set_hidden(vec![("steam".into(), "bob".into())]);
    assert_eq!(loader.accounts(), [alice(), bob()]);
}
