//! Riot commands: Windows only,
//! there is no Linux or macOS Riot client.

use super::RealBackend;
use crate::error::BackendResult;
use crate::types::RiotGame;

/// Backs `Backend::riot_open_client`: the client opened to sign in to the
/// profile, after the account in place was saved. Confirming the capture is a
/// separate user action, [`reconnect`].
#[cfg(windows)]
pub(super) fn open_client(backend: &RealBackend, profile_id: &str) -> BackendResult<()> {
    reconnect_step(backend, |c| {
        accshift_core::platforms::riot::open_client_for_reconnect(c, profile_id.to_string())
    })
}

/// Off Windows the command does not exist.
#[cfg(not(windows))]
pub(super) fn open_client(_backend: &RealBackend, _profile_id: &str) -> BackendResult<()> {
    Err(super::not_registered("riot_open_client"))
}

/// Backs `Backend::riot_reconnect_profile`: saves the session once the client
/// says it is the profile's.
#[cfg(windows)]
pub(super) fn reconnect(backend: &RealBackend, profile_id: &str) -> BackendResult<()> {
    reconnect_step(backend, |c| {
        accshift_core::platforms::riot::reconnect_profile(c, profile_id)
    })
}

/// Off Windows the command does not exist.
#[cfg(not(windows))]
pub(super) fn reconnect(_backend: &RealBackend, _profile_id: &str) -> BackendResult<()> {
    Err(super::not_registered("riot_reconnect_profile"))
}

/// The PIN check, then one step of a reconnect, under the operation lock.
#[cfg(windows)]
fn reconnect_step(
    backend: &RealBackend,
    step: impl FnOnce(accshift_core::AppCtx) -> Result<(), String>,
) -> BackendResult<()> {
    use accshift_core::error::PlatformError;
    Ok(super::runtime::locked(&backend.ctx, |c| {
        backend.pin.ensure_unlocked(&*c)?;
        step(c).map_err(PlatformError::from)
    })
    .inspect_err(|error| backend.note_failure("riot", "setup", error))?)
}

/// Backs `Backend::riot_capture_profile`: saves the signed-in Riot
/// session as this profile's snapshot, under the operation lock, failures
/// recorded as `profile_capture`.
#[cfg(windows)]
pub(super) fn capture_profile(backend: &RealBackend, profile_id: &str) -> BackendResult<()> {
    use accshift_core::error::PlatformError;
    use accshift_core::platforms::{ids, riot};
    let result = super::runtime::locked(&backend.ctx, |c| {
        riot::capture_profile(c, profile_id.to_string()).map_err(PlatformError::from)
    });
    backend.track_operation("profile_capture", Some(ids::RIOT), result)
}

/// Off Windows the command does not exist.
#[cfg(not(windows))]
pub(super) fn capture_profile(_backend: &RealBackend, _profile_id: &str) -> BackendResult<()> {
    Err(super::not_registered("riot_capture_profile"))
}

/// Backs `Backend::riot_check_sessions`: the profiles whose saved session is
/// past its restore window, read from the snapshots on this thread.
#[cfg(windows)]
pub(super) fn check_sessions(backend: &RealBackend) -> BackendResult<Vec<String>> {
    Ok(accshift_core::platforms::riot::expired_profile_ids(
        backend.ctx.clone(),
    )?)
}

/// Off Windows the command does not exist.
#[cfg(not(windows))]
pub(super) fn check_sessions(_backend: &RealBackend) -> BackendResult<Vec<String>> {
    Err(super::not_registered("riot_check_sessions"))
}

/// Backs `Backend::riot_get_installed_games`: read from the Riot Client
/// metadata, empty when it cannot be read.
#[cfg(windows)]
pub(super) fn installed_games() -> BackendResult<Vec<RiotGame>> {
    use accshift_core::platforms::riot;
    Ok(riot::get_installed_games()
        .into_iter()
        .map(|game| RiotGame {
            product_id: game.product_id,
            patchline: game.patchline,
            name: game.name,
        })
        .collect())
}

/// Off Windows the command does not exist.
#[cfg(not(windows))]
pub(super) fn installed_games() -> BackendResult<Vec<RiotGame>> {
    Err(super::not_registered("riot_get_installed_games"))
}

/// Backs `Backend::riot_switch_profile_and_launch_game`: the PIN check, the
/// switch, then the game, all under the operation lock on this thread.
#[cfg(windows)]
pub(super) fn switch_and_launch_game(
    backend: &RealBackend,
    profile_id: &str,
    product_id: &str,
) -> BackendResult<()> {
    use accshift_core::error::PlatformError;
    use accshift_core::platforms::riot;
    Ok(super::runtime::locked(&backend.ctx, |c| {
        backend.pin.ensure_unlocked(&*c)?;
        riot::switch_profile_and_launch_game(c, profile_id.to_string(), product_id.to_string())
            .map_err(PlatformError::from)
    })
    .inspect_err(|error| backend.note_failure("riot", "switch", error))?)
}

/// Off Windows the command does not exist.
#[cfg(not(windows))]
pub(super) fn switch_and_launch_game(
    _backend: &RealBackend,
    _profile_id: &str,
    _product_id: &str,
) -> BackendResult<()> {
    Err(super::not_registered("riot_switch_profile_and_launch_game"))
}
