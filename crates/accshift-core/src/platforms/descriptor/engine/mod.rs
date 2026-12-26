//! The generic engine: one implementation of [`PlatformService`] that executes
//! whatever a descriptor says.
//!
//! Everything the hand-written platform modules had in common lives here once:
//! resolve the launcher, read the account id, copy the live session into an
//! encrypted per-account snapshot, copy one back, close the launcher, start it
//! again. What differs between platforms is data, not code.
//!
//! Every path this file touches comes from [`Runtime::path`], which resolves a
//! template and checks it against the descriptor's roots. There is no other
//! way to obtain one, so a step added later cannot skip the sandbox.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::config::{self, AppConfig, LastSwitch};
use crate::error::{PlatformError, PlatformErrorKind};
use crate::platforms::setup_jobs::{SetupJobs, DEFAULT_SETUP_TTL_MS};
use crate::platforms::{
    log_platform_error, log_platform_info, make_setup_status, now_unix_ms, redact_id,
    PlatformService, SetupStatus,
};
use crate::snapshot_crypto::{
    self, free_dir_secrets, read_decrypted_bytes, DirCopyOptions, PREVIOUS_CAPTURE_DIR,
};
use crate::{AppContext, AppCtx};

use super::config_bridge;
use super::cred::{self, Credential};
use super::hooks::{self, HookContext, HookIdentity};
use super::paths::{is_inside, lexically_normalise, path_starts_with, PathResolver, Sandbox};
use super::plan::{DryRunPlan, PlanAction, PlanStep, PlanTargetKind};
use super::reg;
use super::schema::{
    Condition, CurrentSource, Descriptor, Discovery, EntryKind, Executable, ExecutableCandidate,
    IdentitySource, NameSource, OsProfile, PathSpec, PathTemplate, RegistryItem, INSTALL_DIR,
};

mod access;
mod clearing;
mod dry_run;
mod executable;
mod fs_probe;
mod identity;
mod journal;
mod members;
mod names;
mod operations;
mod reads;
mod restore;
mod session;
mod snapshot;
mod state_item;

#[allow(unused_imports)]
use self::fs_probe::*;
#[allow(unused_imports)]
use self::journal::*;
use self::restore::*;

/// Where a descriptor came from. Shipped descriptors are read-only; a user
/// descriptor lives in the data folder and can be edited or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescriptorOrigin {
    Embedded,
    User(PathBuf),
}

/// One account as accshift-app's `PlatformAccount` reads it, for every
/// descriptor-driven platform. The field names match what the hand-written
/// modules serialize, so no adapter changes when a platform is converted.
/// Public so the CLI tests serialize the real payload.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DescriptorAccount {
    pub account_id: String,
    pub label: String,
    pub last_used_at: Option<u64>,
    pub snapshot_saved: bool,
    /// The capture the latest one replaced is still there to bring back.
    pub previous_session: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DescriptorStartupSnapshot {
    accounts: Vec<DescriptorAccount>,
    current_account: String,
}

/// Which of an account's captures a switch puts in place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Capture {
    Latest,
    Previous,
}

/// What a restore leaves as the live session.
#[derive(Clone, Copy)]
enum Live<'a> {
    /// The one this capture holds.
    Of(&'a Path),
    /// None: an account is about to be added.
    Nobody,
    /// The one there is, which the restore does not concern.
    Untouched,
}

/// What is about to replace the live session: an add deletes what the
/// descriptor clears on setup, a switch writes over all of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplacedBy {
    Add,
    Switch,
}

/// Where the first half of a setup flow left off.
enum BeginOutcome {
    /// The signed-in session was adopted: nothing left to do.
    Adopted(SetupStatus),
    /// The live session is cleared and a job registered under this id.
    AwaitSignIn(String),
}

