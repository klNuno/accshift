//! The updater flow of `accshift-app` wired into the app. The check starts
//! [`UPDATE_CHECK_DELAY`] after start, then again when the flow says (a
//! retry after a failure, a new check every few hours); a downloaded update
//! puts "restart to update" in the title bar and the command palette, and a
//! click installs it.
//!
//! Each blocking half (check, download, install, relaunch) runs on a thread
//! of its own: a download must not hold one of the two job workers. Mock and
//! scene runs never start the flow; neither does a debug build. The
//! settings' about card checks by hand ([`AppModel::check_updates`]) and
//! reads [`Updates::status`] each frame.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::lifecycle::boot::{track_update, truncate_log};
use accshift_app::lifecycle::update_flow::{
    self, AppUpdater, ApplyHost, CheckOutcome, CommandResult, LogLevel, UpdateCommand,
    UpdateOutput, UpdateState,
};
use accshift_app::lifecycle::updater::{
    InstallerHost, SystemInstaller, Update, Updater, UpdaterConfig,
};
use accshift_app::lifecycle::{process, UPDATE_CHECK_DELAY};
use accshift_app::real::LOCK_TIMEOUT;
use accshift_app::text::Text;
use accshift_core::lock::{acquire_exclusive, LockError, LockGuard};
use accshift_core::AppContext;
use egui::Context;

use super::settings_panel::UpdateStatus;
use super::AppModel;

/// A task the install thread needs run on the UI thread.
type MainTask = Box<dyn FnOnce() + Send>;

pub(super) struct Updates {
    flow: AppUpdater<Update>,
    /// `UpdaterBuilder::build`; its error is what `check()` rejects with.
    updater: Result<Arc<Updater>, String>,
    /// When the next background check is due.
    due: Option<Instant>,
    /// A normal run: the flow's next check is scheduled. Mock and scene
    /// runs never check by themselves.
    background: bool,
    /// Where an install leaves its marker for the next launch
    /// (`update_marker`); `None` in mock and scene runs.
    marker: Option<PathBuf>,
    /// The command in flight. `None` from a relaunch that went through
    /// (the process is gone by then) or a command that needs no answer.
    running: Option<Receiver<Option<CommandResult>>>,
    /// [`InstallerHost::run_on_main_thread`] tasks, run by `tick_updates`.
    main_tasks: (Sender<MainTask>, Receiver<MainTask>),
    /// A normal run: [`Self::relaunch`] starts accshift again. Mock and
    /// scene runs only count the request.
    relaunches: bool,
    /// The relaunches asked for in a run that does not relaunch, for the
    /// tests.
    #[cfg(test)]
    relaunch_requests: usize,
}

impl Updates {
    /// Mock and scene runs: the flow never starts.
    pub(super) fn off() -> Self {
        Self {
            flow: AppUpdater::new(true),
            updater: Err(String::new()),
            due: None,
            background: false,
            marker: None,
            running: None,
            main_tasks: mpsc::channel(),
            relaunches: false,
            #[cfg(test)]
            relaunch_requests: 0,
        }
    }

    /// A normal run, mounted at `now`; an install leaves its marker at
    /// `marker`.
    pub(super) fn real(now: Instant, marker: Option<PathBuf>) -> Self {
        Self {
            flow: AppUpdater::new(cfg!(debug_assertions)),
            updater: Updater::new(UpdaterConfig::accshift())
                .map(Arc::new)
                .map_err(|error| error.to_string()),
            due: Some(now + UPDATE_CHECK_DELAY),
            background: true,
            marker,
            running: None,
            main_tasks: mpsc::channel(),
            relaunches: true,
            #[cfg(test)]
            relaunch_requests: 0,
        }
    }

