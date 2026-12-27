//! Telemetry: the event queue, the consent commands, plus the events other
//! commands record (failed operations, the switch, the first boot).
//!
//! The queue is `accshift_core::telemetry::Worker`; consent is read from the
//! config; the server calls are `/forget`, `/export` and `/consent`. The
//! endpoint is the build-time
//! `ACCSHIFT_TELEMETRY_URL` (`accshift_core::telemetry::TELEMETRY_URL`) for
//! [`RealBackend::new`], none for [`RealBackend::with_context`], and whatever
//! a test passes to [`RealBackend::with_telemetry_endpoint`].
//!
//! The queue starts when the shell calls [`RealBackend::start_telemetry`],
//! after the window. Before that, and for ever on a backend without an
//! endpoint, every event is dropped.

use super::platform::asks_about_a_game;
use super::RealBackend;
use crate::error::{BackendError, BackendResult};
use crate::types::{SettingsSnapshot, TelemetryUiState};
use accshift_core::config::{self, TelemetryConfig};
use accshift_core::error::PlatformError;
use accshift_core::platforms::ids;
use accshift_core::telemetry::{self, Event, ForgetOutcome, Handle, QueueParams, Worker};
use accshift_core::AppContext;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long [`RealBackend::end_telemetry_session`] waits for the final flush
/// on close.
pub const SHUTDOWN_FLUSH_DEADLINE: Duration = Duration::from_millis(2500);

/// The `surface` property of every event: the desktop app reports as the
/// GUI.
pub const SURFACE: &str = "gui";

/// The error of a telemetry network command on a backend that has no
/// endpoint ([`RealBackend::with_context`]): nothing leaves the machine.
pub const NO_ENDPOINT: &str = "telemetry_endpoint_unset";

/// The error of a deletion the server had nothing to apply to yet: the id
/// stays queued and the next starts ask again.
pub const FORGET_NOT_FOUND: &str = "telemetry_forget_not_found";

/// How long the server must keep knowing nobody by an id before the app stops
/// asking.
const FORGET_GIVE_UP_AFTER_MS: u64 = 24 * 60 * 60 * 1000;

/// The app version, the workspace's, which `tauri.conf.json` repeats.
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The running queue. The start time is not here: [`Telemetry`] keeps it
/// from the backend's construction.
struct Running {
    handle: Handle,
    worker: Mutex<Option<Worker>>,
}

/// The telemetry half of [`RealBackend`]: where events go and the queue once
/// it runs.
pub(super) struct Telemetry {
    endpoint: Option<String>,
    app_start: Instant,
    running: OnceLock<Running>,
}

impl Telemetry {
    pub(super) fn new(endpoint: Option<String>) -> Self {
        Self {
            endpoint,
            app_start: Instant::now(),
            running: OnceLock::new(),
        }
    }

    fn handle(&self) -> Option<&Handle> {
        self.running.get().map(|running| &running.handle)
    }

    /// `Handle::track`; a no-op until the queue runs.
    pub(super) fn track(&self, event: Event) {
        if let Some(handle) = self.handle() {
            handle.track(event);
        }
    }

    /// Reloads the consent from the config into the queue.
    fn refresh_consent(&self, c: &dyn AppContext) {
        if let Some(handle) = self.handle() {
            let cfg = config::load_config(c);
            handle.update_consent(telemetry::consent_from_config(&cfg.telemetry));
        }
    }