/// Setup jobs remember which accounts existed when the flow started, so a
/// "new" account can be told from the one already signed in.
#[derive(Clone, Default)]
struct SetupJob {
    known_account_ids: HashSet<String>,
    /// When the flow began, for the conditions that hold only after a delay.
    started_at: u64,
    /// The real ids of the accounts listed under one we minted: they are on no
    /// row, and none of them is a new account.
    listed_under_another_id: HashSet<String>,
    /// Since when the trigger holds, for [`Setup::settle_ms`](super::schema::Setup).
    triggered_at: Option<u64>,
    /// The user signed in, and the launcher has yet to close.
    closing: bool,
    /// Nobody was signed in once the flow was ready for it: an account signed in
    /// since is one that signed in again.
    signed_out: bool,
    /// The flow reached the launcher's next generation. While that one updates
    /// itself, what is left of the old one says nothing about this sign-in.
    on_successor: bool,
}

pub struct DescriptorService {
    descriptor: Descriptor,
    origin: DescriptorOrigin,
    jobs: SetupJobs<SetupJob>,
    /// Where the launcher's next generation may be installed, there or not.
    successor_places: OnceLock<Vec<PathBuf>>,
    /// Whether the last look found it, and how often that changed.
    successor_seen: Mutex<(bool, usize)>,
    /// Overrides the environment templates resolve against, so tests run
    /// against a fabricated machine.
    #[cfg(test)]
    env_override: Option<Vec<(String, String)>>,
    #[cfg(test)]
    probes: TestProbes,
}

/// Counts of the things a test cannot see from outside.
#[cfg(test)]
#[derive(Default)]
struct TestProbes {
    /// Starts the engine asked for. Tests declare no launch step, so this is
    /// the only trace a start leaves.
    launches: std::sync::atomic::AtomicUsize,
    runtimes: std::sync::atomic::AtomicUsize,
    log_reads: std::sync::atomic::AtomicUsize,
    /// Processes that refuse to close, as [`crate::os::quit_processes_and_wait`]
    /// reports them.
    stuck: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The one process that runs, `None` to look at the machine.
    open: std::sync::Mutex<Option<String>>,
    /// When it was started, in Unix milliseconds.
    started: std::sync::Mutex<Option<u64>>,
    /// Answers for the user when Windows would ask them for write access. A
    /// test that says nothing refuses: no test shows the prompt.
    grant: std::sync::Mutex<Option<GrantHook>>,
    /// The folders write access was asked for.
    asked: std::sync::Mutex<Vec<PathBuf>>,
    /// Panics before this step of a restore, which stops it with nothing
    /// cleaned up, as a power cut would.
    power_cut_at: std::sync::Mutex<Option<usize>>,
    /// Runs before each step of a restore.
    at_restore_step: std::sync::Mutex<Option<StepHook>>,
    /// Looks for the launcher's next generation, and what runs before each.
    looks: std::sync::atomic::AtomicUsize,
    at_look: std::sync::Mutex<Option<StepHook>>,
}

#[cfg(test)]
type StepHook = Box<dyn Fn(usize) + Send>;

#[cfg(test)]
type GrantHook = Box<dyn Fn(&Path) + Send>;

