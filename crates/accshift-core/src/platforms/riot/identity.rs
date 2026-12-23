//! Account identity: aliases, labels and the live identity cross-check.

#[allow(unused_imports)]
use super::*;

pub(super) fn trim_or_empty(value: &str) -> String {
    value.trim().to_string()
}

pub(super) fn format_account_alias(name: &str, tag_line: &str) -> String {
    let name = name.trim();
    let tag_line = tag_line.trim();
    match (name.is_empty(), tag_line.is_empty()) {
        (true, true) => String::new(),
        (false, true) => name.to_string(),
        _ => format!("{name}#{tag_line}"),
    }
}

pub(super) fn current_account_alias(profile: &RiotProfileConfig) -> String {
    format_account_alias(&profile.account_name, &profile.account_tag_line)
}

pub(super) fn is_generated_profile_label(label: &str) -> bool {
    let Some(index) = label.strip_prefix("Riot Profile ") else {
        return false;
    };
    !index.is_empty() && index.chars().all(|ch| ch.is_ascii_digit())
}

/// Returns whether anything actually changed, so callers polling once a second
/// can skip the config write when the detected identity already matches.
///
/// A profile that already belongs to an account (it has a puuid) is only
/// updated from an identity carrying that same puuid: another account signed
/// in, or an alias read without its puuid, must not rename it.
pub(super) fn apply_detected_identity(
    profile: &mut RiotProfileConfig,
    identity: &RiotDetectedIdentity,
) -> bool {
    let stored_puuid = profile.account_puuid.trim();
    if !stored_puuid.is_empty() && !stored_puuid.eq_ignore_ascii_case(identity.account_puuid.trim())
    {
        return false;
    }
    let previous_alias = current_account_alias(profile);
    let next_alias = format_account_alias(&identity.account_name, &identity.account_tag_line);
    let should_sync_label = profile.label.trim().is_empty()
        || is_generated_profile_label(profile.label.trim())
        || (!previous_alias.is_empty()
            && profile.label.trim().eq_ignore_ascii_case(&previous_alias));

    let previous_account_name = profile.account_name.clone();
    let previous_account_tag_line = profile.account_tag_line.clone();
    let previous_account_puuid = profile.account_puuid.clone();
    let previous_label = profile.label.clone();

    profile.account_puuid = trim_or_empty(&identity.account_puuid);
    // A PUUID read without its name keeps the one already known.
    if !next_alias.is_empty() {
        profile.account_name = trim_or_empty(&identity.account_name);
        profile.account_tag_line = trim_or_empty(&identity.account_tag_line);
        if should_sync_label {
            profile.label = next_alias;
        }
    }

    profile.account_name != previous_account_name
        || profile.account_tag_line != previous_account_tag_line
        || profile.account_puuid != previous_account_puuid
        || profile.label != previous_label
}

/// How the signed-in Riot account relates to a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IdentityCheck {
    /// The live puuid is the profile's.
    Match,
    /// The live puuid belongs to another account.
    Mismatch,
    /// The profile has no puuid yet, so the live account can be adopted.
    Unclaimed,
    /// The live puuid could not be read (client closed, local API down).
    Unknown,
}

pub(super) fn check_live_identity(
    profile: &RiotProfileConfig,
    live: Option<&RiotDetectedIdentity>,
) -> IdentityCheck {
    let Some(live_puuid) = live
        .map(|identity| identity.account_puuid.trim())
        .filter(|puuid| !puuid.is_empty())
    else {
        return IdentityCheck::Unknown;
    };
    let stored = profile.account_puuid.trim();
    if stored.is_empty() {
        IdentityCheck::Unclaimed
    } else if stored.eq_ignore_ascii_case(live_puuid) {
        IdentityCheck::Match
    } else {
        IdentityCheck::Mismatch
    }
}

/// Why a manual capture must stop before it copies the live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CaptureRefusal {
    /// The live settings file holds no login: the client is signed out, or
    /// signed in without "Stay signed in".
    NoLiveSession,
    /// The client is closed or its account could not be read, and the target
    /// has a recorded account or is not the profile already marked current.
    UnknownIdentity,
    /// The live puuid is already stored on a different profile.
    LiveAccountAlreadyOwned,
}

/// A right-click capture copies whatever session is on disk into the chosen
/// profile and makes that profile current. It needs a login on disk: a signed
/// out file would replace a session that may still work. A profile with a
/// recorded account also needs the client to name that account, even when it
/// is current: another account signed in by hand leaves its files behind once
/// the client closes. A profile without one may adopt a live account that is
/// new, or be refreshed unnamed while it is current. Anything else would save
/// the wrong account's files.
///
/// [`IdentityCheck::Mismatch`] never gets here: the caller refuses it first, in
/// words of its own.
pub(super) fn refuse_manual_capture(
    profiles: &[RiotProfileConfig],
    current_profile_id: &str,
    target: &RiotProfileConfig,
    has_live_tokens: bool,
    live: Option<&RiotDetectedIdentity>,
) -> Option<CaptureRefusal> {
    if !has_live_tokens {
        return Some(CaptureRefusal::NoLiveSession);
    }
    match check_live_identity(target, live) {
        IdentityCheck::Unknown => (!target.account_puuid.trim().is_empty()
            || target.id != current_profile_id)
            .then_some(CaptureRefusal::UnknownIdentity),
        IdentityCheck::Unclaimed => {
            let live_puuid = live
                .map(|identity| identity.account_puuid.trim())
                .filter(|puuid| !puuid.is_empty())?;
            let owned_elsewhere = profiles.iter().any(|profile| {
                profile.id != target.id
                    && profile
                        .account_puuid
                        .trim()
                        .eq_ignore_ascii_case(live_puuid)
            });
            owned_elsewhere.then_some(CaptureRefusal::LiveAccountAlreadyOwned)
        }
        IdentityCheck::Match | IdentityCheck::Mismatch => None,
    }
}

