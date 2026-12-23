//! Switching the live Riot session to a saved profile.

#[allow(unused_imports)]
use super::*;

pub fn switch_profile(app_handle: AppCtx, profile_id: String) -> Result<(), String> {
    run_switch(
        &app_handle,
        &profile_id,
        "riot.switch_profile",
        RIOT_CLIENT_PRODUCT,
    )
}

/// The switch, logged under `source`, that ends by starting `product_id`
/// (the bare client for a plain switch). A failed switch starts the bare
/// client instead, so a game never opens on the previous account.
pub(super) fn run_switch(
    app_handle: &AppCtx,
    profile_id: &str,
    source: &'static str,
    product_id: &str,
) -> Result<(), String> {
    let details = build_riot_switch_details(app_handle, Some(profile_id));
    log_platform_info(
        app_handle,
        source,
        "Riot profile switch requested",
        if product_id == RIOT_CLIENT_PRODUCT {
            details
        } else {
            format!("product={product_id}; state={details}")
        },
    );
    ensure_no_riot_game_running("switching Riot account")?;
    let client_path = resolve_riot_client_path(app_handle)?;
    let target_id = normalize_profile_id(profile_id)?;
    // Taken before the client is touched and the config read: a watch still
    // reading for the previous target would read this switch's account, and
    // the config saved below already holds whatever that watch stored.
    let watch = crate::platforms::session_marks::supersede_watch(app_handle, "riot");
    let current_live_identity = detect_live_identity().ok();
    let mut cfg = config::load_config(app_handle);
    cleanup_expired_pending_profiles(app_handle, &mut cfg)?;
    if find_profile(&cfg, &target_id).is_none() {
        return Err("Riot profile not found".into());
    }

    let launch = |product: &str| launch_riot_product(&client_path, product);
    let identity = || detect_live_identity().ok();
    let io = SwitchIo {
        launch: &launch,
        quit: &graceful_riot_quit_checked,
        identity: &identity,
        wait: UNCONFIRMED_IDENTITY_WAIT,
        poll: UNCONFIRMED_IDENTITY_POLL,
    };

    // Riot Client only flushes its in-memory session tokens to
    // RiotGamesPrivateSettings.yaml on a graceful quit. Quit (and wait for the
    // process to exit + settle) BEFORE snapshotting the outgoing profile, so the
    // backup captures rotated tokens rather than the stale pre-rotation ones.
    // Same quit-then-backup order as begin_profile_setup. A confirmed switch
    // only needs this quit before restoring the target snapshot.
    // A client that could not be closed fails the switch here, before any
    // session file is touched.
    if let Err(error) = quit_for_switch(app_handle, &io) {
        log_platform_error(
            app_handle,
            source,
            "Riot profile switch failed",
            format!(
                "error={error}; state={}",
                build_riot_switch_details(app_handle, Some(&target_id))
            ),
        );
        return Err(error);
    }

    // Only a restored session can be refused: a profile without a ready
    // snapshot lands on the sign-in screen by design.
    let restored_profile = find_profile(&cfg, &target_id)
        .filter(|profile| profile.snapshot_state == "ready")
        .cloned();
    // The client path is resolved once for the whole switch.
    let install_dir = client_path.parent();
    let result = finish_switch(
        app_handle,
        &mut cfg,
        &target_id,
        install_dir,
        current_live_identity.as_ref(),
        product_id,
        &io,
    );
    if let (Ok(()), Some(profile)) = (&result, restored_profile) {
        watch_session_after_switch(app_handle.clone(), watch, profile);
    }

    match &result {
        Ok(()) => log_platform_info(
            app_handle,
            source,
            "Riot profile switch completed",
            build_riot_switch_details(app_handle, Some(&target_id)),
        ),
        Err(error) => log_platform_error(
            app_handle,
            source,
            "Riot profile switch failed",
            format!(
                "error={error}; state={}",
                build_riot_switch_details(app_handle, Some(&target_id))
            ),
        ),
    }

    result
}

