//! The update state machine: the background check, the download, the
//! "restart to update" button and the installs nobody has to click for
//! (hidden in the tray, on quit).
//!
//! No async: each blocking half (check, download, install, relaunch) is an
//! [`UpdateCommand`] the shell runs on a [`crate::jobs::Jobs`] thread
//! ([`run_command`] does it with the real updater), then hands the result
//! back to the matching `on_*` method. Every method answers its outputs in
//! order: telemetry, toasts, log lines and the next command.

use super::update_marker;
use super::updater::error::NEEDS_PROMPT;
use super::updater::{ApplyMode, InstallerHost, Update, Updater};
use crate::text::Text;
use std::time::Duration;

/// How long after a failed check or download the next one runs: the
/// first retries, then the last delay over and over.
pub const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(2 * 60 * 60),
];
/// How long after an "up to date" the next check runs.
pub const RECHECK_AFTER_UP_TO_DATE: Duration = Duration::from_secs(6 * 60 * 60);

/// `UpdateState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Downloading,
    Ready,
    Applying,
}

/// `UpdateCheckErrorCode`, plus the three codes of the later stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateErrorCode {
    TargetMissing,
    ManifestInvalid,
    CheckFailed,
    DownloadFailed,
    InstallFailed,
    RelaunchFailed,
}

impl UpdateErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TargetMissing => "update_target_missing",
            Self::ManifestInvalid => "update_manifest_invalid",
            Self::CheckFailed => "check_failed",
            Self::DownloadFailed => "download_failed",
            Self::InstallFailed => "install_failed",
            Self::RelaunchFailed => "relaunch_failed",
        }
    }
}

/// `TARGET_MISSING_RE`.
const TARGET_MISSING: &str = "found in the response `platforms` object";

/// `MANIFEST_INVALID_PATTERNS`, all case-insensitive, lowercased here. The
/// last regex, `/while parsing (major|minor|patch) version number/i`, is its
/// three spellings.
const MANIFEST_INVALID: [&str; 10] = [
    "could not fetch a valid release json",
    "could not be decoded",
    "invalid updater binary format",
    "missing field",
    "expected value at line",
    "invalid type:",
    "trailing characters at line",
    "while parsing major version number",
    "while parsing minor version number",
    "while parsing patch version number",
];

/// Sorts a failed check by its `Display` text. `None`: no error text.
pub fn classify_update_check_error(error: Option<&str>) -> UpdateErrorCode {
    let text = error.unwrap_or("undefined");
    if text.contains(TARGET_MISSING) {
        return UpdateErrorCode::TargetMissing;
    }
    let lower = text.to_lowercase();
    if MANIFEST_INVALID
        .iter()
        .any(|pattern| lower.contains(pattern))
    {
        return UpdateErrorCode::ManifestInvalid;
    }
    UpdateErrorCode::CheckFailed
}

/// The update telemetry stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateStage {
    Available,
    Downloaded,
    Applied,
    Failed,
}

impl UpdateStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Downloaded => "downloaded",
            Self::Applied => "applied",
            Self::Failed => "failed",
        }
    }
}

/// A pending update as the state machine needs it: its version.
pub trait PendingUpdate: Clone {
    fn version(&self) -> String;
}

impl PendingUpdate for Update {
    fn version(&self) -> String {
        self.version.clone()
    }
}

/// The blocking work the shell runs next.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateCommand<P> {
    /// `check()`; answer with [`AppUpdater::on_check_result`].
    Check,
    /// `update.download()`; answer with [`AppUpdater::on_download_result`].
    Download(P),
    /// Flush the stores and settings, then install; answer with
    /// [`AppUpdater::on_install_result`].
    /// On Windows a real install exits the process here.
    Install {
        update: P,
        bytes: Vec<u8>,
        mode: ApplyMode,
    },
    /// `relaunch()`, back in the tray when `hidden`; answer only on
    /// failure, with [`AppUpdater::on_relaunch_failed`].
    Relaunch { hidden: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Error,
}