#[cfg(test)]
fn probe(counter: &std::sync::atomic::AtomicUsize) {
    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

impl DescriptorService {
    pub fn new(descriptor: Descriptor, origin: DescriptorOrigin) -> Self {
        // SetupJobs labels its errors with a `&'static str` because platforms
        // hold it in a static. A descriptor's name is only known at run time,
        // and services live as long as the process, so leaking the label once
        // per service is the honest cost of keeping those messages readable.
        let label: &'static str = Box::leak(descriptor.short_name.clone().into_boxed_str());
        Self {
            descriptor,
            origin,
            jobs: SetupJobs::new(label, DEFAULT_SETUP_TTL_MS),
            successor_places: OnceLock::new(),
            successor_seen: Mutex::default(),
            #[cfg(test)]
            env_override: None,
            #[cfg(test)]
            probes: TestProbes::default(),
        }
    }

    /// Resolves templates against `env` instead of this process's environment.
    #[cfg(test)]
    pub fn with_environment<K: Into<String>, V: Into<String>>(
        mut self,
        env: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        self.env_override = Some(env.into_iter().map(|(k, v)| (k.into(), v.into())).collect());
        self
    }

    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    pub fn origin(&self) -> &DescriptorOrigin {
        &self.origin
    }

    pub fn id(&self) -> &str {
        &self.descriptor.id
    }

    // -----------------------------------------------------------------------
    // Runtime assembly
    // -----------------------------------------------------------------------

    /// What the descriptor says of the launcher this machine has.
    fn profile(&self) -> Result<&OsProfile, String> {
        let profile = self.descriptor.current_profile().ok_or_else(|| {
            format!(
                "{} is not supported on this operating system",
                self.descriptor.name
            )
        })?;
        let Some(next) = profile.successor.as_deref() else {
            return Ok(profile);
        };
        let found = self.has_successor(next);
        let mut seen = self.successor_seen();
        if seen.0 != found {
            *seen = (found, seen.1 + 1);
        }
        Ok(if found { next } else { profile })
    }

    fn successor_seen(&self) -> MutexGuard<'_, (bool, usize)> {
        self.successor_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The launcher an operation starts on, for [`Self::still_on`].
    fn generation(&self) -> Result<Generation<'_>, String> {
        let profile = self.profile()?;
        let changes = self.successor_seen().1;
        Ok(Generation { profile, changes })
    }

    /// Stops an operation before it writes, when any look since its start
    /// found the other launcher: a launcher that updates itself is gone for a
    /// moment. One would be captured and the session of the other replaced.
    fn still_on(&self, start: &Generation<'_>) -> Result<(), String> {
        self.profile()?;
        if self.successor_seen().1 == start.changes {
            return Ok(());
        }
        Err(format!("{}{LAUNCHER_REPLACED}", self.descriptor.name))
    }

    /// Every generation of the launcher the descriptor knows on this system.
    fn generations(&self) -> impl Iterator<Item = &OsProfile> {
        let first = self.descriptor.current_profile();
        let next = first.and_then(|profile| profile.successor.as_deref());
        first.into_iter().chain(next)
    }

    fn base_resolver(&self) -> PathResolver {
        #[cfg(test)]
        if let Some(env) = &self.env_override {
            return PathResolver::from_env(env.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        PathResolver::from_process_env()
    }

    /// Builds the resolver and the sandbox for one operation.
    ///
    /// The install directory is only looked up when a template actually asks
    /// for it: resolving the executable reads the config and hits the disk,
    /// and most operations never need it.
    fn runtime(&self, app: &dyn AppContext) -> Result<Runtime<'_>, String> {
        self.build_runtime(|| Cow::Owned(config::load_config(app)))
    }

    /// [`Self::runtime`] for a caller that already holds the config, asked for
    /// only when the profile needs something of it.
    fn build_runtime<'c>(
        &self,
        config: impl FnOnce() -> Cow<'c, AppConfig>,
    ) -> Result<Runtime<'_>, String> {
        #[cfg(test)]
        probe(&self.probes.runtimes);
        let profile = self.profile()?;
        let mut resolver = self.base_resolver();
        let uses_install_dir = profile_uses_install_dir(profile);
        let lags = late_session(&profile.identity.source).is_some();
        let cfg = (uses_install_dir || lags).then(config);
        if let Some(cfg) = cfg.as_deref().filter(|_| uses_install_dir) {
            let by_hand = config_bridge::path_override_in(cfg, &self.descriptor.id);
            if let Ok(exe) = self.locate_executable(&by_hand) {
                if let Some(dir) = exe.parent() {
                    resolver = resolver.with_install_dir(dir);
                }
            }
        }
        // A root that does not resolve here stops the operation. Every path the
        // steps below build is checked against these, so carrying on with a
        // half-built sandbox would mean carrying on with no sandbox.
        let sandbox = Sandbox::new(&profile.roots, &resolver).map_err(|e| e.to_string())?;
        Ok(Runtime {
            profile,
            resolver,
            sandbox,
            last_switch: cfg
                .filter(|_| lags)
                .and_then(|cfg| config_bridge::last_switch_in(&cfg, &self.descriptor.id)),
        })
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// What one read of the account list works from. See
/// [`DescriptorService::read_view`].
struct ReadView<'a> {
    runtime: Runtime<'a>,
    cfg: AppConfig,
    /// The account signed in now, from whichever source the descriptor names.
    current: Option<String>,
    snapshots: Option<PathBuf>,
}

