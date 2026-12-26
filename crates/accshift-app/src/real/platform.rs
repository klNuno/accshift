//! Generic platform commands: every platform's accounts, switch, setup,
//! path and label.

use super::runtime::{locked, locked_within, CANCEL_SETUP_LOCK_TIMEOUT};
use super::{RealBackend, LOCK_TIMEOUT};
use crate::error::{BackendError, BackendResult};
use crate::types::{DryRunPlan, SetupStatus};
use accshift_core::error::PlatformError;
use accshift_core::platforms::steam::switch_params::CloseGame;
use accshift_core::platforms::{self, ids, require_service};
use accshift_core::telemetry::{self, Event};
use serde_json::Value;

impl RealBackend {
    pub(super) fn note_failure(&self, platform: &str, operation: &str, error: &PlatformError) {
        if crate::backend::diagnostic_muted() || asks_about_a_game(error) {
            return;
        }
        let diagnostic = crate::backend::SupportDiagnostic::new(platform, operation, error.kind);
        *self.diagnostic.lock().unwrap_or_else(|e| e.into_inner()) = Some(diagnostic);
    }

    // Some launchers report a terminal failure inside a successful poll.
    fn note_setup_status(&self, platform: &str, status: &SetupStatus) {
        if status.state == "failed" {
            self.note_failure(platform, "setup", &PlatformError::other("setup failed"));
        }
    }
}

/// Backs `Backend::platform_get_accounts`.
pub(super) fn get_accounts(backend: &RealBackend, platform_id: &str) -> BackendResult<Value> {
    Ok(require_service(platform_id)?
        .get_accounts(backend.ctx.clone())
        .inspect_err(|error| backend.note_failure(platform_id, "load", error))?)
}

/// Backs `Backend::platform_get_startup_snapshot`.
pub(super) fn get_startup_snapshot(
    backend: &RealBackend,
    platform_id: &str,
) -> BackendResult<Value> {
    Ok(require_service(platform_id)?
        .get_startup_snapshot(backend.ctx.clone())
        .inspect_err(|error| backend.note_failure(platform_id, "load", error))?)
}

/// Backs `Backend::platform_get_current_account`.
pub(super) fn get_current_account(
    backend: &RealBackend,
    platform_id: &str,
) -> BackendResult<String> {
    Ok(require_service(platform_id)?.get_current_account(backend.ctx.clone())?)
}

/// Backs `Backend::platform_switch_account`: the PIN check and the
/// switch under the operation lock, on this thread, then `platform_switch`
/// with the duration and the typed error family. An unknown platform fails
/// before anything is recorded.
pub(super) fn switch_account(
    backend: &RealBackend,
    platform_id: &str,
    account_id: &str,
    params: &Value,
) -> BackendResult<()> {
    let service = require_service(platform_id)?;
    let started = std::time::Instant::now();
    let result = locked(&backend.ctx, |c| {
        backend.pin.ensure_unlocked(&*c)?;
        service.switch_account(c, account_id, params.clone())
    });
    let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    if let Err(error) = &result {
        backend.note_failure(platform_id, "switch", error);
    }
    if let Some(event) = switch_event(platform_id, duration_ms, &result) {
        backend.telemetry.track(event);
    }
    result.map_err(BackendError::from)
}

/// A refusal over a running game: the app asks the user, nothing failed.
pub(super) fn asks_about_a_game(error: &PlatformError) -> bool {
    platforms::steam::running_game_name(&error.message).is_some()
}

/// The event of a switch that ended; none when it only asks about a game.
fn switch_event(
    platform_id: &str,
    duration_ms: u64,
    result: &Result<(), PlatformError>,
) -> Option<Event> {
    let error = result.as_ref().err();
    if error.is_some_and(asks_about_a_game) {
        return None;
    }
    Some(Event::PlatformSwitch {
        platform: platform_id.to_string(),
        duration_ms,
        success: error.is_none(),
        error_code: error.map(|e| telemetry::error_code_for_kind(e.kind).to_string()),
    })
}

/// Backs `Backend::platform_forget_account`.
pub(super) fn forget_account(
    backend: &RealBackend,
    platform_id: &str,
    account_id: &str,
    close_game: &CloseGame,
) -> BackendResult<()> {
    let service = require_service(platform_id)?;
    let result = locked(&backend.ctx, |c| {
        if platform_id == ids::STEAM {
            // The only client a running game holds back.
            return platforms::steam::forget_account(c, account_id, close_game.clone());
        }
        service.forget_account(c, account_id)
    });
    backend.track_operation("account_forget", Some(platform_id), result)
}

/// Backs `Backend::platform_restore_previous_session`: the PIN check and the
/// restore under the operation lock. It may switch, so a failure is recorded
/// as `platform_switch`.
pub(super) fn restore_previous_session(
    backend: &RealBackend,
    platform_id: &str,
    account_id: &str,
) -> BackendResult<()> {
    let service = require_service(platform_id)?;
    let result = locked(&backend.ctx, |c| {
        backend.pin.ensure_unlocked(&*c)?;
        service.restore_previous_session(c, account_id)
    });
    backend.track_operation("platform_switch", Some(platform_id), result)
}

