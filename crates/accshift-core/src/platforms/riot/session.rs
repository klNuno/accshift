//! Offline session expiry: the PSL restore window of a saved snapshot.
//!
//! Riot Client 137+ writes, next to its refresh token, when the token was
//! created (`last_token_creation_time`, Unix ms) and how long a restore may
//! wait (`max_duration_between_restores`, seconds, about 453 days). A saved
//! snapshot past that bound is refused at the next launch. The read is local
//! and plain YAML, with no network call. Anything missing or unreadable is
//! unknown, never expired.
//!
//! The same block holds an ID token, which names the account of the file.

#[allow(unused_imports)]
use super::*;

/// Grace past the deadline before a session reads as expired, so a clock
/// skew or a rounding of the window never flags a live session.
const EXPIRY_GRACE_MS: u64 = 24 * 60 * 60 * 1000;

/// Below this, a creation time is in seconds rather than milliseconds.
const SECONDS_CUTOFF: u64 = 10_000_000_000;

/// What a saved snapshot says about its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionHealth {
    /// Past the restore window: the client will ask for a sign-in.
    Expired,
    /// Within the restore window.
    Valid,
    /// No readable bound (legacy client, no token, unreadable file).
    Unknown,
}

/// A YAML scalar without its comment and its quotes.
fn yaml_scalar(value: &str) -> &str {
    let value = value.split(" #").next().unwrap_or(value).trim();
    value.trim_matches(|ch| ch == '"' || ch == '\'').trim()
}

/// The `key: value` lines under `psl: authorization: riot-client:`.
fn riot_client_values(contents: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut in_psl = false;
    let mut client_indent: Option<usize> = None;
    contents.lines().filter_map(move |line| {
        if let Some(key) = top_level_key(line) {
            in_psl = key == "psl";
            client_indent = None;
            return None;
        }
        let trimmed = line.trim();
        if !in_psl || trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let indent = line.len() - line.trim_start().len();
        if let Some(open) = client_indent {
            if indent <= open {
                client_indent = None;
            }
        }
        if trimmed == "riot-client:" {
            client_indent = Some(indent);
            return None;
        }
        client_indent?;
        let (key, value) = trimmed.split_once(':')?;
        Some((key.trim(), yaml_scalar(value)))
    })
}

/// The PSL restore deadline (Unix ms): `last_token_creation_time` plus
/// `max_duration_between_restores`, and only with a non-empty refresh token
/// beside them.
pub(super) fn psl_restore_deadline(contents: &str) -> Option<u64> {
    let mut created: Option<u64> = None;
    let mut window_s: Option<u64> = None;
    let mut has_token = false;
    for (key, value) in riot_client_values(contents) {
        match key {
            "last_token_creation_time" => created = value.parse().ok(),
            "max_duration_between_restores" => window_s = value.parse().ok(),
            "refresh_token" => has_token = !matches!(value, "" | "~" | "null"),
            _ => {}
        }
    }
    if !has_token {
        return None;
    }
    let created = created.filter(|&ms| ms > 0)?;
    let created_ms = if created < SECONDS_CUTOFF {
        created.checked_mul(1000)?
    } else {
        created
    };
    created_ms.checked_add(window_s.filter(|&s| s > 0)?.checked_mul(1000)?)
}

/// The account a settings file belongs to, from the payload of its ID token
/// (a JWT). `sub` is the subject the client's userinfo gives, so the PUUID
/// (OpenID Connect Core 1.0, 5.3.2), and `acct` holds the Riot ID. The
/// signature is not checked: the file is the user's own, and the answer only
/// chooses the profile a copy goes to. Older clients write no ID token; that,
/// or anything unreadable, is `None`. The token must never reach a log.
pub(super) fn settings_file_identity(contents: &str) -> Option<RiotDetectedIdentity> {
    use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
    let (_, token) = riot_client_values(contents).find(|(key, _)| *key == "id_token")?;
    let payload = token.split('.').nth(1)?.trim_end_matches('=');
    let payload = BASE64_URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    let text = |value: &Value| value.as_str().map(trim_or_empty).unwrap_or_default();
    let account_puuid = text(&claims["sub"]);
    Uuid::parse_str(&account_puuid).ok()?;
    Some(RiotDetectedIdentity {
        account_name: text(&claims["acct"]["game_name"]),
        account_tag_line: text(&claims["acct"]["tag_line"]),
        account_puuid,
    })
}

/// The session health of a settings file body at `now_ms`.
pub fn session_health(contents: &str, now_ms: u64) -> SessionHealth {
    match psl_restore_deadline(contents) {
        Some(deadline) if now_ms > deadline.saturating_add(EXPIRY_GRACE_MS) => {
            SessionHealth::Expired
        }
        Some(_) => SessionHealth::Valid,
        None => SessionHealth::Unknown,
    }
}

/// The health of one profile's saved snapshot under `profiles_root`.
pub(super) fn snapshot_session_health(
    profiles_root: &Path,
    profile_id: &str,
    now_ms: u64,
) -> SessionHealth {
    if !is_valid_profile_id(profile_id) {
        return SessionHealth::Unknown;
    }
    let path = profiles_root
        .join(profile_id)
        .join(RIOT_SNAPSHOT_ITEMS[0].snapshot_name);
    let Ok(bytes) = snapshot_crypto::read_decrypted_bytes(&path) else {
        return SessionHealth::Unknown;
    };
    match String::from_utf8(bytes) {
        Ok(contents) => session_health(&contents, now_ms),
        Err(_) => SessionHealth::Unknown,
    }
}

/// The ids of `profiles` whose saved session is past its restore window.
/// Only profiles with a ready snapshot are read.
pub(super) fn expired_profile_ids_in(
    profiles: &[RiotProfileConfig],
    profiles_root: &Path,
    now_ms: u64,
) -> Vec<String> {
    profiles
        .iter()
        .filter(|profile| profile.snapshot_state == "ready")
        .filter(|profile| {
            snapshot_session_health(profiles_root, &profile.id, now_ms) == SessionHealth::Expired
        })
        .map(|profile| profile.id.clone())
        .collect()
}

/// The visible profiles whose saved session has expired, read offline from
/// their snapshots. A profile whose snapshot cannot be read is left out.
pub fn expired_profile_ids(app_handle: AppCtx) -> Result<Vec<String>, String> {
    let cfg = config::load_config(&app_handle);
    let root = app_profiles_root(&*app_handle)?;
    Ok(expired_profile_ids_in(
        &visible_profiles(&cfg),
        &root,
        crate::platforms::now_unix_ms(),
    ))
}