/// What the flow asks of the shell, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateOutput<P> {
    /// An update telemetry event.
    Track {
        stage: UpdateStage,
        target_version: Option<String>,
        error_code: Option<UpdateErrorCode>,
    },
    Toast(Text),
    /// `console.info` or `console.error` with the error text.
    Log {
        level: LogLevel,
        message: String,
    },
    Run(UpdateCommand<P>),
}

/// What the last check ended on, for the settings' update row. A new
/// check clears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// The check found no newer version.
    UpToDate,
    /// The check or the download failed, with the error text.
    Failed(String),
    /// The update is installed but the relaunch failed: only a restart by
    /// hand finishes it.
    RestartNeeded,
}

/// The update flow state.
#[derive(Debug, Clone)]
pub struct AppUpdater<P> {
    state: UpdateState,
    version: String,
    pending: Option<P>,
    bytes: Option<Vec<u8>>,
    /// `import.meta.env.DEV`: the flow never runs in a dev build.
    dev: bool,
    outcome: Option<CheckOutcome>,
    /// Failed checks and downloads in a row, for [`RETRY_DELAYS`].
    failures: usize,
    /// When the next background check runs, from the last result; handed
    /// to the shell once by [`Self::take_next_check`].
    next_check: Option<Duration>,
    /// The error codes already tracked this launch: a flaky network
    /// reports each once.
    reported: Vec<UpdateErrorCode>,
    /// The version whose `available` was already tracked this launch.
    announced: Option<String>,
    /// How the install in flight was asked for.
    mode: ApplyMode,
    /// An install without a click failed or would need a password: the
    /// update waits for the title bar button until the next launch.
    unattended_off: bool,
}

impl<P: PendingUpdate> AppUpdater<P> {
    /// `dev`: true skips every check, as `import.meta.env.DEV` did. The
    /// egui shell passes `cfg!(debug_assertions)`.
    pub fn new(dev: bool) -> Self {
        Self {
            state: UpdateState::Idle,
            version: String::new(),
            pending: None,
            bytes: None,
            dev,
            outcome: None,
            failures: 0,
            next_check: None,
            reported: Vec::new(),
            announced: None,
            mode: ApplyMode::Restart,
            unattended_off: false,
        }
    }

    /// False in a dev build, and in the mock and scene runs: no check ever
    /// runs.
    pub fn enabled(&self) -> bool {
        !self.dev
    }

    /// What the last finished check ended on; `None` before the first one
    /// and while one runs.
    pub fn outcome(&self) -> Option<&CheckOutcome> {
        self.outcome.as_ref()
    }

    /// True when [`Self::check_now`] would start a check: an enabled flow
    /// at rest, without an installed update waiting for a restart.
    pub fn can_check(&self) -> bool {
        self.enabled()
            && self.state == UpdateState::Idle
            && self.outcome != Some(CheckOutcome::RestartNeeded)
    }

    /// The settings' "Check for updates": a check now, even after the
    /// background one ran, and the retry delays start over. Nothing while a
    /// check, a download or an install runs, once an update is ready, or in
    /// a dev build.
    pub fn check_now(&mut self) -> Vec<UpdateOutput<P>> {
        if !self.can_check() {
            return Vec::new();
        }
        self.failures = 0;
        self.start()
    }

    /// How long from now the next background check should run, set by the
    /// last check or download result and handed over once: a retry after a
    /// failure ([`RETRY_DELAYS`]), a new check after "up to date"
    /// ([`RECHECK_AFTER_UP_TO_DATE`]). `None` while an update is found,
    /// ready or installing.
    pub fn take_next_check(&mut self) -> Option<Duration> {
        self.next_check.take()
    }