/// Profile states whose live session a switch backs up before leaving them.
pub(super) const SWITCH_BACKUP_STATES: &[&str] = &["ready", "awaiting_capture", "setup_pending"];
/// Profile states whose live session a new setup backs up before clearing it.
/// A setup restarted over its own pending profile has nothing worth keeping.
pub(super) const SETUP_BACKUP_STATES: &[&str] = &["ready", "awaiting_capture"];

/// What to do with the live session before it is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutgoingBackup {
    /// Nothing worth saving, or no profile to save it into.
    Skip,
    /// Save it into the profile. `adopt_identity` also records the live
    /// account's name and puuid on the profile.
    Backup { adopt_identity: bool },
    /// The live session is another account's: saving it would overwrite the
    /// profile's snapshot with the wrong account.
    IdentityMismatch,
}

/// The profile the live session belongs to, before it is replaced or cleared:
/// the one whose account the client names, else the current one. The current
/// profile is not proof: a cancelled setup leaves none, and an account can be
/// signed in inside the client. Two profiles can hold the same account: the
/// `target_id` of a switch comes first, so its own live session is never taken
/// for another profile's, then the current one.
pub(super) fn outgoing_profile_id(
    cfg: &config::AppConfig,
    eligible_states: &[&str],
    live: Option<&RiotDetectedIdentity>,
    target_id: Option<&str>,
) -> String {
    let current_id = &cfg.riot.current_profile_id;
    let owns_live = |profile: &&RiotProfileConfig| {
        eligible_states.contains(&profile.snapshot_state.as_str())
            && check_live_identity(profile, live) == IdentityCheck::Match
    };
    target_id
        .into_iter()
        .chain([current_id.as_str()])
        .filter_map(|id| find_profile(cfg, id))
        .chain(&cfg.riot.profiles)
        .find(owns_live)
        .map_or_else(|| current_id.clone(), |profile| profile.id.clone())
}

/// Whose session is about to be saved and replaced: the account the client
/// names, else the one its settings file belongs to. A closed client leaves
/// only the file, and a name without a PUUID proves nothing. Read before the
/// client is closed and the session cleared.
pub(super) fn outgoing_identity(
    client: Option<RiotDetectedIdentity>,
    install_dir: Option<&Path>,
) -> Option<RiotDetectedIdentity> {
    let named = |identity: &RiotDetectedIdentity| !identity.account_puuid.trim().is_empty();
    if client.as_ref().is_some_and(named) {
        return client;
    }
    let settings = live_path_for(&RIOT_SNAPSHOT_ITEMS[0], install_dir);
    let contents = settings.ok().flatten().map(fs::read_to_string);
    contents
        .and_then(Result::ok)
        .and_then(|contents| settings_file_identity(&contents))
        .or(client)
}

/// What to do with the live session of `profile`. With no identity at all
/// (`live` is `None`: the client is closed and its settings file, written by
/// an older version, names nobody) the session is saved into the profile,
/// expired or not: it is most likely its own.
pub(super) fn plan_outgoing_backup(
    profile: Option<&RiotProfileConfig>,
    eligible_states: &[&str],
    has_live_tokens: bool,
    live: Option<&RiotDetectedIdentity>,
) -> OutgoingBackup {
    let Some(profile) = profile else {
        return OutgoingBackup::Skip;
    };
    if !eligible_states.contains(&profile.snapshot_state.as_str()) || !has_live_tokens {
        return OutgoingBackup::Skip;
    }
    match check_live_identity(profile, live) {
        IdentityCheck::Mismatch => OutgoingBackup::IdentityMismatch,
        IdentityCheck::Match | IdentityCheck::Unclaimed => OutgoingBackup::Backup {
            adopt_identity: true,
        },
        // Neither the client nor its settings file names anyone. The file is
        // most likely the profile's own session with rotated tokens, and
        // skipping it would leave the profile on tokens the server already
        // revoked. Keep the backup, but trust nothing about the identity.
        IdentityCheck::Unknown => OutgoingBackup::Backup {
            adopt_identity: false,
        },
    }
}

/// `apply_detected_identity` for a profile still in setup: whoever signs in to
/// the client the setup launched is the account being added, even when an
/// earlier poll saw another one (the user switched accounts before finishing).
pub(super) fn adopt_detected_identity(
    profile: &mut RiotProfileConfig,
    identity: &RiotDetectedIdentity,
) -> bool {
    if check_live_identity(profile, Some(identity)) != IdentityCheck::Mismatch {
        return apply_detected_identity(profile, identity);
    }
    profile.account_puuid.clear();
    apply_detected_identity(profile, identity);
    // The name seen before was another account's.
    profile.account_name = trim_or_empty(&identity.account_name);
    profile.account_tag_line = trim_or_empty(&identity.account_tag_line);
    true
}

pub(super) fn make_setup_status(
    profile: &RiotProfileConfig,
    state: &str,
    error_message: impl Into<String>,
) -> RiotProfileSetupStatus {
    RiotProfileSetupStatus {
        profile_id: profile.id.clone(),
        state: state.to_string(),
        account_id: profile.id.clone(),
        account_display_name: current_account_alias(profile),
        error_message: error_message.into(),
    }
}