/// Reads of the RSO session after a relaunch: about 60 s, one every 3 s.
pub(super) const SESSION_WATCH_ATTEMPTS: usize = 20;
const SESSION_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

/// Polls the relaunched client on a background thread: marks the profile
/// when RSO keeps answering "not authenticated", lifts its mark once the
/// restored session signs in.
/// A later switch, setup, capture or forget ends the watch unrecorded.
fn watch_session_after_switch(
    app_handle: AppCtx,
    watch: crate::platforms::session_marks::WatchTicket,
    profile: config::RiotProfileConfig,
) {
    crate::platforms::session_marks::spawn_watch("riot", move || {
        let verdict = watch.watch(
            app_handle.as_ref(),
            SESSION_WATCH_ATTEMPTS,
            || {
                session_watch_step(read_rso_session_type(), &profile, || {
                    detect_live_identity().ok()
                })
            },
            || std::thread::sleep(SESSION_WATCH_INTERVAL),
        );
        if let Err(error) = watch.apply(app_handle.as_ref(), &profile.id, verdict) {
            log_platform_error(
                app_handle.as_ref(),
                "riot.session_watch",
                "Could not store the session mark",
                error,
            );
        }
    });
}

/// One read of the watch. RSO's session is global: a sign-in counts for the
/// target only when the live account is the target's (same PUUID). Another
/// account signed in by hand ends the watch unrecorded; an account that
/// cannot be named, or a target without a stored PUUID, keeps waiting, so
/// neither ever lifts the target's mark.
pub(super) fn session_watch_step(
    session: RiotSessionType,
    target: &config::RiotProfileConfig,
    live: impl FnOnce() -> Option<RiotDetectedIdentity>,
) -> crate::platforms::session_marks::WatchStep {
    use crate::platforms::session_marks::WatchStep;
    if session != RiotSessionType::Authenticated {
        return session.watch_step();
    }
    match check_live_identity(target, live().as_ref()) {
        IdentityCheck::Match => WatchStep::SignedIn,
        IdentityCheck::Mismatch => WatchStep::Superseded,
        IdentityCheck::Unclaimed | IdentityCheck::Unknown => WatchStep::Pending,
    }
}

/// Start of the error a game launch returns when the account signed in to the
/// client could not be confirmed. The app matches it to show its own toast.
pub(super) const RIOT_ACCOUNT_UNCONFIRMED: &str = "Riot account not confirmed";

/// Start of the error a switch to the current profile returns when that
/// profile has a saved session but no recorded account. The app matches it.
pub(super) const RIOT_PROFILE_WITHOUT_ACCOUNT: &str = "Riot profile has no recorded account";

/// A profile with a saved session but no recorded account (possible since
/// 1.0.5) cannot tell its own session from another account's: adopting the
/// signed-in account would replace its snapshot with that account's files.
/// Refuses before anything is touched; a recapture records the account.
pub(super) fn refuse_unrecorded_account(
    app_handle: &dyn AppContext,
    profile: &RiotProfileConfig,
    live: Option<&RiotDetectedIdentity>,
) -> Result<(), String> {
    if check_live_identity(profile, live) != IdentityCheck::Unclaimed
        || !snapshot_has_settings(&profile_snapshot_path(app_handle, &profile.id)?)
    {
        return Ok(());
    }
    log_platform_info(
        app_handle,
        "riot.switch_profile",
        "Refused to adopt the signed-in account: the profile has a saved session but no recorded account",
        format!("profile={}", crate::platforms::redact_id(&profile.id)),
    );
    Err(format!(
        "{RIOT_PROFILE_WITHOUT_ACCOUNT}: its saved session cannot be told apart from the signed-in one; nothing was changed. Recapture the profile's session."
    ))
}

/// What `switch_after_quit` left live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwitchWork {
    /// The target's session is live: restored, or kept and refreshed.
    Switched,
    /// There is no session to restore. Only the login screen can open.
    SignInRequired,
    /// The target is the current profile and the live session has tokens, but
    /// no identity check could say whose they are (client closed, local API
    /// down). Neither the live files nor the snapshot were touched.
    KeptUnconfirmed,
}