    /// `Handle::wait_for_pending_send`: a batch sent under the old consent
    /// lands before a deletion or an export.
    fn wait_for_pending_send(&self) {
        if let Some(handle) = self.handle() {
            handle.wait_for_pending_send();
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.app_start
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    }

    /// The endpoint and the blocking client of each `/forget`, `/export` and
    /// `/consent` call.
    fn direct_client(&self) -> Result<(String, String, reqwest::blocking::Client), String> {
        let endpoint = self
            .endpoint
            .clone()
            .ok_or_else(|| NO_ENDPOINT.to_string())?;
        let (ua, client) = blocking_client()?;
        Ok((endpoint, ua, client))
    }
}

/// The User-Agent and the client of the calls made outside the queue.
fn blocking_client() -> Result<(String, reqwest::blocking::Client), String> {
    let ua = telemetry::user_agent(app_version());
    let client = accshift_core::http::blocking_client_builder()
        .user_agent(ua.clone())
        .build()
        .map_err(|e| format!("client: {e}"))?;
    Ok((ua, client))
}

impl RealBackend {
    /// [`RealBackend::with_context`] with a telemetry endpoint: the queue,
    /// `/forget`, `/export` and `/consent` all go to `endpoint`. For tests
    /// against a local fake endpoint, and for a shell that wants another
    /// endpoint than the build-time one.
    pub fn with_telemetry_endpoint(ctx: accshift_core::AppCtx, endpoint: &str) -> Self {
        Self::build(ctx, Some(endpoint.trim_end_matches('/').to_string()))
    }

    /// Starts the queue with its default timings. Call once, from the shell's setup. False when
    /// the backend has no endpoint or the queue already runs.
    pub fn start_telemetry(&self) -> bool {
        self.start_telemetry_with(QueueParams::default())
    }

    /// [`Self::start_telemetry`] with other queue timings (tests flush sooner).
    /// `params.endpoint` is replaced by the backend's endpoint, so a queue can
    /// never send somewhere `/forget` would not.
    pub fn start_telemetry_with(&self, mut params: QueueParams) -> bool {
        let Some(endpoint) = self.telemetry.endpoint.clone() else {
            return false;
        };
        if self.telemetry.running.get().is_some() {
            return false;
        }
        let c = &*self.ctx;
        let mut cfg = config::load_config(c);
        if cfg.telemetry.onboarding_completed
            && cfg.telemetry.mode_a_enabled
            && !telemetry::install_id::is_valid(&cfg.telemetry.anonymous_id)
        {
            let anonymous_id = telemetry::install_id::generate();
            if config::update_config(c, |current| {
                current.telemetry.anonymous_id = anonymous_id.clone();
            })
            .is_ok()
            {
                cfg.telemetry.anonymous_id = anonymous_id;
            }
        }
        let consent = telemetry::consent_from_config(&cfg.telemetry);
        let tctx = telemetry::context_for(app_version(), SURFACE);
        spawn_forget_retry(
            self.ctx.clone(),
            endpoint.clone(),
            cfg.telemetry.pending_forget_install_ids,
            params.first_flush_interval,
        );
        params.endpoint = endpoint;
        let worker = Worker::spawn(tctx, consent, params);
        let running = Running {
            handle: worker.handle(),
            worker: Mutex::new(Some(worker)),
        };
        self.telemetry.running.set(running).is_ok()
    }

    /// True once [`Self::start_telemetry`] started the queue.
    pub fn telemetry_running(&self) -> bool {
        self.telemetry.running.get().is_some()
    }

    /// The close telemetry: `session_ended` with the time since start, then
    /// the final flush,
    /// bounded by [`SHUTDOWN_FLUSH_DEADLINE`]. Call after hiding the window.
    pub fn end_telemetry_session(&self) {
        let Some(running) = self.telemetry.running.get() else {
            return;
        };
        running.handle.track(Event::SessionEnded {
            duration_ms: self.telemetry.elapsed_ms(),
        });
        let taken = running
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(worker) = taken {
            worker.shutdown(SHUTDOWN_FLUSH_DEADLINE);
        }
    }

    /// The deep-link handler's counter: no URL, no
    /// account id, the event only.
    pub fn track_deep_link(&self) {
        self.telemetry.track(Event::DeepLinkUsed);
    }

    /// Records a command's result: a failed one
    /// records `operation_failed` with its typed error family, then goes back
    /// unchanged. A success records nothing, a refusal over a running game
    /// neither.
    pub(super) fn track_operation<T>(
        &self,
        operation: &str,
        platform_id: Option<&str>,
        result: Result<T, PlatformError>,
    ) -> BackendResult<T> {
        let failure = result.as_ref().err();
        if let Some(error) = failure.filter(|error| !asks_about_a_game(error)) {
            self.note_failure(platform_id.unwrap_or_default(), operation, error);
            self.telemetry.track(Event::OperationFailed {
                operation: operation.to_string(),
                platform: platform_id.map(str::to_string),
                error_code: telemetry::error_code_for_kind(error.kind).to_string(),
            });
        }
        result.map_err(BackendError::from)
    }