    pub fn state(&self) -> UpdateState {
        self.state
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// The titlebar button text, only while ready or applying.
    pub fn cta_label(&self) -> Option<Text> {
        match self.state {
            UpdateState::Ready => Some(Text::key("update.ctaAvailable")),
            UpdateState::Applying => Some(Text::key("update.ctaInstalling")),
            _ => None,
        }
    }

    /// The titlebar button tooltip.
    pub fn cta_title(&self) -> Text {
        if self.version.is_empty() {
            Text::key("update.restartToApply")
        } else {
            Text::with(
                "update.restartToApplyVersion",
                [("version", self.version.clone())],
            )
        }
    }

    /// True while the titlebar button cannot be pressed.
    pub fn cta_disabled(&self) -> bool {
        self.state == UpdateState::Applying
    }

    /// Starts the background flow, up to the check. The shell calls it
    /// [`super::UPDATE_CHECK_DELAY`] after the window opens, then when
    /// [`Self::take_next_check`] says. Nothing unless [`Self::can_check`].
    pub fn start(&mut self) -> Vec<UpdateOutput<P>> {
        if !self.can_check() {
            return Vec::new();
        }
        self.next_check = None;
        self.state = UpdateState::Checking;
        self.outcome = None;
        vec![UpdateOutput::Run(UpdateCommand::Check)]
    }

    /// The `check()` result, the error as its `Display` text.
    pub fn on_check_result(&mut self, result: Result<Option<P>, String>) -> Vec<UpdateOutput<P>> {
        match result {
            Ok(None) => {
                self.state = UpdateState::Idle;
                self.outcome = Some(CheckOutcome::UpToDate);
                self.failures = 0;
                self.next_check = Some(RECHECK_AFTER_UP_TO_DATE);
                Vec::new()
            }
            Ok(Some(update)) => {
                self.version = update.version();
                self.pending = Some(update.clone());
                self.state = UpdateState::Downloading;
                let mut outputs = Vec::new();
                // A retried download finds the same release again.
                if self.announced.as_deref() != Some(self.version.as_str()) {
                    self.announced = Some(self.version.clone());
                    outputs.push(UpdateOutput::Track {
                        stage: UpdateStage::Available,
                        target_version: Some(self.version.clone()),
                        error_code: None,
                    });
                }
                outputs.push(UpdateOutput::Run(UpdateCommand::Download(update)));
                outputs
            }
            Err(error) => {
                let code = classify_update_check_error(Some(&error));
                self.flow_failed(code, error)
            }
        }
    }

    /// The `update.download()` result.
    pub fn on_download_result(&mut self, result: Result<Vec<u8>, String>) -> Vec<UpdateOutput<P>> {
        match result {
            Ok(bytes) => {
                self.bytes = Some(bytes);
                self.state = UpdateState::Ready;
                self.failures = 0;
                let toast = if self.version.is_empty() {
                    Text::key("update.readyToast")
                } else {
                    Text::with(
                        "update.readyToastVersion",
                        [("version", self.version.clone())],
                    )
                };
                vec![
                    UpdateOutput::Track {
                        stage: UpdateStage::Downloaded,
                        target_version: Some(self.version.clone()),
                        error_code: None,
                    },
                    UpdateOutput::Toast(toast),
                ]
            }
            Err(error) => self.flow_failed(UpdateErrorCode::DownloadFailed, error),
        }
    }

    /// A failed check or download: logged each time, tracked once per code,
    /// retried after the next of [`RETRY_DELAYS`].
    fn flow_failed(&mut self, code: UpdateErrorCode, error: String) -> Vec<UpdateOutput<P>> {
        let log = if code == UpdateErrorCode::TargetMissing {
            UpdateOutput::Log {
                level: LogLevel::Info,
                message: format!("Updater: this platform is not in the release manifest: {error}"),
            }
        } else {
            UpdateOutput::Log {
                level: LogLevel::Error,
                message: format!("Updater check/download failed: {error}"),
            }
        };
        let mut outputs = vec![log];
        if !self.reported.contains(&code) {
            self.reported.push(code);
            outputs.push(UpdateOutput::Track {
                stage: UpdateStage::Failed,
                target_version: self.version_or_undefined(),
                error_code: Some(code),
            });
        }
        self.reset();
        self.outcome = Some(CheckOutcome::Failed(error));
        let last = RETRY_DELAYS.len() - 1;
        self.next_check = Some(RETRY_DELAYS[self.failures.min(last)]);
        self.failures += 1;
        outputs
    }

    fn version_or_undefined(&self) -> Option<String> {
        (!self.version.is_empty()).then(|| self.version.clone())
    }

    fn reset(&mut self) {
        self.pending = None;
        self.bytes = None;
        self.version.clear();
        self.state = UpdateState::Idle;
    }

    /// Applies the downloaded update, up to the install: only from `Ready`.
    pub fn apply(&mut self) -> Vec<UpdateOutput<P>> {
        self.apply_as(ApplyMode::Restart)
    }

    /// True when the downloaded update may install without a click: ready,
    /// and no install of it failed, in this launch or right before it.
    pub fn can_apply_unattended(&self) -> bool {
        self.state == UpdateState::Ready
            && !self.unattended_off
            && super::update_marker::failed_target() != Some(self.version.as_str())
    }

    /// [`Self::apply`] for an app hidden in the tray: nothing is shown and
    /// the app comes back hidden. Nothing unless
    /// [`Self::can_apply_unattended`].
    pub fn apply_hidden(&mut self) -> Vec<UpdateOutput<P>> {
        if !self.can_apply_unattended() {
            return Vec::new();
        }
        self.apply_as(ApplyMode::Hidden)
    }

    /// The downloaded update and its bytes, for the install the shell runs
    /// itself while it quits ([`install_on_quit`]). `None` unless
    /// [`Self::can_apply_unattended`].
    pub fn take_for_quit(&mut self) -> Option<(P, Vec<u8>)> {
        if !self.can_apply_unattended() {
            return None;
        }
        let update = self.pending.take()?;
        self.state = UpdateState::Applying;
        self.mode = ApplyMode::OnQuit;
        Some((update, self.bytes.take().unwrap_or_default()))
    }

    fn apply_as(&mut self, mode: ApplyMode) -> Vec<UpdateOutput<P>> {
        if self.state != UpdateState::Ready {
            return Vec::new();
        }
        let Some(update) = self.pending.clone() else {
            return Vec::new();
        };
        self.state = UpdateState::Applying;
        self.mode = mode;
        let bytes = self.bytes.clone().unwrap_or_default();
        vec![UpdateOutput::Run(UpdateCommand::Install {
            update,
            bytes,
            mode,
        })]
    }

    /// The result of the flush and the install. Success relaunches; the
    /// next launch tracks `applied` or the failure from the install marker
    /// ([`super::update_marker`]), once it knows which version runs.
    pub fn on_install_result(&mut self, result: Result<(), String>) -> Vec<UpdateOutput<P>> {
        match result {
            Ok(()) => vec![UpdateOutput::Run(UpdateCommand::Relaunch {
                hidden: self.mode == ApplyMode::Hidden,
            })],
            Err(error) if self.mode == ApplyMode::Hidden => self.hidden_apply_failed(error),
            Err(error) => self.apply_failed(UpdateErrorCode::InstallFailed, error),
        }
    }

    /// An install nobody asked for failed: no toast, no new download. The
    /// update stays ready for the title bar button, and no other install
    /// starts by itself this launch. One that only needs a password is not
    /// a failure.
    fn hidden_apply_failed(&mut self, error: String) -> Vec<UpdateOutput<P>> {
        self.state = UpdateState::Ready;
        self.mode = ApplyMode::Restart;
        self.unattended_off = true;
        if error == NEEDS_PROMPT {
            return Vec::new();
        }
        vec![
            UpdateOutput::Log {
                level: LogLevel::Error,
                message: format!("Failed to install the update in the background: {error}"),
            },
            UpdateOutput::Track {
                stage: UpdateStage::Failed,
                target_version: self.version_or_undefined(),
                error_code: Some(UpdateErrorCode::InstallFailed),
            },
        ]
    }

    /// A `relaunch()` that came back with an error: no new process started
    /// and this one stays open. The update is already on disk, so the user
    /// restarts by hand; checking again would only download it once more.
    pub fn on_relaunch_failed(&mut self, error: String) -> Vec<UpdateOutput<P>> {
        let outputs = vec![
            UpdateOutput::Log {
                level: LogLevel::Error,
                message: format!("Failed to restart for update: {error}"),
            },
            UpdateOutput::Track {
                stage: UpdateStage::Failed,
                target_version: self.version_or_undefined(),
                error_code: Some(UpdateErrorCode::RelaunchFailed),
            },
            UpdateOutput::Toast(Text::key("update.restartManually")),
        ];
        self.reset();
        self.outcome = Some(CheckOutcome::RestartNeeded);
        outputs
    }

    /// A failed apply: track, reset, toast, check again.
    fn apply_failed(&mut self, code: UpdateErrorCode, error: String) -> Vec<UpdateOutput<P>> {
        let mut outputs = vec![
            UpdateOutput::Log {
                level: LogLevel::Error,
                message: format!("Failed to restart for update: {error}"),
            },
            UpdateOutput::Track {
                stage: UpdateStage::Failed,
                target_version: self.version_or_undefined(),
                error_code: Some(code),
            },
        ];
        self.reset();
        outputs.push(UpdateOutput::Toast(Text::key("update.restartFailed")));
        outputs.extend(self.start());
        outputs
    }
}

/// What [`run_command`] hands back, for the matching `on_*` method.
#[derive(Debug)]
pub enum CommandResult {
    /// Boxed: an [`Update`] is far larger than the other variants.
    Checked(Box<Result<Option<Update>, String>>),
    Downloaded(Result<Vec<u8>, String>),
    Installed(Result<(), String>),
    /// Only seen when the relaunch failed: a successful one never returns.
    RelaunchFailed(String),
}

/// The side effects around an install: the flush before it and the
/// relaunch after it.
pub trait ApplyHost: InstallerHost {
    /// The flush before an install: the settings, then the pending store
    /// saves; the first error wins.
    fn before_relaunch(&self) -> Result<(), String>;
    /// `relaunch()`, back in the tray when `hidden`; the real one does not
    /// return.
    fn relaunch(&self, hidden: bool) -> Result<(), String>;
    /// Where the install writes its [`super::update_marker`] for the next
    /// launch. `None`: no marker (tests, runs that never install).
    fn install_marker(&self) -> Option<std::path::PathBuf> {
        None
    }
}

/// Runs one command with the real updater. Blocking: call it on a job
/// thread.
pub fn run_command(
    updater: &Updater,
    command: UpdateCommand<Update>,
    host: &dyn ApplyHost,
) -> Option<CommandResult> {
    match command {
        UpdateCommand::Check => Some(CommandResult::Checked(Box::new(
            updater.check().map_err(|e| e.to_string()),
        ))),
        UpdateCommand::Download(update) => Some(CommandResult::Downloaded(
            update.download().map_err(|e| e.to_string()),
        )),
        UpdateCommand::Install {
            update,
            bytes,
            mode,
        } => {
            let marker = host.install_marker();
            let result = host.before_relaunch().and_then(|()| {
                // Best effort: without it the next launch reports nothing.
                if let Some(path) = &marker {
                    let _ = update_marker::write(path, &update.current_version, &update.version);
                }
                update
                    .install_as(mode, &bytes, host)
                    .map_err(|e| e.to_string())
            });
            // Reported now by `on_install_result`, not by the next launch.
            if let (Err(_), Some(path)) = (&result, &marker) {
                update_marker::clear(path);
            }
            Some(CommandResult::Installed(result))
        }
        UpdateCommand::Relaunch { hidden } => host
            .relaunch(hidden)
            .err()
            .map(CommandResult::RelaunchFailed),
    }
}

/// Installs `update` while the app quits: silent, no relaunch, the caller
/// already flushed its state. The marker stays after a failure, so the next
/// launch reports it: this process is past its telemetry. An install that
/// only needs a password leaves nothing and waits for the next launch's
/// button.
pub fn install_on_quit(
    update: &Update,
    bytes: &[u8],
    host: &dyn InstallerHost,
    marker: Option<&std::path::Path>,
) -> Result<(), String> {
    if let Some(path) = marker {
        let _ = update_marker::write(path, &update.current_version, &update.version);
    }
    let result = update
        .install_as(ApplyMode::OnQuit, bytes, host)
        .map_err(|e| e.to_string());
    if let (Err(error), Some(path)) = (&result, marker) {
        if error == NEEDS_PROMPT {
            update_marker::clear(path);
        }
    }
    result
}