/// How long a switch to the current profile waits for the reopened client
/// to say who is signed in, and how often it asks.
const UNCONFIRMED_IDENTITY_WAIT: Duration = Duration::from_secs(45);
const UNCONFIRMED_IDENTITY_POLL: Duration = Duration::from_secs(1);

/// The process side of a switch, injected so the orchestration runs in tests
/// without a Riot client.
pub(super) struct SwitchIo<'a> {
    /// Starts the client with a product (`riot-client` for the bare client).
    pub launch: &'a dyn Fn(&str) -> Result<(), String>,
    /// Quits the client gracefully, so it flushes its session files.
    pub quit: &'a dyn Fn() -> Result<(), CloseError>,
    /// The account the running client reports, `None` while it cannot say.
    pub identity: &'a dyn Fn() -> Option<RiotDetectedIdentity>,
    pub wait: Duration,
    pub poll: Duration,
}

/// Opens the client for the user to sign in to a profile whose saved session
/// no longer works, ahead of [`reconnect_profile`].
///
/// With another account in place, the client would open on it, and signing
/// out there to change accounts may end that session on Riot's side while
/// its saved copy is older. So the outgoing half of a switch runs first.
pub fn open_client_for_reconnect(app_handle: AppCtx, profile_id: String) -> Result<(), String> {
    const SOURCE: &str = "riot.open_for_reconnect";
    let target_id = normalize_profile_id(&profile_id)?;
    if find_profile(&config::load_config(&app_handle), &target_id).is_none() {
        return Err("Riot profile not found".into());
    }
    let client_path = resolve_riot_client_path(&app_handle)?;
    let result = open_login_for_profile(
        &app_handle,
        &target_id,
        client_path.parent(),
        detect_live_identity().ok().as_ref(),
        &|| ensure_no_riot_game_running("reconnecting a Riot account"),
        &SwitchIo {
            launch: &|product| launch_riot_product(&client_path, product),
            quit: &graceful_riot_quit_checked,
            // The login screen has no account to wait for.
            identity: &|| None,
            wait: Duration::ZERO,
            poll: Duration::ZERO,
        },
    );
    let details = build_riot_switch_details(&app_handle, Some(&target_id));
    match &result {
        Ok(()) => log_platform_info(
            &app_handle,
            SOURCE,
            "Opened Riot Client to sign in",
            details,
        ),
        Err(error) => log_platform_error(
            &app_handle,
            SOURCE,
            "Could not open Riot Client to sign in",
            format!("error={error}; state={details}"),
        ),
    }
    result
}

/// The work of [`open_client_for_reconnect`]. A target already in place (it
/// is current, and its account is the one signed in or nobody can say) only
/// needs the client. When its account is signed in while another profile is
/// current, its session is saved to it and it becomes current. Otherwise the
/// signed-in account is saved into its own profile, the live session is
/// cleared and the target becomes current, in that order: until the clear, a
/// failure leaves the outgoing profile current on its own session, and the
/// target's saved session and mark stay as they are.
pub(super) fn open_login_for_profile(
    app_handle: &dyn AppContext,
    target_id: &str,
    install_dir: Option<&Path>,
    live_identity: Option<&RiotDetectedIdentity>,
    guard: &dyn Fn() -> Result<(), String>,
    io: &SwitchIo,
) -> Result<(), String> {
    let outgoing = |cfg: &config::AppConfig| {
        outgoing_profile_id(cfg, SWITCH_BACKUP_STATES, live_identity, Some(target_id))
    };
    let stored = config::load_config(app_handle);
    let signed_in = outgoing(&stored) == target_id;
    if signed_in && stored.riot.current_profile_id == target_id {
        return (io.launch)(RIOT_CLIENT_PRODUCT);
    }
    // The client of an account already signed in is not closed.
    if !signed_in {
        guard()?;
    }
    // Same order as a switch: the config is read once no watch writes to it.
    crate::platforms::session_marks::supersede_watch(app_handle, "riot");
    let mut cfg = config::load_config(app_handle);
    cleanup_expired_pending_profiles(app_handle, &mut cfg)?;
    if find_profile(&cfg, target_id).is_none() {
        return Err("Riot profile not found".into());
    }
    let outgoing_id = outgoing(&cfg);
    if !signed_in {
        quit_for_switch(app_handle, io)?;
    }
    let work = (|| {
        let plan = plan_stored_backup(
            app_handle,
            &cfg,
            &outgoing_id,
            SWITCH_BACKUP_STATES,
            riot_settings_file_ready(install_dir).unwrap_or(false),
            live_identity,
        );
        save_outgoing_session(
            app_handle,
            &mut cfg,
            &outgoing_id,
            plan,
            install_dir,
            live_identity,
        )?;
        if !signed_in {
            clear_live_session_for_login(app_handle, install_dir)?;
        }
        cfg.riot.current_profile_id = target_id.to_string();
        config::save_config(app_handle, &cfg)
    })();
    if signed_in {
        work?;
        return (io.launch)(RIOT_CLIENT_PRODUCT);
    }
    relaunch_after_quit(work, || (io.launch)(RIOT_CLIENT_PRODUCT))
}