    /// The first boot telemetry: `first_run` once ever, `app_launched`, one `accounts_snapshot` per
    /// non-empty platform. Skipped entirely until the queue runs, so a
    /// backend that sends nothing does not mark the first run as reported
    /// (or read `loginusers.vdf` for nothing).
    pub(super) fn record_first_boot(&self) {
        if !self.telemetry_running() {
            return;
        }
        let duration_ms = self.telemetry.elapsed_ms();
        self.emit_first_run_once();
        self.telemetry.track(Event::AppLaunched { duration_ms });
        self.emit_accounts_snapshots();
    }

    /// Sends `first_run` once ever, after onboarding and with a mode on.
    fn emit_first_run_once(&self) {
        let c = &*self.ctx;
        let cfg = config::load_config(c);
        if cfg.telemetry.first_run_reported || !cfg.telemetry.onboarding_completed {
            return;
        }
        if !cfg.telemetry.mode_a_enabled && !cfg.telemetry.mode_b_enabled {
            return;
        }
        self.telemetry.track(Event::FirstRun);
        let _ = config::update_config(c, |current| {
            current.telemetry.first_run_reported = true;
        });
    }

    /// One account count per platform: Steam counted
    /// from `loginusers.vdf` (zero when Steam is missing), the others from
    /// the config.
    fn emit_accounts_snapshots(&self) {
        let cfg = config::load_config(&*self.ctx);
        let steam_count = accshift_core::platforms::steam::get_accounts(self.ctx.clone())
            .map(|accounts| accounts.len() as u64)
            .unwrap_or(0);
        let listed = |id: &str| {
            let section = cfg.custom_platforms.get(id);
            section.map_or(0, |section| section.accounts.len() as u64)
        };
        let counts: [(&str, u64); 18] = [
            (ids::STEAM, steam_count),
            (ids::RIOT, cfg.riot.profiles.len() as u64),
            (ids::BATTLE_NET, cfg.battle_net.accounts.len() as u64),
            (ids::UBISOFT, cfg.ubisoft.accounts.len() as u64),
            (ids::ROBLOX, cfg.roblox.accounts.len() as u64),
            (ids::EPIC, cfg.epic.accounts.len() as u64),
            (ids::GOG, cfg.gog.accounts.len() as u64),
            (ids::JAGEX, cfg.jagex.accounts.len() as u64),
            (ids::DISCORD, cfg.discord.accounts.len() as u64),
            (ids::EA, listed(ids::EA)),
            (ids::ROCKSTAR, listed(ids::ROCKSTAR)),
            (ids::CHATGPT, listed(ids::CHATGPT)),
            (ids::CLAUDE, listed(ids::CLAUDE)),
            (ids::ANTIGRAVITY, listed(ids::ANTIGRAVITY)),
            (ids::GENSHIN, listed(ids::GENSHIN)),
            (ids::STARRAIL, listed(ids::STARRAIL)),
            (ids::ZENLESS, listed(ids::ZENLESS)),
            (ids::PETITPLANET, listed(ids::PETITPLANET)),
        ];
        for (platform, count) in counts {
            if count > 0 {
                self.telemetry.track(Event::AccountsSnapshot {
                    platform: platform.to_string(),
                    count,
                });
            }
        }
    }