/// See [`DescriptorService::generation`].
struct Generation<'a> {
    profile: &'a OsProfile,
    changes: usize,
}

/// One operation's resolved view of a descriptor.
struct Runtime<'a> {
    profile: &'a OsProfile,
    resolver: PathResolver,
    sandbox: Sandbox,
    /// The session accshift last put in place, for a launcher that names its
    /// account late: see [`NativeHook::late_session`](hooks::NativeHook).
    last_switch: Option<LastSwitch>,
}

impl Runtime<'_> {
    /// Resolves a state path and refuses it if it falls outside the roots.
    fn path(&self, template: &PathTemplate) -> Result<PathBuf, PlatformError> {
        let resolved = self.resolver.resolve(template)?;
        self.sandbox.ensure_allowed(&resolved)?;
        Ok(resolved)
    }

    /// What a hook gets: only paths the descriptor declared, and only after the
    /// sandbox has cleared them, so it cannot widen its own reach.
    fn hook_context(&self, paths: &BTreeMap<String, PathTemplate>) -> HookContext {
        let resolved = paths
            .iter()
            .filter_map(|(key, template)| Some((key.clone(), self.path(template).ok()?)));
        HookContext::new(resolved.collect())
    }

    /// Refuses a file of `jsonMembers` that something else in the state also
    /// takes. The validation compares the paths as they are written, and two
    /// variables may lead to one place.
    fn check_json_files(&self) -> Result<(), String> {
        let state = &self.profile.state;
        for (index, item) in state.json_members.iter().enumerate() {
            let live = self.spec_path(&item.live)?;
            let is_live = |other: &Path| is_inside(&live, other) && is_inside(other, &live);
            let mut taken_by = None;
            for other in &state.json_members[..index] {
                if other.live != item.live && is_live(&self.spec_path(&other.live)?) {
                    taken_by = Some("another path of `state.jsonMembers`");
                }
            }
            for file in &state.files {
                if is_live(&self.spec_path(&file.live)?) {
                    taken_by = Some("`state.files`");
                }
            }
            for dir in &state.directories {
                if is_inside(&live, &self.spec_path(&dir.live)?) {
                    taken_by = Some("a folder of `state.directories`");
                }
            }
            for cache in &state.caches {
                if self.path(cache).is_ok_and(|cache| is_inside(&live, &cache)) {
                    taken_by = Some("a folder of `state.caches`");
                }
            }
            if let Some(taken_by) = taken_by {
                return Err(format!(
                    "Refused to touch {}: {taken_by} takes it too",
                    live.display()
                ));
            }
        }
        Ok(())
    }

    /// The candidate that exists, or the first one that resolves.
    ///
    /// Falling back to the first is what makes a file the launcher has not
    /// written yet land where it expects to find it, instead of failing.
    fn spec_path(&self, spec: &PathSpec) -> Result<PathBuf, PlatformError> {
        let mut fallback: Option<PathBuf> = None;
        let mut failure: Option<PlatformError> = None;
        for template in spec.candidates() {
            match self.path(template) {
                Ok(resolved) => {
                    if resolved.exists() {
                        return Ok(resolved);
                    }
                    if fallback.is_none() {
                        fallback = Some(resolved);
                    }
                }
                Err(error) => {
                    if failure.is_none() {
                        failure = Some(error);
                    }
                }
            }
        }
        fallback.ok_or_else(|| {
            failure.unwrap_or_else(|| PlatformError::other("No path candidate to resolve"))
        })
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn generate_account_id() -> String {
    Uuid::new_v4().simple().to_string()
}

/// True for an id [`generate_account_id`] could have made.
fn is_minted_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Holds what is compared then thrown away, beside the account folders: the
/// decrypted copy [`DescriptorService::captured_identity`] reads, or the one
/// [`DescriptorService::holds_uncopied_session`] takes. No account id can start
/// with a dot.
const IDENTITY_SCRATCH_DIR: &str = ".accshift-identity-tmp";

/// Whether the platform is tracked through the config while its launcher can
/// also say who is signed in: the live session may then belong to an account
/// nobody recorded.
fn reads_untracked_sessions(profile: &OsProfile) -> bool {
    profile.identity.current == CurrentSource::Config
        && !matches!(profile.identity.source, IdentitySource::Synthetic)
}

/// Whether nothing on the machine says whose session is live, so a capture may
/// be filed under the wrong account and the one it replaces is worth keeping.
fn keeps_previous(profile: &OsProfile) -> bool {
    matches!(profile.identity.source, IdentitySource::Synthetic)
}

/// Whether the id is read out of the session itself: a hook reads it there, and
/// so do the sources that name a session file.
fn session_names_itself(source: &IdentitySource) -> bool {
    matches!(source, IdentitySource::NativeHook { .. }) || source.session_file().is_some()
}

/// How long a launcher may take to open its session. One that starts with
/// Windows was seen to take 12 s, and one with no network never gets there.
const OPENING_LIMIT: Duration = Duration::from_secs(30);

/// What the user is told when nobody can say whose session is there.
fn unnamed_end(source: &IdentitySource) -> &'static str {
    if late_session(source).is_some() {
        return UNNAMED_YET;
    }
    let hook = match source {
        IdentitySource::NativeHook { name, .. } => hooks::hook(name),
        _ => None,
    };
    if hook.is_some_and(|hook| hook.sign_out_ends_copies()) {
        UNNAMED_AUTO_SIGN_IN
    } else if source.session_file().is_some() {
        UNNAMED_SIGN_IN
    } else {
        UNNAMED_SESSION
    }
}