/// Saves the live session into the outgoing profile, as planned. Returns
/// whether it was saved. The config is left for the caller to save.
fn save_outgoing_session(
    app_handle: &dyn AppContext,
    cfg: &mut config::AppConfig,
    outgoing_id: &str,
    plan: OutgoingBackup,
    install_dir: Option<&Path>,
    live_identity: Option<&RiotDetectedIdentity>,
) -> Result<bool, String> {
    match plan {
        OutgoingBackup::Skip => Ok(false),
        OutgoingBackup::IdentityMismatch => {
            log_platform_info(
                app_handle,
                "riot.switch_profile",
                "Skipped the outgoing backup: the signed-in Riot account is not this profile's",
                format!("profile={}", crate::platforms::redact_id(outgoing_id)),
            );
            Ok(false)
        }
        OutgoingBackup::Unattributed => {
            log_platform_info(
                app_handle,
                "riot.switch_profile",
                "Skipped the outgoing backup: the profile is expired and the signed-in Riot account could not be read",
                format!("profile={}", crate::platforms::redact_id(outgoing_id)),
            );
            Ok(false)
        }
        OutgoingBackup::Backup { adopt_identity } => {
            backup_live_snapshot(app_handle, outgoing_id, install_dir)?;
            update_profile_state(
                cfg,
                outgoing_id,
                Some("ready"),
                Some(Some(crate::platforms::now_unix_ms())),
                None,
                live_identity.filter(|_| adopt_identity),
            )?;
            Ok(true)
        }
    }
}

/// Recover a partially closed client before returning the original switch error.
fn quit_for_switch(app_handle: &dyn AppContext, io: &SwitchIo) -> Result<(), String> {
    match (io.quit)() {
        Err(error) if !error.is_refusal() => {
            if let Err(launch_error) = (io.launch)(RIOT_CLIENT_PRODUCT) {
                log_platform_error(
                    app_handle,
                    "riot.switch_profile",
                    "Could not relaunch Riot Client after a failed quit",
                    launch_error,
                );
            }
            Err(error.into())
        }
        result => result.map_err(String::from),
    }
}

/// The session work and the relaunch, once the client is closed. A failed
/// work starts the bare client, so a game never opens on the wrong account.
pub(super) fn finish_switch(
    app_handle: &dyn AppContext,
    cfg: &mut config::AppConfig,
    target_id: &str,
    install_dir: Option<&Path>,
    live_identity: Option<&RiotDetectedIdentity>,
    product_id: &str,
    io: &SwitchIo,
) -> Result<(), String> {
    match switch_after_quit(app_handle, cfg, target_id, install_dir, live_identity) {
        Ok(SwitchWork::KeptUnconfirmed) => {
            resolve_unconfirmed(app_handle, cfg, target_id, install_dir, product_id, io)
        }
        Ok(SwitchWork::SignInRequired) => open_manual_login(io),
        work => {
            // Relaunch even when the work failed, so a failed switch never
            // leaves the client closed.
            let work = work.map(|_| ());
            let launched = product_after_switch(work.is_ok(), product_id);
            relaunch_after_quit(work, || (io.launch)(launched))
        }
    }
}