    /// Starts accshift again and exits, as the update relaunch does, the
    /// window hidden first. Returns only when no new process started; the
    /// app then stays open as the single instance. The caller flushed what
    /// had to be written. A mock or scene run stays; a test counts the
    /// request.
    pub(super) fn relaunch(&mut self, ctx: &Context) -> Result<(), String> {
        if !self.relaunches {
            #[cfg(test)]
            {
                self.relaunch_requests += 1;
            }
            return Ok(());
        }
        let args: Vec<_> = std::env::args_os().collect();
        process::restart(
            &process::SystemProcess,
            process::current_binary(),
            &process::relaunch_args(&args),
            process::release_instance,
            process::restore_instance,
            || ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false)),
        )
        .map_err(|error| error.to_string())
    }

    /// A scene run with the flow put in `state` (`idle`, `checking`,
    /// `up-to-date`, `failed`, `ready`) to show the about card. The updater
    /// stays off: a click on the card fails its check, nothing is fetched
    /// or installed.
    #[cfg(any(test, feature = "harness"))]
    pub(super) fn scene(state: &str) -> Result<Self, String> {
        let mut updates = Self::off();
        updates.flow = AppUpdater::new(false);
        updates.updater = Err("this scene has no updater".into());
        let flow = &mut updates.flow;
        match state {
            "idle" => {}
            "checking" => {
                flow.check_now();
            }
            "up-to-date" => {
                flow.check_now();
                flow.on_check_result(Ok(None));
            }
            "failed" => {
                flow.check_now();
                flow.on_check_result(Err("error sending request for url".into()));
            }
            "ready" => {
                flow.check_now();
                flow.on_check_result(Ok(Some(stand_in_update())));
                flow.on_download_result(Ok(Vec::new()));
            }
            other => return Err(format!("unknown update state {other:?}")),
        }
        Ok(updates)
    }

    /// Where the flow stands, for the settings' about card.
    pub(super) fn status(&self) -> UpdateStatus {
        if !self.flow.enabled() {
            return UpdateStatus::Unavailable;
        }
        let version = || self.flow.version().to_string();
        match self.flow.state() {
            UpdateState::Checking => UpdateStatus::Checking,
            UpdateState::Downloading => UpdateStatus::Downloading(version()),
            UpdateState::Ready => UpdateStatus::Ready(version()),
            UpdateState::Applying => UpdateStatus::Installing,
            UpdateState::Idle => match self.flow.outcome() {
                None => UpdateStatus::Idle,
                Some(CheckOutcome::UpToDate) => UpdateStatus::UpToDate,
                Some(CheckOutcome::Failed(error)) => UpdateStatus::Failed(error.clone()),
                Some(CheckOutcome::RestartNeeded) => UpdateStatus::RestartNeeded,
            },
        }
    }

    /// The relaunches a run that does not relaunch was asked for.
    #[cfg(test)]
    pub(super) fn relaunch_requests(&self) -> usize {
        self.relaunch_requests
    }

    /// The title bar button: its label, its tooltip, and whether it is
    /// disabled.
    pub(super) fn cta(&self) -> Option<(Text, Text, bool)> {
        self.flow
            .cta_label()
            .map(|label| (label, self.flow.cta_title(), self.flow.cta_disabled()))
    }
}

/// The update a scene or a test puts in place: 2.0.0 over 1.0.5, nothing
/// to download from.
#[cfg(any(test, feature = "harness"))]
fn stand_in_update() -> Update {
    use accshift_app::lifecycle::updater::InstallContext;
    Update {
        body: None,
        current_version: "1.0.5".into(),
        version: "2.0.0".into(),
        date: None,
        target: "windows-x86_64".into(),
        download_url: "https://example.invalid/update"
            .parse()
            .expect("a valid URL"),
        signature: String::new(),
        raw_json: serde_json::Value::Null,
        install: InstallContext {
            app_name: "accshift".into(),
            relaunch_args: Vec::new(),
            bundle_type: None,
            executable_path: None,
            pubkey: String::new(),
            timeout: None,
        },
    }
}

/// The real install and relaunch, on the updater's thread.
struct Apply {
    installer: SystemInstaller,
    main_tasks: Sender<MainTask>,
    wake: Context,
    marker: Option<PathBuf>,
}