/// The session of a launcher that names its account outside it, and late.
fn late_session(source: &IdentitySource) -> Option<&PathTemplate> {
    let IdentitySource::NativeHook { name, paths } = source else {
        return None;
    };
    paths.get(hooks::hook(name)?.late_session()?)
}

/// Whether an add clears what the id is read from, or no longer believes it:
/// one read after that comes from a new sign-in.
fn add_clears_identity(profile: &OsProfile) -> bool {
    let source = &profile.identity.source;
    match source.session_file() {
        Some(_) => profile.state.identity_items(source).any(|cleared| cleared),
        None => session_names_itself(source),
    }
}

/// How far back from an id a log line is searched for the word that says the
/// id belongs to an account, rather than being any other identifier on the line.
const NEAR_WORD_WINDOW: usize = 10;

/// True when any template in the profile asks for `${installDir}`.
///
/// Resolving it costs a config read and a walk of the install locations, so it
/// only happens for a descriptor that actually mentions it.
fn profile_uses_install_dir(profile: &OsProfile) -> bool {
    let mut placeholders: Vec<String> = profile
        .roots
        .files
        .iter()
        .chain(profile.detect.path_exists.iter())
        .chain(profile.state.caches.iter())
        .flat_map(|template| template.placeholders())
        .collect();
    for item in &profile.state.files {
        placeholders.extend(item.live.placeholders());
    }
    for item in &profile.state.json_members {
        placeholders.extend(item.live.placeholders());
    }
    for item in &profile.state.directories {
        placeholders.extend(item.live.placeholders());
    }
    for entry in &profile.identity.discovery {
        let Discovery::DirectoryEntries { path, .. } = entry;
        placeholders.extend(path.placeholders());
    }
    match &profile.identity.source {
        IdentitySource::LogTail { path, .. } => placeholders.extend(path.placeholders()),
        // Its file is one of the state files, read above.
        IdentitySource::JsonFile { .. } | IdentitySource::IniFile { .. } => {}
        IdentitySource::NativeHook { paths, .. } => {
            for path in paths.values() {
                placeholders.extend(path.placeholders());
            }
        }
        IdentitySource::Registry { .. } | IdentitySource::Synthetic => {}
    }
    for source in &profile.identity.name {
        // The others read what the state already names.
        if let NameSource::NativeHook { paths, .. } = source {
            placeholders.extend(paths.values().flat_map(PathTemplate::placeholders));
        }
    }
    for condition in profile
        .setup
        .trigger
        .iter()
        .chain(profile.setup.confirm.iter())
        .chain(profile.state.capture_when.iter())
    {
        collect_condition_placeholders(condition, &mut placeholders);
    }
    placeholders.iter().any(|name| name == INSTALL_DIR)
}

