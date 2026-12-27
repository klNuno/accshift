use crate::context::{AppContext, AppCtx};
use crate::error::PlatformError;
use descriptor::{Descriptor, DescriptorOrigin, DescriptorService};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Canonical platform identifiers.
///
/// Single vocabulary shared by the service registry, the CLI and telemetry.
/// Note the dash in `battle-net`: telemetry account snapshots use these
/// constants too (`emit_accounts_snapshots` in accshift-app).
pub mod ids {
    pub const STEAM: &str = "steam";
    pub const RIOT: &str = "riot";
    pub const BATTLE_NET: &str = "battle-net";
    pub const UBISOFT: &str = "ubisoft";
    pub const ROBLOX: &str = "roblox";
    pub const EPIC: &str = "epic";
    pub const GOG: &str = "gog";
    pub const JAGEX: &str = "jagex";
    pub const DISCORD: &str = "discord";
    pub const EA: &str = "ea";
    pub const ROCKSTAR: &str = "rockstar";
    pub const CHATGPT: &str = "chatgpt";
    pub const CLAUDE: &str = "claude";
    pub const ANTIGRAVITY: &str = "antigravity";
    pub const GENSHIN: &str = "genshin";
    pub const STARRAIL: &str = "starrail";
    pub const ZENLESS: &str = "zenless";
    pub const PETITPLANET: &str = "petitplanet";

    /// Every platform the app knows about, in display order.
    pub const ALL: [&str; 18] = [
        STEAM,
        RIOT,
        BATTLE_NET,
        UBISOFT,
        ROBLOX,
        EPIC,
        GOG,
        JAGEX,
        DISCORD,
        EA,
        ROCKSTAR,
        CHATGPT,
        CLAUDE,
        ANTIGRAVITY,
        GENSHIN,
        STARRAIL,
        ZENLESS,
        PETITPLANET,
    ];
}

// Riot and Roblox have no native client on Linux or macOS, so their modules
// only build on Windows; `get_service("riot")` returns None elsewhere and
// `accshift platforms` reports them `available: false`. Battle.net has a
// native macOS client with the same config format (only the paths and the
// launcher differ), so it builds on Windows and macOS. Epic, Ubisoft and the
// other descriptor platforms decide their OS support in their descriptor.
#[cfg(any(windows, target_os = "macos"))]
pub mod battle_net;
/// Platforms described by a JSON descriptor and run by a single engine. GOG,
/// Jagex, Epic, Ubisoft, Discord, the EA app, Rockstar, ChatGPT, Claude,
/// Antigravity and the HoYoverse games live here instead of in a module of
/// their own.
pub mod descriptor;
#[cfg(windows)]
pub mod riot;
#[cfg(windows)]
pub mod roblox;
pub mod session_marks;
pub(crate) mod setup_jobs;
pub mod steam;