fn open_manual_login(io: &SwitchIo) -> Result<(), String> {
    (io.launch)(RIOT_CLIENT_PRODUCT)?;
    Err(crate::platforms::RIOT_SIGN_IN_REQUIRED.into())
}

/// The current profile was re-selected over a session nobody could
/// attribute. Open the bare client on it, untouched, and ask who is signed
/// in: the profile's account gets the product in the same request, another
/// account is quit and the profile restored, and no answer is an error with
/// both sessions kept.
fn resolve_unconfirmed(
    app_handle: &dyn AppContext,
    cfg: &mut config::AppConfig,
    target_id: &str,
    install_dir: Option<&Path>,
    product_id: &str,
    io: &SwitchIo,
) -> Result<(), String> {
    let Some(profile) = find_profile(cfg, target_id).cloned() else {
        return Err("Riot profile not found".into());
    };
    (io.launch)(RIOT_CLIENT_PRODUCT)?;
    let Some(identity) = wait_for_identity(&profile, io) else {
        return Err(format!(
            "{RIOT_ACCOUNT_UNCONFIRMED}: Riot Client did not report the signed-in account in time; nothing was changed."
        ));
    };
    if check_live_identity(&profile, Some(&identity)) == IdentityCheck::Match {
        log_platform_info(
            app_handle,
            "riot.switch_profile",
            "Confirmed the kept live session as the target profile's",
            format!("profile={}", crate::platforms::redact_id(target_id)),
        );
        update_profile_state(
            cfg,
            target_id,
            None,
            None,
            Some(Some(crate::platforms::now_unix_ms())),
            Some(&identity),
        )?;
        config::save_config(app_handle, cfg)?;
        if product_id == RIOT_CLIENT_PRODUCT {
            return Ok(());
        }
        return (io.launch)(product_id);
    }
    // Checked before the quit: the client stays open on the session it has.
    refuse_unrecorded_account(app_handle, &profile, Some(&identity))?;
    // Another account, or an account a profile without one can adopt: the
    // regular switch knows what to do now that the identity is known.
    quit_for_switch(app_handle, io)?;
    let work = match switch_after_quit(app_handle, cfg, target_id, install_dir, Some(&identity)) {
        Ok(SwitchWork::Switched) => Ok(()),
        Ok(SwitchWork::SignInRequired) => return open_manual_login(io),
        Ok(SwitchWork::KeptUnconfirmed) => Err(format!(
            "{RIOT_ACCOUNT_UNCONFIRMED}: the signed-in account could not be checked; nothing was changed."
        )),
        Err(error) => Err(error),
    };
    let launched = product_after_switch(work.is_ok(), product_id);
    relaunch_after_quit(work, || (io.launch)(launched))
}