fn collect_condition_placeholders(condition: &Condition, out: &mut Vec<String>) {
    match condition {
        Condition::NewIdentity
        | Condition::IdentityPresent
        | Condition::SinceStart { .. }
        | Condition::CredentialPresent { .. } => {}
        Condition::AnyOf { conditions } => {
            for nested in conditions {
                collect_condition_placeholders(nested, out);
            }
        }
        Condition::PathNonEmpty { path, .. }
        | Condition::PathFresh { path, .. }
        | Condition::JsonValue { path, .. } => out.extend(path.placeholders()),
    }
}

/// A candidate may name the binary itself, the directory holding it, or a
/// directory one of the declared probes hangs off. Launchers shipping
/// per-architecture binaries need the last form and nothing else.
///
/// A candidate naming a file must name `fileName`: the preview and the
/// process checks go by that name, so any other binary would run unseen.
fn locate_binary(base: &Path, executable: &Executable) -> Option<PathBuf> {
    if base.is_file() {
        let named = base
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(&executable.file_name));
        return named.then(|| base.to_path_buf());
    }
    for probe in &executable.relative_probes {
        let candidate = base.join(probe).join(&executable.file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let candidate = base.join(&executable.file_name);
    candidate.is_file().then_some(candidate)
}

/// What stands around the process names when a launcher could not be closed.
const STILL_RUNNING: &str = " is still running and could not be closed (";
const STILL_RUNNING_END: &str = "). Close it, then try again.";

/// The launcher and the processes named by the error of an operation that
/// stopped because the launcher stayed open, `None` for any other error.
pub fn launcher_still_running(message: &str) -> Option<(&str, &str)> {
    message
        .strip_suffix(STILL_RUNNING_END)?
        .split_once(STILL_RUNNING)
}

/// Opens the error of a restore that went through and only left the launcher
/// closed.
const RESTORED_NOT_STARTED: &str = "The previous session is back, but its launcher did not start: ";

/// Whether the error of a restore only says that the launcher did not start.
/// The sessions are swapped: asking again would swap them back.
pub fn restored_without_launcher(message: &str) -> bool {
    message.starts_with(RESTORED_NOT_STARTED)
}

/// Opens the error of a switch that went through and only left the launcher
/// closed, as when the user refuses the prompt of one that runs as
/// administrator.
const SWITCHED_NOT_STARTED: &str = "The account is switched, but its launcher did not start: ";

/// [`restored_without_launcher`] for a switch, with why it did not start.
pub fn switched_without_launcher(message: &str) -> Option<&str> {
    message.strip_prefix(SWITCHED_NOT_STARTED)
}

/// What follows the launcher's name when its session belongs to nobody known.
const UNNAMED_SESSION: &str = ": could not tell which account is signed in, so its session cannot be kept. Sign out there, or sign back in if you already did, then try again.";

/// The launcher named by the error of an operation that stopped rather than
/// replace a session it could not name, `None` for any other error.
pub fn unnamed_session(message: &str) -> Option<&str> {
    message.strip_suffix(UNNAMED_SESSION)
}

/// The same, for a launcher whose sign-out ends the copies kept here: see
/// [`NativeHook::sign_out_ends_copies`](hooks::NativeHook).
const UNNAMED_AUTO_SIGN_IN: &str = ": could not tell which account is signed in, so its session cannot be kept. Sign in there again with \"Auto Sign In\" ticked, then try again.";

/// [`unnamed_session`], where the user is to sign in and never to sign out.
pub fn unnamed_auto_sign_in(message: &str) -> Option<&str> {
    message.strip_suffix(UNNAMED_AUTO_SIGN_IN)
}

/// The same, for a launcher known by the file that names its account, also when
/// it names one and the rest of its session is missing. Whether its sign-out
/// ends the copies kept here is not something that file says.
const UNNAMED_SIGN_IN: &str = ": could not find all of the session that is signed in, so it cannot be kept. If the launcher asks you to sign in, do so, then try again. Do not sign out there.";

/// [`unnamed_session`], where the user may have to sign in and is never to sign
/// out.
pub fn unnamed_sign_in(message: &str) -> Option<&str> {
    message.strip_suffix(UNNAMED_SIGN_IN)
}

/// The same, for a launcher that names its account at each start: see
/// [`NativeHook::late_session`](hooks::NativeHook).
const UNNAMED_YET: &str = ": could not tell yet which account is signed in, so its session cannot be kept. Wait until it has opened, then try again.";

/// [`unnamed_session`], where the user only has to wait.
pub fn unnamed_yet(message: &str) -> Option<&str> {
    message.strip_suffix(UNNAMED_YET)
}

/// What follows the name of a launcher that was replaced during an operation.
const LAUNCHER_REPLACED: &str =
    " is being updated, so its session was left as it was. Wait until it is done, then try again.";

/// The launcher named by the error of an operation that stopped because the
/// launcher was replaced meanwhile, `None` for any other error.
pub fn launcher_replaced(message: &str) -> Option<&str> {
    message.strip_suffix(LAUNCHER_REPLACED)
}

/// What follows the name of a launcher whose session folder stays read only.
const WRITE_REFUSED: &str = ": Windows must allow accshift once to write in the folder where this game keeps its session. The account was not changed. Try again, and accept when Windows asks.";

/// The launcher named by the error of an operation that stopped because Windows
/// did not let accshift write in its folder, `None` for any other error.
pub fn write_refused(message: &str) -> Option<&str> {
    message.strip_suffix(WRITE_REFUSED)
}

/// The same, for one that has not made that folder yet.
const NEVER_STARTED: &str = ": the folder of its session is not there yet. Nothing was changed. Start the game once, then try again.";

/// [`write_refused`], where the user is to start the launcher once.
pub fn never_started(message: &str) -> Option<&str> {
    message.strip_suffix(NEVER_STARTED)
}

/// The engine works on plain messages; the ones a caller can act on are typed.
fn typed_error(message: String) -> PlatformError {
    if launcher_still_running(&message).is_some() {
        PlatformError::new(PlatformErrorKind::ClientRunning, message)
    } else if write_refused(&message).is_some() || never_started(&message).is_some() {
        PlatformError::new(PlatformErrorKind::Io, message)
    } else {
        message.into()
    }
}

/// What a condition is allowed to know beyond the machine itself.
#[derive(Clone, Copy, Default)]
struct ConditionInput<'a> {
    /// The account the setup flow is watching for, once one shows up.
    new_identity: Option<&'a str>,
    /// When the setup flow started, absent outside one.
    started_at: Option<u64>,
}