pub(crate) fn redact_id(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 2 {
        "***".into()
    } else {
        format!("{}***", chars[..2].iter().collect::<String>())
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn redact_opt(value: Option<&str>) -> serde_json::Value {
    match value {
        Some(v) => serde_json::Value::String(redact_id(v)),
        None => serde_json::Value::Null,
    }
}

pub(crate) fn log_platform_event(
    app_handle: &dyn AppContext,
    level: &str,
    source: &str,
    message: &str,
    details: impl Into<String>,
) {
    let details = details.into();
    let _ = crate::logging::append_app_log(
        app_handle,
        level,
        source,
        message,
        if details.is_empty() {
            None
        } else {
            Some(details.as_str())
        },
    );
}

pub(crate) fn log_platform_info(
    app_handle: &dyn AppContext,
    source: &str,
    message: &str,
    details: impl Into<String>,
) {
    log_platform_event(app_handle, "info", source, message, details);
}

pub(crate) fn log_platform_error(
    app_handle: &dyn AppContext,
    source: &str,
    message: &str,
    details: impl Into<String>,
) {
    log_platform_event(app_handle, "error", source, message, details);
}

/// Logs the failure and returns the error unchanged, preserving its
/// [`crate::error::PlatformErrorKind`]. Typical use:
/// `.map_err(|e| log_platform_failure(&app, "steam.get_accounts", e.into()))`.
pub(crate) fn log_platform_failure(
    app_handle: &dyn AppContext,
    source: &str,
    error: PlatformError,
) -> PlatformError {
    // The question the app asks next, not a failure.
    if steam::running_game_name(&error.message).is_some() {
        log_platform_info(
            app_handle,
            source,
            "Platform operation held back",
            &error.message,
        );
        return error;
    }
    log_platform_error(
        app_handle,
        source,
        "Platform operation failed",
        &error.message,
    );
    error
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How long a detached setup launch waits for the cross-process operation lock.
/// The command that spawned it still holds the lock when the task starts, and
/// a switch or a capture can hold it for several seconds after that.
pub(crate) const SETUP_LAUNCH_LOCK_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);

/// Runs a setup launch on its own thread and returns at once. A plain thread,
/// not tokio's blocking pool: the egui shell calls `begin_setup` from a job
/// thread that runs no tokio runtime, where `spawn_blocking` panics.
pub(crate) fn spawn_setup_launch(launch: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("accshift-setup-launch".into())
        .spawn(launch)
        .map(drop)
}

pub(crate) fn setup_expired(last_touched_at: u64, ttl_ms: u64) -> bool {
    expired_at(now_unix_ms(), last_touched_at, ttl_ms)
}

fn expired_at(now: u64, last_touched_at: u64, ttl_ms: u64) -> bool {
    now.saturating_sub(last_touched_at) > ttl_ms
}

pub(crate) fn make_setup_status(
    setup_id: &str,
    state: &str,
    account_id: impl Into<String>,
    display_name: impl Into<String>,
    error: impl Into<String>,
) -> SetupStatus {
    SetupStatus {
        setup_id: setup_id.to_string(),
        state: state.to_string(),
        account_id: account_id.into(),
        account_display_name: display_name.into(),
        error_message: error.into(),
        already_listed: false,
    }
}

/// Common setup status returned by all platforms.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    pub setup_id: String,
    pub state: String,
    pub account_id: String,
    pub account_display_name: String,
    pub error_message: String,
    /// The setup ended on an account that was in the list already: the user, or
    /// the browser for them, signed in to that one again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_listed: bool,
}

/// Riot's setup status when the signed-in session is not kept. The app
/// translates this message on every host, including mock setups.
pub const RIOT_SETUP_NOT_PERSISTED: &str =
    "Check 'Stay signed in' in the Riot Client, then sign out and sign back in.";

/// The client opened for manual login, without switching to a saved session.
pub const RIOT_SIGN_IN_REQUIRED: &str =
    "No saved Riot session. Please sign in to Riot Client and capture the session.";

/// A manual Riot capture with nothing to save: the client is closed, signed
/// out, or does not keep the login. The UI localizes it.
pub const RIOT_CAPTURE_SIGN_IN_FIRST: &str =
    "Open the Riot Client, and sign in to this account if needed with 'Stay signed in' checked, then capture again. Nothing was saved.";

/// A manual Riot capture while the client holds another account than the
/// profile's. The UI localizes it.
pub const RIOT_CAPTURE_OTHER_ACCOUNT: &str =
    "The Riot Client is signed in to a different account than this profile. Sign in to this profile's account, then capture again.";

/// A manual Riot capture of an account another profile already holds. The UI
/// localizes it.
pub const RIOT_CAPTURE_ALREADY_SAVED: &str =
    "This Riot account is already saved on another profile. Switch to that profile instead of capturing it here.";

/// Shared refusal for a targeted session refresh. The UI localizes it.
pub const RECONNECT_UNVERIFIED: &str = "Could not verify the selected account. Nothing was saved.";

/// A Roblox switch that stopped before it touched anything: the session live
/// on this PC is saved nowhere, and Roblox could not be asked whose it is. The
/// UI localizes it.
pub const ROBLOX_LIVE_SESSION_UNCHECKED: &str = "Roblox did not say whose session is open on this PC, so nothing was changed. Try again in a moment.";

/// Core trait that all platforms implement.
///
/// Methods take `AppCtx` by value because several impls move the context
/// into a setup thread ([`spawn_setup_launch`]). Helpers that only borrow take
/// `&dyn AppContext`. Callers with an `AppCtx` pass `&ctx` and let Deref
/// coercion handle the rest.
pub trait PlatformService: Send + Sync {
    // Account operations: returns platform-specific JSON.
    fn get_accounts(&self, app: AppCtx) -> Result<Value, PlatformError>;
    fn get_startup_snapshot(&self, app: AppCtx) -> Result<Value, PlatformError>;
    fn get_current_account(&self, app: AppCtx) -> Result<String, PlatformError>;
    /// `params` carries platform-specific extras (e.g. Steam's runAsAdmin/launchOptions).
    fn switch_account(
        &self,
        app: AppCtx,
        account_id: &str,
        params: Value,
    ) -> Result<(), PlatformError>;
    fn forget_account(&self, app: AppCtx, account_id: &str) -> Result<(), PlatformError>;
    /// Swaps the account's captured session with the one it replaced, for a
    /// platform that keeps both (`previousSession` in [`Self::get_accounts`]).
    /// The launcher restarts on it when the account is the one signed in.
    fn restore_previous_session(
        &self,
        _app: AppCtx,
        _account_id: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::other("No previous session is kept"))
    }

    // Setup flow
    fn begin_setup(&self, app: AppCtx, params: Value) -> Result<SetupStatus, PlatformError>;
    fn get_setup_status(&self, app: AppCtx, setup_id: &str) -> Result<SetupStatus, PlatformError>;
    fn cancel_setup(&self, app: AppCtx, setup_id: &str) -> Result<(), PlatformError>;

    // Path management (default: not supported)
    fn get_path(&self, _app: AppCtx) -> Result<String, PlatformError> {
        Err(PlatformError::other("Path management not supported"))
    }
    fn set_path(&self, _app: AppCtx, _path: &str) -> Result<(), PlatformError> {
        Ok(())
    }
    fn select_path(&self) -> Result<String, PlatformError> {
        Err(PlatformError::other("Path management not supported"))
    }

    /// Whether this launcher looks present on this machine.
    ///
    /// Only used to pick the platforms enabled by default on a fresh install,
    /// never to gate a feature: a user can always switch a platform on by
    /// hand, and detection has no way to be exhaustive.
    ///
    /// The default reads `get_path`, which every path-managing platform
    /// resolves from the real install (or from the user's override) and fails
    /// when it finds nothing. Existence is rechecked here because an override
    /// can outlive the folder it points at. Platforms without path management
    /// override this.
    fn is_installed(&self, app: AppCtx) -> bool {
        match self.get_path(app) {
            Ok(path) => {
                let trimmed = path.trim();
                !trimmed.is_empty() && Path::new(trimmed).exists()
            }
            Err(_) => false,
        }
    }

    // Account labeling (default: not supported)
    fn set_account_label(
        &self,
        _app: AppCtx,
        _account_id: &str,
        _label: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::other("Account labeling not supported"))
    }

    /// The spelling the platform's own switch resolves `account_id` to, for
    /// a caller matching it against [`Self::get_accounts`]. Unchanged unless
    /// the platform normalises ids.
    fn normalize_account_id(&self, account_id: &str) -> String {
        account_id.to_string()
    }

    /// Whether [`Self::dry_run`] answers on this platform.
    ///
    /// Asked before calling, so a caller reports "this platform has no plan"
    /// without reading an error message to find out.
    fn supports_dry_run(&self) -> bool {
        false
    }

    /// Everything switching to `account_id` would read, copy, write and close,
    /// without doing any of it.
    ///
    /// Only descriptor-driven platforms answer this today: the hand-written
    /// modules would each need their own plan, and the point of the descriptors
    /// is that they no longer have to.
    fn dry_run(&self, _app: AppCtx, _account_id: &str) -> Result<Value, PlatformError> {
        Err(PlatformError::other(
            "Dry run is only available for platforms described by a descriptor",
        ))
    }
}