/// The operation lock, held until the Windows installer has started and the
/// app exits. The installer ends every `accshift-gui.exe`, which is also what
/// runs a CLI command: the install waits for a running switch, and
/// `accshift_core::lock::install_under_way` keeps the next ones out once the
/// app is gone. The session watch that follows a CLI switch holds no lock: an
/// install may cut it.
pub(super) fn hold_operations(
    ctx: &dyn AppContext,
    timeout: Duration,
) -> Result<Option<LockGuard>, String> {
    match acquire_exclusive(ctx, timeout) {
        Ok(guard) => Ok(Some(guard)),
        // A lock file that cannot be opened must not block every update.
        Err(LockError::Io(_)) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

impl Apply {
    fn new(ctx: &Context, main_tasks: Sender<MainTask>, marker: Option<PathBuf>) -> Self {
        let hide = ctx.clone();
        Self {
            installer: SystemInstaller {
                before_exit: Box::new(move || {
                    hide.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }),
            },
            main_tasks,
            wake: ctx.clone(),
            marker,
        }
    }
}

impl InstallerHost for Apply {
    fn before_exit(&self) {
        self.installer.before_exit();
    }

    fn shell_execute(&self, file: &OsStr, parameters: &OsStr) -> std::io::Result<()> {
        self.installer.shell_execute(file, parameters)
    }

    fn exit(&self, code: i32) {
        self.installer.exit(code);
    }

    /// The macOS admin prompt must not run on this thread: post it to the
    /// UI thread and wake it.
    fn run_on_main_thread(&self, task: MainTask) -> Result<(), String> {
        self.main_tasks
            .send(task)
            .map_err(|_| "the UI thread is gone".to_string())?;
        self.wake.request_repaint();
        Ok(())
    }
}

impl ApplyHost for Apply {
    /// Already done on the UI thread, which owns the stores, before the
    /// install was handed over ([`AppModel::run_update_command`]).
    fn before_relaunch(&self) -> Result<(), String> {
        Ok(())
    }

    /// `relaunch()`: start the startup binary again, then exit. Returns
    /// only when no new process started, and the app stays open.
    fn relaunch(&self) -> Result<(), String> {
        let args: Vec<_> = std::env::args_os().collect();
        process::restart(
            &process::SystemProcess,
            process::current_binary(),
            &process::relaunch_args(&args),
            process::release_instance,
            process::restore_instance,
            || self.installer.before_exit(),
        )
        .map_err(|error| error.to_string())
    }

    fn install_marker(&self) -> Option<PathBuf> {
        self.marker.clone()
    }
}

/// Logs an updater error under `frontend.console.error`: the text before
/// the first `": "` is the message, the rest goes in the details as an
/// object of indices.
fn console_error(backend: &dyn accshift_app::backend::Backend, line: &str) {
    let (message, details) = match line.split_once(": ") {
        Some((head, error)) => (
            format!("{head}:"),
            Some(serde_json::json!({ "0": error }).to_string()),
        ),
        None => (line.to_string(), None),
    };
    let (message, details) = truncate_log(&message, details.as_deref());
    let _ = backend.log_app_event(
        "error",
        "frontend.console.error",
        &message,
        details.as_deref(),
    );
}

impl AppModel {
    /// The background check timer, then whatever the running command
    /// answered.
    pub(super) fn tick_updates(&mut self, ctx: &Context) {
        while let Ok(task) = self.updates.main_tasks.1.try_recv() {
            task();
        }
        if let Some(rx) = &self.updates.running {
            match rx.try_recv() {
                Ok(result) => {
                    self.updates.running = None;
                    if let Some(result) = result {
                        let flow = &mut self.updates.flow;
                        let outputs = match result {
                            CommandResult::Checked(result) => flow.on_check_result(*result),
                            CommandResult::Downloaded(result) => flow.on_download_result(result),
                            CommandResult::Installed(result) => flow.on_install_result(result),
                            CommandResult::RelaunchFailed(error) => flow.on_relaunch_failed(error),
                        };
                        self.apply_update_outputs(ctx, outputs);
                    }
                }
                Err(TryRecvError::Empty) => {}
                // The thread panicked: nothing will answer.
                Err(TryRecvError::Disconnected) => self.updates.running = None,
            }
        }
        if let Some(due) = self.updates.due {
            let now = Instant::now();
            if now >= due {
                self.updates.due = None;
                let outputs = self.updates.flow.start();
                self.apply_update_outputs(ctx, outputs);
            } else {
                ctx.request_repaint_after(due - now);
            }
        }
        if let Some(panel) = self.settings_panel.as_mut() {
            panel.update = self.updates.status();
        }
    }

    /// The about card's "Check for updates": a check now, unless the
    /// updater is off, a check, download or install runs, or an update is
    /// ready (its restart is the title bar's).
    pub(super) fn check_updates(&mut self, ctx: &Context) {
        if self.updates.running.is_some() {
            return;
        }
        // The background check would only repeat this one.
        self.updates.due = None;
        let outputs = self.updates.flow.check_now();
        self.apply_update_outputs(ctx, outputs);
        if let Some(panel) = self.settings_panel.as_mut() {
            panel.update = self.updates.status();
        }
    }

    /// Whether an account, menu or persona switch runs: a relaunch would cut
    /// it mid-step.
    pub(super) fn update_waits(&self) -> bool {
        self.menu_switch.is_some()
            || self.booted.as_ref().is_some_and(|b| {
                b.accounts.loading.loader.switching_account_id().is_some() || b.personas.switching()
            })
    }

    /// Installs the update: never while a switch runs
    /// ([`Self::update_waits`]). Never while a backup holds the
    /// writes either: the install's flush settles the backup as on close,
    /// and the app may stay open when the install fails.
    pub(super) fn apply_update(&mut self, ctx: &Context) {
        if self.update_waits() {
            return;
        }
        if self.backup.holds_writes() {
            self.toasts.push(
                Toast::new(Text::key("settings.backupHoldsWrites"), ToastKind::Error),
                Instant::now(),
            );
            ctx.request_repaint();
            return;
        }
        self.end_undo_offer();
        if self.after_forgets(|app, ctx| app.apply_update(ctx)) {
            return;
        }
        let outputs = self.updates.flow.apply();
        self.apply_update_outputs(ctx, outputs);
    }

    fn apply_update_outputs(&mut self, ctx: &Context, outputs: Vec<UpdateOutput<Update>>) {
        for output in outputs {
            match output {
                UpdateOutput::Track {
                    stage,
                    target_version,
                    error_code,
                } => track_update(
                    &*self.backend,
                    stage.as_str(),
                    target_version.as_deref(),
                    error_code.map(|code| code.as_str()),
                ),
                UpdateOutput::Toast(text) => {
                    self.toasts
                        .push(Toast::new(text, ToastKind::Default), Instant::now());
                }
                // Only errors reach the log.
                UpdateOutput::Log { level, message } => {
                    if level == LogLevel::Error {
                        console_error(&*self.backend, &message);
                    }
                }
                UpdateOutput::Run(command) => self.run_update_command(ctx, command),
            }
        }
        // `tick_updates` wakes for it with `request_repaint_after`.
        if let Some(delay) = self.updates.flow.take_next_check() {
            if self.updates.background {
                self.updates.due = Some(Instant::now() + delay);
            }
        }
        ctx.request_repaint();
    }

    /// Hands `command` to a thread. An install first flushes the app state
    /// here: its error fails the install.
    fn run_update_command(&mut self, ctx: &Context, command: UpdateCommand<Update>) {
        if matches!(command, UpdateCommand::Install { .. }) {
            if let Err(error) = self.flush_app_state() {
                let outputs = self.updates.flow.on_install_result(Err(error));
                self.apply_update_outputs(ctx, outputs);
                return;
            }
        }
        let updater = match &self.updates.updater {
            Ok(updater) => Arc::clone(updater),
            Err(error) => {
                let outputs = self.updates.flow.on_check_result(Err(error.clone()));
                self.apply_update_outputs(ctx, outputs);
                return;
            }
        };
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        let host = Apply::new(
            ctx,
            self.updates.main_tasks.0.clone(),
            self.updates.marker.clone(),
        );
        // Elsewhere the files are replaced under the running processes, and
        // the package manager may wait for a password first.
        let backend = (cfg!(windows) && matches!(command, UpdateCommand::Install { .. }))
            .then(|| self.real_backend.clone())
            .flatten();
        std::thread::spawn(move || {
            let held = backend.map_or(Ok(None), |real| {
                hold_operations(&**real.context(), LOCK_TIMEOUT)
            });
            let result = match &held {
                Ok(_) => update_flow::run_command(&updater, command, &host),
                Err(error) => Some(CommandResult::Installed(Err(error.clone()))),
            };
            drop(held);
            if tx.send(result).is_ok() {
                wake.request_repaint();
            }
        });
        self.updates.running = Some(rx);
    }
}

impl Updates {
    /// An install is under way: its relaunch may end the process at any
    /// time, so no backup starts.
    pub(super) fn installing(&self) -> bool {
        self.flow.state() == update_flow::UpdateState::Applying
    }
}

#[cfg(test)]
impl Updates {
    /// Puts a downloaded update in place, as if the check and the download
    /// had run. The mock run has no updater, so nothing is ever installed.
    pub(super) fn ready_for_test(&mut self) {
        let _ = self.flow.on_check_result(Ok(Some(stand_in_update())));
        let _ = self.flow.on_download_result(Ok(Vec::new()));
    }

    /// A release run's flow over an updater that cannot be built: a check
    /// fails at once with `error`, nothing is fetched.
    pub(super) fn on_for_test(error: &str) -> Self {
        let mut updates = Self::off();
        updates.flow = AppUpdater::new(false);
        updates.updater = Err(error.into());
        updates.background = true;
        updates
    }

    /// A check started by hand and still running: its result is what the
    /// returned sender hands over.
    pub(super) fn hold_check_for_test(&mut self) -> Sender<Option<CommandResult>> {
        let _ = self.flow.check_now();
        let (tx, rx) = mpsc::channel();
        self.running = Some(rx);
        tx
    }

    /// How long until the next background check, if one is scheduled.
    pub(super) fn due_in_for_test(&self) -> Option<Duration> {
        self.due
            .map(|due| due.saturating_duration_since(Instant::now()))
    }

    /// The scheduled background check falls due now.
    pub(super) fn make_due_for_test(&mut self) {
        if self.due.is_some() {
            self.due = Some(Instant::now());
        }
    }

    /// The command in flight, if any.
    pub(super) fn running_for_test(&self) -> bool {
        self.running.is_some()
    }

    /// The flow holds a downloaded update, not yet applied.
    pub(super) fn ready(&self) -> bool {
        self.flow.state() == update_flow::UpdateState::Ready
    }

    /// The install of the ready update starts, and is held there: the
    /// command it asks for is not run.
    pub(super) fn install_for_test(&mut self) {
        let _ = self.flow.apply();
    }

    /// The install held by [`Self::install_for_test`] fails.
    pub(super) fn install_failed_for_test(&mut self) {
        let _ = self.flow.on_install_result(Err("install failed".into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn updates_post_main_thread_tasks_instead_of_running_them() {
        let ctx = Context::default();
        let (tx, rx) = mpsc::channel();
        let host = Apply::new(&ctx, tx, None);
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        host.run_on_main_thread(Box::new(move || flag.store(true, Ordering::SeqCst)))
            .unwrap();
        assert!(!ran.load(Ordering::SeqCst));

        let task = rx.try_recv().expect("posted to the UI thread");
        task();
        assert!(ran.load(Ordering::SeqCst));

        drop(rx);
        assert!(host.run_on_main_thread(Box::new(|| {})).is_err());
    }
}