/// An id with no name attached, which is every source but a native hook.
fn bare_identity(id: String) -> HookIdentity {
    HookIdentity {
        id,
        display_name: None,
    }
}

/// Where a decrypted file waits until every one of its siblings has landed.
fn staging_path(live: &Path) -> PathBuf {
    let mut name = live.file_name().unwrap_or_default().to_os_string();
    name.push(".accshift-restore-tmp");
    live.with_file_name(name)
}
// ---------------------------------------------------------------------------
// PlatformService
// ---------------------------------------------------------------------------

impl PlatformService for DescriptorService {
    fn get_accounts(&self, app: AppCtx) -> Result<Value, PlatformError> {
        let (accounts, _) = self.list_accounts(&app)?;
        serde_json::to_value(accounts).map_err(|e| PlatformError::other(e.to_string()))
    }

    fn get_startup_snapshot(&self, app: AppCtx) -> Result<Value, PlatformError> {
        let (accounts, current) = self.list_accounts(&app)?;
        let snapshot = DescriptorStartupSnapshot {
            accounts,
            current_account: current.unwrap_or_default(),
        };
        serde_json::to_value(snapshot).map_err(|e| PlatformError::other(e.to_string()))
    }

    fn get_current_account(&self, app: AppCtx) -> Result<String, PlatformError> {
        Ok(self.current_account_id(&app).unwrap_or_default())
    }