fn platform_registry() -> &'static HashMap<&'static str, &'static dyn PlatformService> {
    static REGISTRY: OnceLock<HashMap<&'static str, &'static dyn PlatformService>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut map: HashMap<&'static str, &'static dyn PlatformService> = HashMap::new();
        map.insert(ids::STEAM, &steam::STEAM_SERVICE);
        #[cfg(target_os = "macos")]
        {
            map.insert(ids::BATTLE_NET, &battle_net::BATTLE_NET_SERVICE);
        }
        #[cfg(windows)]
        {
            map.insert(ids::RIOT, &riot::RIOT_SERVICE);
            map.insert(ids::BATTLE_NET, &battle_net::BATTLE_NET_SERVICE);
            map.insert(ids::ROBLOX, &roblox::ROBLOX_SERVICE);
        }
        // Descriptor-driven platforms register last so a hand-written module
        // always wins: converting one means deleting its module, never having
        // two services answer for the same id.
        for service in descriptor::services() {
            let id = ids::ALL
                .iter()
                .find(|known| **known == service.id())
                .copied()
                .unwrap_or_else(|| Box::leak(service.id().to_string().into_boxed_str()));
            map.entry(id)
                .or_insert(*service as &'static dyn PlatformService);
        }
        map
    })
}

/// Services built from the user's own descriptors, keyed by platform id.
///
/// Separate from [`platform_registry`] because that one is built once with no
/// context to hand, and a user descriptor is a file only an [`AppContext`] can
/// locate. Shipped platforms are looked up first, so a dropped-in file can
/// never take over an id this build already answers for.
fn user_registry() -> &'static RwLock<HashMap<String, &'static DescriptorService>> {
    static USER: OnceLock<RwLock<HashMap<String, &'static DescriptorService>>> = OnceLock::new();
    USER.get_or_init(|| RwLock::new(HashMap::new()))
}

/// A descriptor read fine but was not registered.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedPlatform {
    pub id: String,
    pub reason: String,
}