    /// Sends the `/forget` calls still pending.
    fn retry_pending_forgets(&self) -> Result<(), String> {
        let c = &*self.ctx;
        let pending = config::load_config(c).telemetry.pending_forget_install_ids;
        if pending.is_empty() {
            return Ok(());
        }
        self.telemetry.wait_for_pending_send();
        let (endpoint, ua, client) = self.telemetry.direct_client()?;
        send_pending_forgets(c, &endpoint, &ua, &client, &pending)
    }
}

/// Sends a `/forget` per id and writes each answer to the config.
fn send_pending_forgets(
    c: &dyn AppContext,
    endpoint: &str,
    ua: &str,
    client: &reqwest::blocking::Client,
    pending: &[String],
) -> Result<(), String> {
    process_pending_forgets(
        pending,
        |install_id| telemetry::forget(client, endpoint, ua, install_id),
        |install_id, outcome| {
            let mut settled = true;
            config::update_config(c, |cfg| match outcome {
                ForgetOutcome::Deleted => complete_mode_b_forget(&mut cfg.telemetry, install_id),
                ForgetOutcome::NotFound => {
                    settled = note_mode_b_not_found(&mut cfg.telemetry, install_id, now_unix_ms());
                }
            })?;
            Ok(settled)
        },
    )
}

/// Asks again, once per start, for the deletions an earlier session left
/// pending. Independent of consent: both modes can be off. It waits as long as
/// the queue's first flush, when a session opened with the computer has its
/// network. `pending` is read before the wait, so no batch of this session can
/// carry one of its ids.
fn spawn_forget_retry(
    ctx: accshift_core::AppCtx,
    endpoint: String,
    pending: Vec<String>,
    delay: Duration,
) {
    if pending.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("accshift-telemetry-forget".into())
        .spawn(move || {
            std::thread::sleep(delay);
            let sent = blocking_client().and_then(|(ua, client)| {
                send_pending_forgets(&*ctx, &endpoint, &ua, &client, &pending)
            });
            if let Err(e) = sent {
                eprintln!("telemetry: pending deletion not confirmed: {e}");
            }
        });
    if let Err(e) = spawned {
        eprintln!("telemetry: deletion retry not started: {e}");
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Turns mode B off, clears the install id and queues it for a `/forget`.
pub fn stage_mode_b_opt_out(cfg: &mut TelemetryConfig) {
    cfg.mode_b_enabled = false;
    let install_id = std::mem::take(&mut cfg.install_id);
    if !install_id.is_empty()
        && !cfg
            .pending_forget_install_ids
            .iter()
            .any(|pending| pending == &install_id)
    {
        cfg.pending_forget_install_ids.push(install_id);
    }
}

/// Drops an install id from the pending forgets once its `/forget` worked.
pub fn complete_mode_b_forget(cfg: &mut TelemetryConfig, install_id: &str) {
    cfg.pending_forget_install_ids
        .retain(|pending| pending != install_id);
    cfg.forget_not_found_at.remove(install_id);
}

/// Records that the server knows nobody by a pending id. One such answer
/// proves nothing, the profile of a first batch appears after it was sent. The
/// id is dropped, and true returned, only when the server still says so more
/// than a day after it first did.
pub fn note_mode_b_not_found(cfg: &mut TelemetryConfig, install_id: &str, now_ms: u64) -> bool {
    if !cfg
        .pending_forget_install_ids
        .iter()
        .any(|pending| pending == install_id)
    {
        return true;
    }
    let first = cfg
        .forget_not_found_at
        .entry(install_id.to_string())
        .or_insert(now_ms);
    // A clock set back since would otherwise keep the id for as long as it was
    // ahead.
    *first = now_ms.min(*first);
    if now_ms - *first <= FORGET_GIVE_UP_AFTER_MS {
        return false;
    }
    complete_mode_b_forget(cfg, install_id);
    true
}

/// The install ids to forget: the active id
/// first, then the pending ones, each once.
pub fn telemetry_install_ids(cfg: &TelemetryConfig) -> Vec<String> {
    let mut ids = Vec::with_capacity(1 + cfg.pending_forget_install_ids.len());
    if !cfg.install_id.is_empty() {
        ids.push(cfg.install_id.clone());
    }
    for id in &cfg.pending_forget_install_ids {
        if !id.is_empty() && !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

/// Sends each pending `/forget` and records its answer; `record` tells whether
/// the id left the queue. The first failure stops the run. An id the server
/// does not know does not, but the run ends in [`FORGET_NOT_FOUND`] while one
/// is still queued.
pub fn process_pending_forgets(
    pending: &[String],
    mut forget: impl FnMut(&str) -> Result<ForgetOutcome, String>,
    mut record: impl FnMut(&str, ForgetOutcome) -> Result<bool, String>,
) -> Result<(), String> {
    let mut all_settled = true;
    for install_id in pending {
        let outcome = forget(install_id)?;
        all_settled &= record(install_id, outcome)?;
    }
    if all_settled {
        Ok(())
    } else {
        Err(FORGET_NOT_FOUND.into())
    }
}

/// Backs `Backend::telemetry_get_state`.
pub(super) fn get_state(c: &dyn AppContext) -> TelemetryUiState {
    let cfg = config::load_config(c).telemetry;
    TelemetryUiState {
        mode_a_enabled: cfg.mode_a_enabled,
        mode_b_enabled: cfg.mode_b_enabled,
        install_id_set: !cfg.install_id.is_empty()
            || cfg
                .pending_forget_install_ids
                .iter()
                .any(|id| !id.is_empty()),
        forget_pending: !cfg.pending_forget_install_ids.is_empty(),
        onboarding_completed: cfg.onboarding_completed,
    }
}

/// Backs `Backend::telemetry_set_mode_a`.
pub(super) fn set_mode_a(backend: &RealBackend, enabled: bool) -> BackendResult<()> {
    let c = &*backend.ctx;
    config::update_config(c, |cfg| {
        cfg.telemetry.mode_a_enabled = enabled;
        if enabled && !telemetry::install_id::is_valid(&cfg.telemetry.anonymous_id) {
            cfg.telemetry.anonymous_id = telemetry::install_id::generate();
        }
    })?;
    backend.telemetry.refresh_consent(c);
    Ok(())
}

/// Backs `Backend::telemetry_set_mode_b`. Off stages
/// the id in the deletion outbox, refreshes consent, then calls `/forget`;
/// the id leaves the outbox only once the endpoint deleted its data. An error
/// means the deletion is still pending, the mode is off either way.
pub(super) fn set_mode_b(backend: &RealBackend, enabled: bool) -> BackendResult<()> {
    let c = &*backend.ctx;
    if enabled {
        config::update_config(c, |cfg| {
            cfg.telemetry.mode_b_enabled = true;
            if cfg.telemetry.install_id.is_empty() {
                cfg.telemetry.install_id = telemetry::install_id::generate();
            }
        })?;
        backend.telemetry.refresh_consent(c);
        Ok(())
    } else {
        config::update_config(c, |cfg| stage_mode_b_opt_out(&mut cfg.telemetry))?;
        backend.telemetry.refresh_consent(c);
        Ok(backend.retry_pending_forgets()?)
    }
}

/// Backs `Backend::telemetry_retry_forget`.
pub(super) fn retry_forget(backend: &RealBackend) -> BackendResult<()> {
    Ok(backend.retry_pending_forgets()?)
}

/// The tour's basic choice keeps an existing opt-out. Only the explicit
/// enhanced choice or the privacy settings can opt back in.
pub(super) fn complete_onboarding(
    backend: &RealBackend,
    mode_a_enabled: bool,
    mode_b_enabled: bool,
) -> BackendResult<()> {
    let mut choice = match (mode_a_enabled, mode_b_enabled) {
        (false, false) => telemetry::ConsentChoice::Refused,
        (true, false) => telemetry::ConsentChoice::Basic,
        (true, true) => telemetry::ConsentChoice::Enhanced,
        (false, true) => return Err("mode_b_requires_mode_a".into()),
    };
    let c = &*backend.ctx;
    config::update_config(c, |cfg| {
        let t = &mut cfg.telemetry;
        if choice == telemetry::ConsentChoice::Basic && t.onboarding_completed && !t.mode_a_enabled
        {
            choice = telemetry::ConsentChoice::Refused;
        }
        t.onboarding_completed = true;
        t.mode_a_enabled = choice != telemetry::ConsentChoice::Refused;
        if mode_b_enabled {
            t.mode_b_enabled = true;
        } else {
            stage_mode_b_opt_out(t);
        }
        if t.mode_a_enabled && !telemetry::install_id::is_valid(&t.anonymous_id) {
            t.anonymous_id = telemetry::install_id::generate();
        }
        if mode_b_enabled && t.install_id.is_empty() {
            t.install_id = telemetry::install_id::generate();
        }
    })?;
    backend.telemetry.refresh_consent(c);
    // Deletion is independent of analytics. A failed request stays in the
    // outbox, without making the saved opt-out look like a failed choice.
    if !mode_b_enabled {
        let _ = backend.retry_pending_forgets();
    }
    if choice == telemetry::ConsentChoice::Refused {
        return Ok(());
    }

    let Some(endpoint) = backend.telemetry.endpoint.clone() else {
        return Ok(());
    };
    let handle = backend.telemetry.handle().cloned();
    std::thread::Builder::new()
        .name("accshift-telemetry-consent".into())
        .spawn(move || {
            if let Some(handle) = handle {
                handle.wait_for_pending_send();
            }
            let version = app_version();
            let ua = telemetry::user_agent(version);
            let client = match accshift_core::http::blocking_client_builder()
                .user_agent(ua.clone())
                .build()
            {
                Ok(client) => client,
                Err(e) => {
                    eprintln!("telemetry: consent client failed: {e}");
                    return;
                }
            };
            if let Err(e) =
                telemetry::record_consent_choice(&client, &endpoint, &ua, choice, version)
            {
                eprintln!("telemetry: consent choice failed: {e}");
            }
        })
        .map_err(|e| format!("task: {e}"))?;
    Ok(())
}

/// Backs `Backend::telemetry_export`: one export per
/// install id, the bare export for one, `{ "installations": [..] }` for
/// several.
pub(super) fn export(backend: &RealBackend) -> BackendResult<Value> {
    let cfg = config::load_config(&*backend.ctx).telemetry;
    let install_ids = telemetry_install_ids(&cfg);
    if install_ids.is_empty() {
        return Err("mode_b_disabled".into());
    }
    backend.telemetry.wait_for_pending_send();
    let (endpoint, ua, client) = backend.telemetry.direct_client()?;
    let mut exports = Vec::with_capacity(install_ids.len());
    for install_id in install_ids {
        exports.push(telemetry::export(&client, &endpoint, &ua, &install_id)?);
    }
    if exports.len() == 1 {
        Ok(exports.pop().expect("one export"))
    } else {
        Ok(json!({ "installations": exports }))
    }
}

/// Backs `Backend::telemetry_track_update`: an unknown
/// stage is a UI bug and records nothing.
pub(super) fn update_event(
    stage: &str,
    target_version: Option<&str>,
    error_code: Option<&str>,
) -> Option<Event> {
    let stage = match stage {
        "available" => telemetry::UpdateStage::Available,
        "downloaded" => telemetry::UpdateStage::Downloaded,
        "applied" => telemetry::UpdateStage::Applied,
        "failed" => telemetry::UpdateStage::Failed,
        _ => return None,
    };
    Some(Event::Update {
        stage,
        target_version: target_version.map(str::to_string),
        error_code: error_code.map(str::to_string),
    })
}

/// Backs `Backend::telemetry_track_settings_snapshot`.
pub(super) fn settings_snapshot_event(snapshot: &SettingsSnapshot) -> Event {
    Event::SettingsSnapshot {
        ui_language: snapshot.ui_language.clone(),
        enabled_platforms: snapshot.enabled_platforms.clone(),
        personas_enabled: snapshot.personas_enabled,
        pin_enabled: snapshot.pin_enabled,
        cli_enabled: snapshot.cli_enabled,
        deep_links_enabled: snapshot.deep_links_enabled,
        streamer_mode: snapshot.streamer_mode.clone(),
        animations: snapshot.animations.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD_ID: &str = "550e8400-e29b-41d4-a716-446655440000";
    const NEW_ID: &str = "797f20fe-94de-4e89-98a2-ae3a3273ad1e";

    #[test]
    fn opt_out_stages_the_id_once_and_forget_keeps_a_new_opt_in() {
        let mut cfg = TelemetryConfig {
            mode_b_enabled: true,
            install_id: OLD_ID.into(),
            pending_forget_install_ids: vec![OLD_ID.into()],
            ..Default::default()
        };
        stage_mode_b_opt_out(&mut cfg);
        assert!(!cfg.mode_b_enabled);
        assert!(cfg.install_id.is_empty());
        assert_eq!(cfg.pending_forget_install_ids, [OLD_ID]);

        cfg.install_id = NEW_ID.into();
        cfg.mode_b_enabled = true;
        complete_mode_b_forget(&mut cfg, OLD_ID);
        assert!(cfg.pending_forget_install_ids.is_empty());
        assert_eq!(cfg.install_id, NEW_ID);
    }

    #[test]
    fn install_ids_list_the_active_one_first_and_each_once() {
        let cfg = TelemetryConfig {
            install_id: NEW_ID.into(),
            pending_forget_install_ids: vec![OLD_ID.into(), NEW_ID.into(), String::new()],
            ..Default::default()
        };
        assert_eq!(telemetry_install_ids(&cfg), [NEW_ID, OLD_ID]);
    }

    #[test]
    fn a_failed_forget_stops_the_run_and_is_not_acknowledged() {
        let pending = vec![OLD_ID.to_string(), NEW_ID.to_string()];
        let mut acknowledged = Vec::new();
        let result = process_pending_forgets(
            &pending,
            |id| {
                if id == NEW_ID {
                    Err("worker unavailable".into())
                } else {
                    Ok(ForgetOutcome::Deleted)
                }
            },
            |id, _| {
                acknowledged.push(id.to_string());
                Ok(true)
            },
        );
        assert_eq!(result, Err("worker unavailable".into()));
        assert_eq!(acknowledged, [OLD_ID]);
    }

    #[test]
    fn an_unknown_id_stays_queued_without_blocking_the_others() {
        let pending = vec![OLD_ID.to_string(), NEW_ID.to_string()];
        let mut recorded = Vec::new();
        let result = process_pending_forgets(
            &pending,
            |id| {
                Ok(if id == OLD_ID {
                    ForgetOutcome::NotFound
                } else {
                    ForgetOutcome::Deleted
                })
            },
            |id, outcome| {
                recorded.push(id.to_string());
                Ok(outcome == ForgetOutcome::Deleted)
            },
        );
        assert_eq!(result, Err(FORGET_NOT_FOUND.into()));
        assert_eq!(recorded, [OLD_ID, NEW_ID]);
    }

    #[test]
    fn an_unknown_id_is_dropped_after_two_answers_a_day_apart() {
        const HOUR: u64 = 60 * 60 * 1000;
        let start = 1_785_846_896_000;
        let mut cfg = TelemetryConfig {
            pending_forget_install_ids: vec![OLD_ID.into(), NEW_ID.into()],
            ..Default::default()
        };
        assert!(!note_mode_b_not_found(&mut cfg, OLD_ID, start));
        // Any number of answers within a day count as one.
        assert!(!note_mode_b_not_found(&mut cfg, OLD_ID, start + HOUR));
        assert!(!note_mode_b_not_found(&mut cfg, OLD_ID, start + 24 * HOUR));
        assert_eq!(cfg.pending_forget_install_ids, [OLD_ID, NEW_ID]);

        assert!(note_mode_b_not_found(
            &mut cfg,
            OLD_ID,
            start + 24 * HOUR + 1
        ));
        assert_eq!(cfg.pending_forget_install_ids, [NEW_ID]);
        assert!(cfg.forget_not_found_at.is_empty());
        // Settled by another call meanwhile: nothing to write down.
        assert!(note_mode_b_not_found(&mut cfg, OLD_ID, start));
        assert!(cfg.forget_not_found_at.is_empty());
    }

    #[test]
    fn a_clock_set_back_restarts_the_day() {
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let now = 1_785_846_896_000;
        let mut cfg = TelemetryConfig {
            pending_forget_install_ids: vec![OLD_ID.into()],
            ..Default::default()
        };
        assert!(!note_mode_b_not_found(&mut cfg, OLD_ID, now + 365 * DAY));
        assert!(!note_mode_b_not_found(&mut cfg, OLD_ID, now));
        assert!(note_mode_b_not_found(&mut cfg, OLD_ID, now + DAY + 1));
    }

    #[test]
    fn an_unknown_update_stage_records_nothing() {
        assert!(update_event("bogus", None, None).is_none());
        assert_eq!(
            update_event("failed", Some("1.2.3"), Some("io"))
                .unwrap()
                .name(),
            "update_failed"
        );
    }
}