    fn switch_account(
        &self,
        app: AppCtx,
        account_id: &str,
        _params: Value,
    ) -> Result<(), PlatformError> {
        self.switch(&app, account_id).map_err(typed_error)
    }

    fn restore_previous_session(&self, app: AppCtx, account_id: &str) -> Result<(), PlatformError> {
        self.restore_previous(&app, account_id).map_err(typed_error)
    }

    fn forget_account(&self, app: AppCtx, account_id: &str) -> Result<(), PlatformError> {
        self.forget(&app, account_id).map_err(Into::into)
    }

    fn begin_setup(&self, app: AppCtx, _params: Value) -> Result<SetupStatus, PlatformError> {
        self.begin(&app).map_err(typed_error)
    }

    fn get_setup_status(&self, app: AppCtx, setup_id: &str) -> Result<SetupStatus, PlatformError> {
        self.setup_status(&app, setup_id).map_err(typed_error)
    }

    fn cancel_setup(&self, _app: AppCtx, setup_id: &str) -> Result<(), PlatformError> {
        self.jobs.cancel(setup_id).map_err(Into::into)
    }

    fn get_path(&self, app: AppCtx) -> Result<String, PlatformError> {
        let override_path = config_bridge::path_override(&app, &self.descriptor.id);
        // The path of a package is the one of today, whatever version was
        // chosen by hand.
        let packaged = self.profile().is_ok_and(|profile| {
            profile.executable.as_ref().is_some_and(|executable| {
                executable::package_of(executable, Path::new(&override_path)).is_some()
            })
        });
        if !override_path.is_empty() && !packaged {
            return Ok(override_path);
        }
        self.resolve_executable(&app)
            .map(|p| p.to_string_lossy().to_string())
            .map_err(Into::into)
    }

    fn set_path(&self, app: AppCtx, path: &str) -> Result<(), PlatformError> {
        config_bridge::set_path_override(&app, &self.descriptor.id, path).map_err(Into::into)
    }

    fn select_path(&self) -> Result<String, PlatformError> {
        let profile = self.profile()?;
        let executable = profile
            .executable
            .as_ref()
            .ok_or_else(|| PlatformError::other("Path management not supported"))?;
        crate::os::select_file(
            &format!("Select {} executable", self.descriptor.name),
            executable.picker_filter(cfg!(windows)),
        )
        .map_err(PlatformError::from)
    }

    fn is_installed(&self, app: AppCtx) -> bool {
        let Ok(profile) = self.profile() else {
            return false;
        };
        if profile.detect.executable_resolves {
            if let Ok(exe) = self.resolve_executable(&app) {
                if exe.exists() {
                    return true;
                }
            }
        }
        let resolver = self.base_resolver();
        profile
            .detect
            .path_exists
            .iter()
            .filter_map(|template| resolver.resolve(template).ok())
            .any(|path| path.exists())
    }

    fn set_account_label(
        &self,
        app: AppCtx,
        account_id: &str,
        label: &str,
    ) -> Result<(), PlatformError> {
        let account_id = self.validate_account_id(account_id)?;
        config_bridge::set_label(&app, &self.descriptor.id, &account_id, label).map_err(Into::into)
    }

    fn normalize_account_id(&self, account_id: &str) -> String {
        self.normalise_id(account_id)
    }

    fn supports_dry_run(&self) -> bool {
        true
    }

    fn dry_run(&self, app: AppCtx, account_id: &str) -> Result<Value, PlatformError> {
        let plan = self.plan_switch(&app, account_id)?;
        serde_json::to_value(plan).map_err(|e| PlatformError::other(e.to_string()))
    }
}

#[cfg(test)]
mod tests;