/// A file in the user's folder that is not a usable descriptor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedDescriptor {
    /// The file name, as the user sees it in the folder.
    pub source: String,
    /// Dotted path of the offending field, empty when the whole file failed.
    pub field: String,
    pub problem: String,
}

/// What the last read of the user's descriptor folder produced.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPlatformReport {
    /// The folder that was read, so a caller can say where to drop a file.
    pub dir: String,
    /// The descriptors now answering to [`get_service`], in load order. The
    /// whole descriptor travels, not just the id: the UI builds its
    /// platform entry from it and so needs no second description of a platform
    /// this build was never compiled to know about.
    pub loaded: Vec<Descriptor>,
    pub skipped: Vec<SkippedPlatform>,
    pub rejected: Vec<RejectedDescriptor>,
    /// The folder, or a file in it, could not be read (denied, locked): its
    /// error is in `rejected`, and `loaded` may lack a platform for that
    /// alone. A caller that needs every one, like a restore, reads again
    /// later rather than take this list for the whole.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

/// Reads the user's descriptor folder and makes every platform in it answer to
/// [`get_service`]. Calling it again is the hot reload: the folder is the
/// truth, so an id whose file is gone stops answering.
///
/// Services are leaked, because the registry hands out `&'static dyn
/// PlatformService`. A reload therefore leaks the descriptors it replaces, a
/// few kilobytes each: bounded by how often a human edits a file, and the
/// alternative is handing out a reference that can dangle mid-switch.
pub fn reload_user_platforms(app: &dyn AppContext) -> UserPlatformReport {
    let mut report = UserPlatformReport {
        dir: descriptor::user_dir(app)
            .map(|dir| dir.display().to_string())
            .unwrap_or_default(),
        ..UserPlatformReport::default()
    };

    let read = descriptor::read_user(app);
    report.incomplete = !read.complete;
    let descriptors = read.loaded;
    report.rejected = read
        .errors
        .into_iter()
        .map(|error| RejectedDescriptor {
            source: error.source,
            field: error.field,
            problem: error.problem,
        })
        .collect();

    let mut fresh: HashMap<String, &'static DescriptorService> = HashMap::new();
    for (path, descriptor) in descriptors {
        let id = descriptor.id.clone();
        if platform_registry().contains_key(id.as_str()) {
            report.skipped.push(SkippedPlatform {
                id: id.clone(),
                reason: format!("`{id}` is a platform this build already ships"),
            });
            continue;
        }
        if fresh.contains_key(&id) {
            report.skipped.push(SkippedPlatform {
                id: id.clone(),
                reason: format!("another file in this folder already declares `{id}`"),
            });
            continue;
        }
        if descriptor.current_profile().is_none() {
            report.skipped.push(SkippedPlatform {
                id: id.clone(),
                reason: format!("`{id}` declares no profile for this operating system"),
            });
            continue;
        }
        report.loaded.push(descriptor.clone());
        let service = DescriptorService::new(descriptor, DescriptorOrigin::User(path));
        fresh.insert(id, Box::leak(Box::new(service)));
    }

    if let Ok(mut registry) = user_registry().write() {
        *registry = fresh;
    }
    report
}

/// Whether this build compiled a platform in under that id.
///
/// The one question that separates "the user may add this" from "this is ours":
/// a shipped id is never overridable by a file in a folder, and never removable
/// by deleting one.
pub fn is_shipped(platform_id: &str) -> bool {
    platform_registry().contains_key(platform_id)
}

pub fn get_service(platform_id: &str) -> Option<&'static dyn PlatformService> {
    if let Some(service) = platform_registry().get(platform_id) {
        return Some(*service);
    }
    let registry = user_registry().read().ok()?;
    registry
        .get(platform_id)
        .map(|service| *service as &'static dyn PlatformService)
}

/// Every platform id the app can reach right now: the shipped ones in display
/// order, then whatever the user added, sorted.
pub fn all_ids() -> Vec<String> {
    let mut all: Vec<String> = ids::ALL.iter().map(|id| (*id).to_string()).collect();
    if let Ok(registry) = user_registry().read() {
        let mut user: Vec<String> = registry.keys().cloned().collect();
        user.sort();
        all.extend(user);
    }
    all
}

/// Ids of the platforms whose launcher was found on this machine, in
/// [`all_ids`] order. Platforms with no service on this OS are skipped, so the
/// result is always a set the app can actually enable.
pub fn detect_installed(app: AppCtx) -> Vec<String> {
    all_ids()
        .into_iter()
        .filter(|id| get_service(id).is_some_and(|service| service.is_installed(app.clone())))
        .collect()
}

pub fn require_service(platform_id: &str) -> Result<&'static dyn PlatformService, PlatformError> {
    get_service(platform_id)
        .ok_or_else(|| PlatformError::other(format!("Unknown platform: {platform_id}")))
}

#[cfg(test)]
mod tests;