/// Polls the client until its account can be compared with `profile`, at
/// most `io.wait`.
fn wait_for_identity(profile: &RiotProfileConfig, io: &SwitchIo) -> Option<RiotDetectedIdentity> {
    let deadline = std::time::Instant::now() + io.wait;
    loop {
        let identity = (io.identity)();
        if check_live_identity(profile, identity.as_ref()) != IdentityCheck::Unknown {
            return identity;
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        thread::sleep(io.poll);
    }
}

/// Everything a switch does while the client is closed: back the outgoing
/// session up into its own profile, restore the target and save the config.
///
/// Selecting the profile already signed in (a game launch on it, a click on
/// its card) never restores its older snapshot over a live session with
/// tokens:
/// - the identity check confirms the profile's account, current or not: the
///   snapshot is refreshed from the live session, which is kept;
/// - no identity is available: both are left as they are, since the live
///   tokens may be the profile's newer ones or another account's
///   (`finish_switch` then asks the reopened client who is signed in);
/// - another account is proven signed in: the profile's snapshot is restored.
pub(super) fn switch_after_quit(
    app_handle: &dyn AppContext,
    cfg: &mut config::AppConfig,
    target_id: &str,
    install_dir: Option<&Path>,
    live_identity: Option<&RiotDetectedIdentity>,
) -> Result<SwitchWork, String> {
    let current_id = cfg.riot.current_profile_id.clone();
    let outgoing_id =
        outgoing_profile_id(cfg, SWITCH_BACKUP_STATES, live_identity, Some(target_id));
    let mut kept_live = false;
    if !outgoing_id.trim().is_empty() {
        if !is_valid_profile_id(&outgoing_id) {
            return Err("Invalid Riot profile id in config".into());
        }
        // Only re-backup if the live settings file actually has tokens.
        // begin_profile_setup clears live files to add a new account. Without this
        // check, switching after an add overwrites the good snapshot with a default
        // 484-byte file that has no auth tokens. Checked after the quit so the
        // freshly flushed file is what gates the backup.
        let has_live_tokens = riot_settings_file_ready(install_dir).unwrap_or(false);
        if current_id == target_id && has_live_tokens {
            if let Some(profile) = find_profile(cfg, target_id) {
                refuse_unrecorded_account(app_handle, profile, live_identity)?;
            }
        }
        let plan = plan_stored_backup(
            app_handle,
            cfg,
            &outgoing_id,
            SWITCH_BACKUP_STATES,
            has_live_tokens,
            live_identity,
        );
        let unconfirmed = matches!(
            plan,
            OutgoingBackup::Unattributed
                | OutgoingBackup::Backup {
                    adopt_identity: false
                }
        );
        if outgoing_id == target_id && unconfirmed {
            log_platform_info(
                app_handle,
                "riot.switch_profile",
                "Kept the live session unchanged: the signed-in Riot account could not be confirmed",
                format!("profile={}", crate::platforms::redact_id(target_id)),
            );
            config::save_config(app_handle, cfg)?;
            return Ok(SwitchWork::KeptUnconfirmed);
        }
        let saved = save_outgoing_session(
            app_handle,
            cfg,
            &outgoing_id,
            plan,
            install_dir,
            live_identity,
        )?;
        kept_live = saved && outgoing_id == target_id;
    }

    let restored = if kept_live {
        log_platform_info(
            app_handle,
            "riot.switch_profile",
            "Kept the live session: the target's account is the one signed in",
            format!("profile={}", crate::platforms::redact_id(target_id)),
        );
        true
    } else {
        restore_live_snapshot(app_handle, target_id, install_dir)?
    };
    if clear_live_for_target_without_snapshot(restored, &outgoing_id, target_id) {
        // Without this, the client would reopen on the previous account and
        // the next capture would save that account into the target profile.
        clear_live_session_for_login(app_handle, install_dir)?;
        log_platform_info(
            app_handle,
            "riot.switch_profile",
            "Cleared the live session: the target profile has no saved session",
            format!("profile={}", crate::platforms::redact_id(target_id)),
        );
    }

    // Log the restored settings file size to diagnose overwrite issues
    if let Ok(Some(settings_path)) = live_path_for(&RIOT_SNAPSHOT_ITEMS[0], install_dir) {
        let size = fs::metadata(&settings_path).map(|m| m.len()).unwrap_or(0);
        log_platform_info(
            app_handle,
            "riot.switch_profile",
            "Settings file after restore",
            format!("size={size} restored={restored}"),
        );
    }

    cfg.riot.current_profile_id = target_id.to_string();
    let next_state = if restored {
        "ready"
    } else {
        "awaiting_capture"
    };
    update_profile_state(
        cfg,
        target_id,
        Some(next_state),
        None,
        Some(Some(crate::platforms::now_unix_ms())),
        None,
    )?;
    config::save_config(app_handle, cfg)?;
    Ok(if restored {
        SwitchWork::Switched
    } else {
        SwitchWork::SignInRequired
    })
}