/// Backs `Backend::platform_begin_setup`: under the operation
/// lock, its failures recorded as `account_add`.
pub(super) fn begin_setup(
    backend: &RealBackend,
    platform_id: &str,
    params: &Value,
) -> BackendResult<SetupStatus> {
    let service = require_service(platform_id)?;
    let result = locked(&backend.ctx, |c| service.begin_setup(c, params.clone()));
    backend
        .track_operation("account_add", Some(platform_id), result)
        .inspect(|status| backend.note_setup_status(platform_id, status))
}

/// The holding state a status poll answers while someone else holds the
/// lock: `busy`, never an error, so the wizard
/// keeps its spinner and the next poll gets the real state.
pub fn busy_status(setup_id: &str) -> SetupStatus {
    SetupStatus {
        setup_id: setup_id.to_string(),
        state: "busy".to_string(),
        account_id: String::new(),
        account_display_name: String::new(),
        error_message: String::new(),
        already_listed: false,
    }
}

/// Backs `Backend::platform_get_setup_status`.
pub(super) fn get_setup_status(
    backend: &RealBackend,
    platform_id: &str,
    setup_id: &str,
) -> BackendResult<SetupStatus> {
    let service = require_service(platform_id)?;
    let c = &backend.ctx;
    match accshift_core::lock::acquire_exclusive(&**c, LOCK_TIMEOUT) {
        Ok(_lock) => Ok(service
            .get_setup_status(c.clone(), setup_id)
            .inspect(|status| backend.note_setup_status(platform_id, status))
            .inspect_err(|error| backend.note_failure(platform_id, "setup", error))?),
        Err(accshift_core::lock::LockError::Contended | accshift_core::lock::LockError::Busy) => {
            Ok(busy_status(setup_id))
        }
        Err(e) => Err(PlatformError::from(e).into()),
    }
}

/// Backs `Backend::platform_cancel_setup`: the 30 s budget.
pub(super) fn cancel_setup(
    backend: &RealBackend,
    platform_id: &str,
    setup_id: &str,
) -> BackendResult<()> {
    let service = require_service(platform_id)?;
    Ok(locked_within(
        &backend.ctx,
        CANCEL_SETUP_LOCK_TIMEOUT,
        |c| service.cancel_setup(c, setup_id),
    )?)
}

/// Backs `Backend::platform_get_path`.
pub(super) fn get_path(backend: &RealBackend, platform_id: &str) -> BackendResult<String> {
    Ok(require_service(platform_id)?.get_path(backend.ctx.clone())?)
}

/// Backs `Backend::platform_set_path`: no operation lock, the
/// config write locks itself.
pub(super) fn set_path(backend: &RealBackend, platform_id: &str, path: &str) -> BackendResult<()> {
    Ok(require_service(platform_id)?.set_path(backend.ctx.clone(), path)?)
}

/// Backs `Backend::platform_detect_installed`: a probe that
/// panics answers an empty list.
pub(super) fn detect_installed(backend: &RealBackend) -> Vec<String> {
    let c = backend.ctx.clone();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        platforms::detect_installed(c)
    }))
    .unwrap_or_default()
}

/// `platform_select_path`: the platform's own file or folder dialog (`rfd`,
/// in process), blocking the calling job thread until the user answers. A
/// cancel is `AppError::Cancelled`; any other error is a dialog that could
/// not open.
pub(super) fn select_path(platform_id: &str) -> BackendResult<String> {
    Ok(require_service(platform_id)?.select_path()?)
}

/// Backs `Backend::platform_set_account_label`.
pub(super) fn set_account_label(
    backend: &RealBackend,
    platform_id: &str,
    account_id: &str,
    label: &str,
) -> BackendResult<()> {
    Ok(require_service(platform_id)?.set_account_label(backend.ctx.clone(), account_id, label)?)
}

/// Backs `Backend::platform_dry_run`, typed as [`DryRunPlan`].
pub(super) fn dry_run(
    backend: &RealBackend,
    platform_id: &str,
    account_id: &str,
) -> BackendResult<DryRunPlan> {
    let plan = require_service(platform_id)?.dry_run(backend.ctx.clone(), account_id)?;
    serde_json::from_value(plan)
        .map_err(|e| BackendError::new(format!("Unreadable dry run plan: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Backend;
    use accshift_core::error::AppError;

    fn refusal() -> PlatformError {
        AppError::SteamGameRunning("Portal 2".into()).into()
    }

    // Regression: the refusal behind the question counted as a failed switch.
    #[test]
    fn a_question_about_a_running_game_is_no_failure() {
        assert!(switch_event("steam", 1, &Err(refusal())).is_none());
        let backend = RealBackend::new().unwrap();
        let _ = backend.track_operation::<()>("bulk_edit", Some("steam"), Err(refusal()));
        assert!(backend.support_diagnostic().is_none());

        let failure = || PlatformError::other("Steam is gone");
        assert!(matches!(
            switch_event("steam", 1, &Err(failure())),
            Some(Event::PlatformSwitch { success: false, .. })
        ));
        assert!(matches!(
            switch_event("steam", 1, &Ok(())),
            Some(Event::PlatformSwitch { success: true, .. })
        ));
        let _ = backend.track_operation::<()>("bulk_edit", Some("steam"), Err(failure()));
        assert!(backend.support_diagnostic().is_some());
    }
}
