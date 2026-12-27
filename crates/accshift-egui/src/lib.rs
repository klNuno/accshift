//! The accshift UI in egui. See `README.md` next to this crate.

pub mod app;
#[cfg(any(test, feature = "harness"))]
pub mod avatars;
pub mod backdrop;
pub mod bench;
pub mod clipboard;
pub mod harness;
pub mod icons;
pub mod overlay_output;
pub mod screens;
#[cfg(feature = "software")]
pub mod soft;
/// The colour the painters work in. The theme values come from
/// `accshift-theme`.
pub mod theme {
    pub use accshift_paint::Rgba;
}
pub mod ui;
pub mod vblank;
pub mod window;
pub mod zoom;

pub use app::{Action, AppModel};
pub use screens::Screen;

#[cfg(not(feature = "software"))]
compile_error!("the `software` feature is the only renderer: keep the default features");

/// What the runner drives: the current screen plus the optional scene run.
/// The window is cleared to transparent so the OS backdrop shows through the
/// theme's window fill.
pub struct Shell {
    pub screen: Screen,
    pub scenes: Option<harness::SceneRun>,
    /// Input held for the next frame by [`sequence_input`].
    pub held: Vec<egui::Event>,
    /// The window of a normal run; scenes and the bench have none.
    pub window: Option<window::Host>,
    /// [`Self::close`] ran: the close button and an OS quit both call it.
    closed: bool,
    /// The runner's way back for a global shortcut, until the app takes
    /// it ([`AppModel::set_hotkey_registrar`]).
    hotkeys: Option<window::hotkeys::Deliver>,
}

impl Shell {
    pub fn new(screen: Screen, scenes: Option<harness::SceneRun>) -> Self {
        Self {
            screen,
            scenes,
            held: Vec::new(),
            window: None,
            closed: false,
            hotkeys: None,
        }
    }

    pub fn with_window(mut self, host: window::Host) -> Self {
        self.window = Some(host);
        self
    }

    /// The runner's sender of delivered shortcut ids: the app of a normal
    /// run gets OS registrations; scenes and the bench keep the fake.
    pub fn set_hotkey_deliver(&mut self, deliver: window::hotkeys::Deliver) {
        self.hotkeys = Some(deliver);
    }

    /// The shortcut registrar changed on its own (the portal answered).
    pub fn hotkeys_changed(&mut self, ctx: &egui::Context) {
        if let Screen::App(app) = &mut self.screen {
            app.hotkeys_changed(ctx);
        }
    }

    /// Whether a shortcut row listens for a combination.
    pub fn capturing_shortcut(&self) -> bool {
        matches!(&self.screen, Screen::App(app) if app.capturing_shortcut())
    }

    /// A press in the window for the listening shortcut row; `None` for a
    /// key a shortcut cannot use.
    pub fn shortcut_stroke(&mut self, ctx: &egui::Context, stroke: Option<app::shortcuts::Stroke>) {
        if let Screen::App(app) = &mut self.screen {
            app.shortcut_stroke(ctx, stroke);
        }
    }

    /// A shortcut could not bring the window to the front.
    pub fn hotkey_cannot_raise(&mut self, ctx: &egui::Context) {
        if let Screen::App(app) = &mut self.screen {
            app.hotkey_cannot_raise(ctx);
        }
    }

    /// A global shortcut fired: what the window does now.
    pub fn hotkey(&mut self, ctx: &egui::Context, id: u32) -> app::shortcuts::WindowOp {
        match &mut self.screen {
            Screen::App(app) => app.hotkey(ctx, id),
            _ => app::shortcuts::WindowOp::None,
        }
    }

    /// Whether the window reveals itself on boot. False for a `--tray`
    /// launch: it waits in the tray until the user opens it. Scenes and the
    /// bench have no host and always reveal (cloaked).
    pub fn auto_reveal(&self) -> bool {
        self.window
            .as_ref()
            .is_none_or(|host| !host.starts_hidden())
    }

    /// A `--tray` launch got no tray icon: the window reveals on boot.
    pub fn no_tray(&mut self) {
        if let Some(host) = &mut self.window {
            host.no_tray();
        }
    }

    /// A normal run that owns a window (and therefore a possible tray).
    pub fn supports_tray(&self) -> bool {
        self.window.is_some()
    }

    /// A `--tray` launch: the tray icon must exist from the start so the
    /// hidden app is reachable.
    pub fn starts_in_tray(&self) -> bool {
        self.window
            .as_ref()
            .is_some_and(|host| host.starts_hidden())
    }

    /// The close button hides to the tray instead of quitting: only a booted
    /// normal run with `closeToTray` on.
    pub fn wants_close_to_tray(&self) -> bool {
        self.window.is_some() && matches!(&self.screen, Screen::App(app) if app.close_to_tray())
    }

    /// [`AppModel::cover_to_hide`].
    pub fn cover_to_hide(&mut self, to_tray: bool) -> bool {
        match &mut self.screen {
            Screen::App(app) => app.cover_to_hide(to_tray),
            _ => false,
        }
    }

    /// The tray menu labels and tooltip, in the app's locale.
    pub fn tray_labels(&self) -> (String, String, String) {
        use accshift_app::i18n::{translate, Locale};
        let locale = match &self.screen {
            Screen::App(app) => app.locale(),
            _ => Locale::En,
        };
        (
            translate(locale, "tray.open"),
            translate(locale, "tray.quit"),
            "Accshift".to_string(),
        )
    }

    /// Whether the hidden window shows with this frame: at once without a
    /// [`window::Host`] (scenes keep theirs cloaked), else when the host
    /// says so, once.
    pub fn take_show(&mut self, now: std::time::Instant) -> bool {
        self.window.as_mut().is_none_or(|host| host.take_show(now))
    }

    /// The window moved. True when the frame must be painted again: the
    /// Liquid Glass wallpaper follows the window.
    pub fn window_moved(&self, geometry: Option<window::Geometry>) -> bool {
        if let Some(host) = &self.window {
            host.moved(geometry);
        }
        matches!(&self.screen, Screen::App(app) if app.wallpaper_shown())
    }

    /// The close sequence of a normal run: the window hides, the telemetry
    /// session ends, every write the UI still holds is flushed, the geometry
    /// is saved, then the single instance is released. The flush and the
    /// geometry wait for a running switch, whose lock both need, and share
    /// one budget ([`geometry_lock_wait`]). The runner exits after. Runs
    /// once: an OS quit (macOS Cmd+Q, the session ending) calls it again on
    /// its way out. Returns the arguments of a launch handed over meanwhile,
    /// which no window took: the runner starts accshift again with them.
    #[must_use]
    pub fn close(
        &mut self,
        geometry: Option<window::Geometry>,
        hide: impl FnOnce(),
    ) -> Option<Vec<String>> {
        if std::mem::replace(&mut self.closed, true) {
            return None;
        }
        let host = self.window.as_ref()?;
        hide();
        host.backend().end_telemetry_session();
        let closing = std::time::Instant::now();
        if let Screen::App(app) = &mut self.screen {
            if let Err(error) = app.flush_on_close() {
                let _ = accshift_core::logging::append_app_log(
                    host.backend().context(),
                    "error",
                    "frontend.app",
                    &accshift_app::lifecycle::boot::close_flush_error(&error),
                    None,
                );
            }
        }
        let lock_wait = geometry_lock_wait(window::session_ending(), closing.elapsed());
        if let Some(rx) = host.start_close_save(geometry, lock_wait) {
            let landed = rx.recv_timeout(lock_wait + accshift_app::lifecycle::GEOMETRY_SAVE_WAIT);
            let error = match landed {
                Ok(saved) => saved.err(),
                Err(gone) => Some(gone.to_string()),
            };
            if let Some(error) = error {
                self.log_window_error("Window geometry not saved on close", &error);
            }
        }
        self.window.as_mut()?.release_single_instance()
    }

    /// A window error the run survives (a frame the presenter dropped):
    /// the app log of a normal run, stderr otherwise.
    pub fn log_window_error(&self, message: &str, details: &str) {
        match &self.window {
            Some(host) => {
                let _ = accshift_core::logging::append_app_log(
                    host.backend().context(),
                    "warn",
                    "backend.window",
                    message,
                    Some(details),
                );
            }
            None => eprintln!("{message}: {details}"),
        }
    }

    /// The UI zoom the software runner applies to this frame: the stage
    /// lays out `1 / zoom` as large and is scaled back up. 1 while a scene
    /// is being set up, and whenever egui's zoom factor carries the zoom
    /// ([`zoom::upscaled`]).
    pub fn stage_zoom(&self, ctx: &egui::Context) -> f32 {
        if zoom::upscaled(ctx) && !self.scenes.as_ref().is_some_and(|run| run.holds_zoom()) {
            zoom::ui(ctx)
        } else {
            1.0
        }
    }

    /// `stage` is the zoom [`Self::stage_zoom`] gave for this frame: the
    /// window's events, the scene's included, move into the stage's points.
    pub fn input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput, stage: f32) {
        if let Some(run) = &mut self.scenes {
            run.feed(ctx, raw_input, self.screen.ready());
        }
        if zoom::take_hover_clear(ctx)
            && !raw_input
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::PointerMoved(_)))
        {
            raw_input.events.insert(0, egui::Event::PointerGone);
        }
        if let Screen::App(app) = &mut self.screen {
            app.route_overlay_actions(&mut raw_input.events);
        }
        zoom::stage_input(raw_input, stage);
        if sequence_input(&mut self.held, &mut raw_input.events) {
            ctx.request_repaint();
        }
    }

    /// Takes the unscaled overlay pass's context and output from the last frame.
    pub fn take_overlay(&mut self) -> Option<(egui::Context, egui::FullOutput)> {
        match &mut self.screen {
            Screen::App(app) => app.take_overlay(),
            _ => None,
        }
    }

    /// Whether an overlay takes the input this frame: its IME and its
    /// AccessKit focus win over the stage's.
    pub fn overlay_captures(&self) -> bool {
        match &self.screen {
            Screen::App(app) => app.overlay_captures(),
            _ => false,
        }
    }

    pub fn frame(&mut self, ui: &mut egui::Ui) {
        if let Some(run) = &mut self.scenes {
            run.collect();
            if let Some(scene) = run.take_build() {
                // The new app publishes its own UI zoom once booted.
                zoom::clear_ui(ui.ctx());
                match Screen::for_scene(ui.ctx(), &scene) {
                    Ok(screen) => self.screen = screen,
                    Err(why) => {
                        self.screen = Screen::Blank;
                        run.skip(&why);
                    }
                }
            }
        }
        if let (Some(_), Screen::App(app)) = (&self.window, &mut self.screen) {
            if let Some(deliver) = self.hotkeys.take() {
                app.set_hotkey_registrar(Box::new(move || window::hotkeys::registrar(deliver)));
            }
        }
        let launched = self
            .window
            .as_ref()
            .map(|host| host.second_launches(ui.ctx()))
            .unwrap_or_default();
        if let (false, Screen::App(app)) = (launched.is_empty(), &mut self.screen) {
            app.open_urls(ui.ctx(), &launched);
        }
        // The link that started the app: the controller holds it until boot.
        if let (Some(host), Screen::App(app)) = (&mut self.window, &mut self.screen) {
            if let Some(url) = host.take_launch_url() {
                app.open_urls(ui.ctx(), &[url]);
            }
        }
        if let (Some(run), Screen::App(app)) = (&mut self.scenes, &mut self.screen) {
            let links = run.take_links();
            if !links.is_empty() {
                app.open_urls(ui.ctx(), &links);
            }
        }
        self.screen.ui(ui);
        if let (Some(host), Screen::App(app)) = (&mut self.window, &self.screen) {
            if let Some(backdrop) = app.window_backdrop() {
                host.apply_backdrop(backdrop);
            }
        }
        // Snap Layouts: where the maximize button was drawn, in physical
        // client pixels (`set_maximize_button_rect`).
        #[cfg(windows)]
        if let (Some(_), Screen::App(app)) = (&self.window, &self.screen) {
            let scale = (ui.ctx().pixels_per_point() * self.stage_zoom(ui.ctx())) as f64;
            window::frame::set_maximize_button(app.maximize_button_rect().map(|r| {
                [
                    r.min.x as f64 * scale,
                    r.min.y as f64 * scale,
                    r.width() as f64 * scale,
                    r.height() as f64 * scale,
                ]
            }));
        }
        if let Some(host) = &self.window {
            // The failsafe's timer: a delayed repaint lasts one pass.
            let left = host
                .failsafe_at()
                .saturating_duration_since(std::time::Instant::now());
            if !host.shown() {
                ui.ctx().request_repaint_after(left);
            }
        }
        // A scene being set up holds the window's own factor.
        if !self.scenes.as_ref().is_some_and(|run| run.holds_zoom()) {
            zoom::apply(ui.ctx());
        }
    }
}

/// The context menu key (`e.key == "ContextMenu"`). egui has no such key,
/// so the software runner and the scenes send it as F35, which no Windows
/// keyboard reports (winit stops at F24 there).
pub const CONTEXT_MENU_KEY: egui::Key = egui::Key::F35;

/// Chromium dispatches input events one at a time; egui hands a frame its
/// whole batch. A pointer press makes the focused field give up focus
/// (`SurrenderFocusOn::Presses`) in its `interact`, before it reads the
/// frame's keys, so text typed just before a click in the same frame would
/// be lost. A press that follows key or text events waits for the next
/// frame, with the input after it; other events (a screenshot, a focus
/// change) stay. Returns whether something was held.
pub fn sequence_input(held: &mut Vec<egui::Event>, events: &mut Vec<egui::Event>) -> bool {
    use egui::Event;
    let input = |e: &Event| {
        matches!(
            e,
            Event::Key { .. }
                | Event::Text(_)
                | Event::Paste(_)
                | Event::Copy
                | Event::Cut
                | Event::PointerMoved(_)
                | Event::MouseMoved(_)
                | Event::PointerButton { .. }
                | Event::PointerGone
                | Event::MouseWheel { .. }
                | Event::Zoom(_)
                | Event::Ime(_)
        )
    };
    let mut all = std::mem::take(held);
    all.append(events);
    let mut typed = false;
    let split = all.iter().position(|e| {
        if matches!(e, Event::PointerButton { pressed: true, .. }) && typed {
            return true;
        }
        typed |= matches!(
            e,
            Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Ime(_)
        );
        false
    });
    if let Some(i) = split {
        for e in all.split_off(i) {
            if input(&e) {
                held.push(e);
            } else {
                all.push(e);
            }
        }
    }
    *events = all;
    !held.is_empty()
}

/// How long the closing window's geometry may still wait for a running
/// switch, `spent` after the close began. An ending session does not wait for
/// the app that long, and a position is not worth holding it back.
fn geometry_lock_wait(session_ending: bool, spent: std::time::Duration) -> std::time::Duration {
    let budget = if session_ending {
        accshift_app::lifecycle::GEOMETRY_SAVE_WAIT
    } else {
        accshift_app::real::CLOSE_LOCK_TIMEOUT
    };
    budget.saturating_sub(spent)
}

#[cfg(test)]
mod tests {
    use egui::{pos2, Event, Key, Modifiers, PointerButton};

    use super::{geometry_lock_wait, sequence_input};

    #[test]
    fn an_ending_session_does_not_wait_for_a_long_switch() {
        use std::time::Duration;
        let spent = Duration::from_secs(1);
        assert_eq!(geometry_lock_wait(true, spent), Duration::from_secs(4));
        assert_eq!(geometry_lock_wait(false, spent), Duration::from_secs(119));
        let long = Duration::from_secs(500);
        assert_eq!(geometry_lock_wait(false, long), Duration::ZERO);
    }

    fn key(k: Key) -> Event {
        Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    fn press(pressed: bool) -> Event {
        Event::PointerButton {
            pos: pos2(1.0, 1.0),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn a_press_after_typing_waits_for_the_next_frame() {
        let mut held = Vec::new();
        let mut events = vec![
            key(Key::Backspace),
            Event::PointerMoved(pos2(1.0, 1.0)),
            press(true),
            Event::WindowFocused(true),
        ];
        assert!(sequence_input(&mut held, &mut events));
        assert_eq!(
            events,
            vec![
                key(Key::Backspace),
                Event::PointerMoved(pos2(1.0, 1.0)),
                Event::WindowFocused(true),
            ]
        );
        assert_eq!(held, vec![press(true)]);
        let mut next = vec![press(false)];
        assert!(!sequence_input(&mut held, &mut next));
        assert_eq!(next, vec![press(true), press(false)]);
        // A press with no typing before it goes through at once.
        let mut events = vec![press(true), key(Key::A)];
        assert!(!sequence_input(&mut held, &mut events));
        assert_eq!(events.len(), 2);
    }

    /// [`super::Shell::close`] on a real backend over a scratch folder: no
    /// telemetry endpoint, nothing of the user's read or written.
    mod close {
        use std::path::PathBuf;
        use std::sync::Arc;

        use accshift_app::lifecycle::single_instance::{self, Launch, SingleInstance};
        use accshift_app::real::RealBackend;
        use accshift_core::{config, AppContext};

        use crate::window::{Geometry, Host};
        use crate::{Screen, Shell};

        struct Scratch(PathBuf);

        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        impl AppContext for Scratch {
            fn app_config_dir(&self) -> Result<PathBuf, String> {
                Ok(self.0.join("config"))
            }
            fn app_data_dir(&self) -> Result<PathBuf, String> {
                Ok(self.0.join("config"))
            }
            fn app_local_data_dir(&self) -> Result<PathBuf, String> {
                Ok(self.0.join("local"))
            }
            fn app_cache_dir(&self) -> Result<PathBuf, String> {
                Ok(self.0.join("local"))
            }
        }

        fn scratch(name: &str) -> Arc<Scratch> {
            let root = std::env::temp_dir()
                .join(format!("accshift-egui-shell-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("config")).unwrap();
            Arc::new(Scratch(root))
        }

        fn shell(scratch: &Arc<Scratch>, single: Option<SingleInstance>) -> Shell {
            let backend = Arc::new(RealBackend::with_context(scratch.clone()));
            backend.boot_state().mark_completed();
            Shell::new(Screen::Blank, None)
                .with_window(Host::new(backend, 0).with_single_instance(single))
        }

        fn geometry(width: f64) -> Geometry {
            Geometry {
                width,
                height: 600.0,
                position: Some((40.0, 60.0)),
                scale: 1.0,
            }
        }

        #[test]
        fn an_os_quit_after_the_close_button_keeps_the_first_close() {
            let dir = scratch("once");
            let mut shell = shell(&dir, None);
            let mut hidden = 0;
            let _ = shell.close(Some(geometry(1000.0)), || hidden += 1);
            // `exiting` follows every close: it must not run the sequence
            // again over what the first one saved.
            let _ = shell.close(Some(geometry(1200.0)), || hidden += 1);
            assert_eq!(hidden, 1);
            let saved = config::load_window(dir.as_ref());
            assert_eq!(saved.size, Some((1000.0, 600.0)));
        }

        #[test]
        fn an_os_quit_alone_saves_the_geometry() {
            let dir = scratch("quit");
            let mut shell = shell(&dir, None);
            let _ = shell.close(Some(geometry(1100.0)), || {});
            assert_eq!(
                config::load_window(dir.as_ref()).size,
                Some((1100.0, 600.0))
            );
        }

        #[test]
        fn close_frees_the_single_instance_before_the_jobs_drain() {
            let dir = scratch("single");
            let id = format!("com.accshift.test-shell-close-{}", std::process::id());
            let Launch::Primary(single) = single_instance::acquire(&id, &[], "", None) else {
                panic!("the test identifier is free");
            };
            let mut shell = shell(&dir, Some(single));
            let _ = shell.close(None, || {});
            // The shell (and its jobs) still lives: a new launch is primary.
            match single_instance::acquire(&id, &[], "", None) {
                Launch::Primary(_) => {}
                _ => panic!("a launch after close was handed to the closing app"),
            }
            drop(shell);
        }

        #[test]
        fn a_link_that_started_the_app_is_handed_over_once() {
            let dir = scratch("launch-url");
            let host = |args: &[&str]| {
                let backend = Arc::new(RealBackend::with_context(dir.clone()));
                let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
                Host::new(backend, 0).with_launch_args(&args)
            };
            // Windows and Linux hand the link as the one argument; macOS
            // never does.
            let expected = (cfg!(windows) || cfg!(target_os = "linux"))
                .then(|| "accshift://switch/steam/main".to_string());
            let mut linked = host(&["accshift-gui", "accshift://switch/steam/main"]);
            assert_eq!(linked.take_launch_url(), expected);
            assert_eq!(linked.take_launch_url(), None);
            assert_eq!(host(&["accshift-gui"]).take_launch_url(), None);
            assert_eq!(host(&["accshift-gui", "--tray"]).take_launch_url(), None);
            assert_eq!(
                host(&["accshift-gui", "https://example.com/"]).take_launch_url(),
                None
            );
        }

        #[test]
        fn a_tray_start_without_a_tray_reveals_the_window() {
            let dir = scratch("tray");
            let backend = Arc::new(RealBackend::with_context(dir.clone()));
            let mut shell = Shell::new(Screen::Blank, None)
                .with_window(Host::new(backend, 0).start_hidden(true));
            assert!(!shell.auto_reveal());
            shell.no_tray();
            assert!(shell.auto_reveal());
            assert!(!shell.starts_in_tray());
        }

        #[test]
        fn orderly_quit_flushes_pending_store_writes_even_with_close_to_tray() {
            use accshift_app::backend::Backend;
            use accshift_app::storage::CLIENT_STORE_SETTINGS;

            let dir = scratch("orderly-quit");
            let id = format!("com.accshift.test-orderly-quit-{}", std::process::id());
            let Launch::Primary(single) = single_instance::acquire(&id, &[], "", None) else {
                panic!("the test identifier is free");
            };
            let backend = Arc::new(RealBackend::with_context(dir.clone()));
            let ctx = egui::Context::default();
            let mut app = crate::AppModel::real(&ctx, backend.clone(), None, None);
            app.wait_boot(&ctx).expect("boot on scratch dir");
            backend.boot_state().mark_completed();

            // Queue a dirty settings change with closeToTray on.
            {
                let booted = app.booted_mut().expect("booted");
                let mut next = booted.stores.settings().clone();
                next.close_to_tray = true;
                booted.stores.save_settings(&next);
            }

            let mut shell = Shell::new(Screen::App(Box::new(app)), None)
                .with_window(Host::new(backend.clone(), 0).with_single_instance(Some(single)));
            assert!(shell.wants_close_to_tray());

            // The quit path (TrayAction::Quit, UserEvent::Quit on SIGTERM/SIGINT)
            // calls `Shell::close` directly and must flush pending store writes,
            // save geometry, and release the single-instance lock.
            let mut hidden = 0;
            let _ = shell.close(Some(geometry(1040.0)), || hidden += 1);
            assert_eq!(hidden, 1);
            assert_eq!(
                config::load_window(dir.as_ref()).size,
                Some((1040.0, 600.0))
            );
            let snapshot = backend
                .load_client_storage_snapshot()
                .expect("snapshot on disk");
            assert_eq!(
                snapshot
                    .stores
                    .get(CLIENT_STORE_SETTINGS)
                    .and_then(|v| v.get("closeToTray"))
                    .and_then(|v| v.as_bool()),
                Some(true),
                "pending store writes must be flushed to disk on orderly quit"
            );
            match single_instance::acquire(&id, &[], "", None) {
                Launch::Primary(_) => {}
                _ => panic!("single instance must be released on orderly quit"),
            }
            drop(shell);
            let _ = std::fs::remove_dir_all(&dir.0);
        }

        /// A shell over a real app on `dir`, with "close to tray" just
        /// turned on and not written yet.
        fn shell_with_an_unsaved_setting(dir: &Arc<Scratch>) -> (Shell, Arc<RealBackend>) {
            let backend = Arc::new(RealBackend::with_context(dir.clone()));
            let ctx = egui::Context::default();
            let mut app = crate::AppModel::real(&ctx, backend.clone(), None, None);
            app.wait_boot(&ctx).expect("boot on scratch dir");
            backend.boot_state().mark_completed();
            app.flush_app_state().expect("the boot's own writes");
            let stores = &mut app.booted_mut().expect("booted").stores;
            let mut next = stores.settings().clone();
            next.close_to_tray = true;
            stores.save_settings(&next);
            let shell = Shell::new(Screen::App(Box::new(app)), None)
                .with_window(Host::new(backend.clone(), 0));
            (shell, backend)
        }

        #[test]
        fn a_close_during_a_switch_waits_for_it_and_keeps_the_edit() {
            // Regression: the last writes waited 2 s for a switch that takes
            // longer, then were dropped with the process, and the geometry
            // gave up after 5 s.
            use accshift_app::backend::Backend;
            use accshift_app::storage::CLIENT_STORE_SETTINGS;
            use std::time::Duration;

            // A signal test running beside this one shortens the wait.
            #[cfg(unix)]
            let _signal = crate::window::signal::test_lock(libc::SIGTERM);
            let dir = scratch("close-during-switch");
            let (mut shell, backend) = shell_with_an_unsaved_setting(&dir);
            let (held, wait) = std::sync::mpsc::channel();
            let ctx = dir.clone();
            let switch = std::thread::spawn(move || {
                let timeout = Duration::from_millis(500);
                let _guard = accshift_core::lock::acquire_exclusive(&*ctx, timeout).unwrap();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(5500));
            });
            wait.recv().unwrap();

            let mut hidden_first = false;
            let _ = shell.close(Some(geometry(1080.0)), || {
                hidden_first = !switch.is_finished();
            });
            assert!(hidden_first, "the window stayed up during the wait");
            switch.join().unwrap();
            let snapshot = backend.load_client_storage_snapshot().unwrap();
            let settings = snapshot.stores.get(CLIENT_STORE_SETTINGS);
            assert_eq!(
                settings.and_then(|s| s.get("closeToTray")),
                Some(&serde_json::json!(true)),
                "the edit never reached the disk"
            );
            assert_eq!(
                config::load_window(dir.as_ref()).size,
                Some((1080.0, 600.0)),
                "the window size was lost"
            );
        }

        #[test]
        fn a_close_during_a_switch_keeps_the_geometry_with_nothing_else_to_write() {
            // Regression: only an unwritten store made the close wait, so a
            // moved window gave up after 5 s and came back where it was.
            use std::time::Duration;

            // A signal test running beside this one shortens the wait.
            #[cfg(unix)]
            let _signal = crate::window::signal::test_lock(libc::SIGTERM);
            let dir = scratch("close-geometry");
            let mut shell = shell(&dir, None);
            let (held, wait) = std::sync::mpsc::channel();
            let ctx = dir.clone();
            let switch = std::thread::spawn(move || {
                let timeout = Duration::from_millis(500);
                let _guard = accshift_core::lock::acquire_exclusive(&*ctx, timeout).unwrap();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(5500));
            });
            wait.recv().unwrap();
            // An older size, already waiting for the switch too.
            shell.window_moved(Some(geometry(900.0)));

            let mut hidden_first = false;
            let _ = shell.close(Some(geometry(1080.0)), || {
                hidden_first = !switch.is_finished();
            });
            assert!(hidden_first, "the window stayed up during the wait");
            switch.join().unwrap();
            assert_eq!(
                config::load_window(dir.as_ref()).size,
                Some((1080.0, 600.0)),
                "the window size was lost"
            );
        }

        #[test]
        fn a_size_not_saved_yet_survives_a_close_from_a_maximized_window() {
            // Regression: a window that reads no geometry of its own dropped
            // the one the last move left waiting.
            let dir = scratch("close-maximized");
            let mut shell = shell(&dir, None);
            shell.window_moved(Some(geometry(1120.0)));
            let _ = shell.close(None, || {});
            assert_eq!(
                config::load_window(dir.as_ref()).size,
                Some((1120.0, 600.0))
            );
        }

        #[test]
        fn a_launch_during_the_close_is_given_back_to_start_again() {
            // Regression: the closing app took the launch and opened nothing.
            let dir = scratch("launch-during-close");
            let id = format!("com.accshift.test-launch-close-{}", std::process::id());
            let Launch::Primary(single) = single_instance::acquire(&id, &[], "", None) else {
                panic!("the test identifier is free");
            };
            let mut shell = shell(&dir, Some(single));
            let args = ["accshift-gui", "accshift://switch/steam/main"].map(String::from);
            let launch = || match single_instance::acquire(&id, &args, "", None) {
                Launch::Forwarded => {}
                other => panic!("the app is still the instance: {other:?}"),
            };
            assert_eq!(
                shell.close(None, launch),
                Some(vec!["accshift://switch/steam/main".to_string()])
            );
            assert_eq!(shell.close(None, || {}), None);
        }

        #[test]
        fn a_store_that_cannot_be_written_at_close_is_named_in_the_log() {
            let dir = scratch("close-refused");
            let (mut shell, _backend) = shell_with_an_unsaved_setting(&dir);
            // No file can replace a folder that is not empty.
            let store = accshift_core::storage::client_store_path(
                dir.as_ref(),
                accshift_core::storage::STORE_SETTINGS,
            )
            .unwrap();
            let _ = std::fs::remove_file(&store);
            std::fs::create_dir_all(store.join("held")).unwrap();
            let _ = shell.close(None, || {});
            let log = accshift_core::logging::log_file_path(dir.as_ref()).unwrap();
            let log = std::fs::read_to_string(log).unwrap_or_default();
            assert!(
                log.contains("Failed to flush pending saves on close: client.settings: "),
                "{log}"
            );
        }

        /// The runner's path for a Unix termination signal, end to end: the
        /// installed handler wakes the loop (here a channel stands for the
        /// event loop proxy), which runs [`Shell::close`]. A store write still
        /// pending lands on disk.
        #[cfg(unix)]
        fn a_signal_flushes_a_pending_write(sig: libc::c_int, tag: &str) {
            use accshift_app::backend::Backend;
            use accshift_app::storage::CLIENT_STORE_SETTINGS;
            use std::time::Duration;

            let _lock = crate::window::signal::test_lock(sig);
            let dir = scratch(tag);
            let backend = Arc::new(RealBackend::with_context(dir.clone()));
            let ctx = egui::Context::default();
            let mut app = crate::AppModel::real(&ctx, backend.clone(), None, None);
            app.wait_boot(&ctx).expect("boot on scratch dir");
            backend.boot_state().mark_completed();
            {
                let booted = app.booted_mut().expect("booted");
                let mut next = booted.stores.settings().clone();
                next.close_to_tray = true;
                booted.stores.save_settings(&next);
            }
            let mut shell = Shell::new(Screen::App(Box::new(app)), None)
                .with_window(Host::new(backend.clone(), 0));

            let (quit_tx, quit_rx) = std::sync::mpsc::channel();
            let guard = crate::window::signal::install(move || {
                let _ = quit_tx.send(());
            })
            .expect("signal handler installed");
            assert_eq!(unsafe { libc::raise(sig) }, 0);
            quit_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the handler woke the loop");
            // A close request now quits instead of hiding to the tray.
            assert!(crate::window::session_ending());
            let mut hidden = 0;
            let _ = shell.close(Some(geometry(1040.0)), || hidden += 1);
            drop(guard);

            assert_eq!(hidden, 1);
            let snapshot = backend
                .load_client_storage_snapshot()
                .expect("snapshot on disk");
            assert_eq!(
                snapshot
                    .stores
                    .get(CLIENT_STORE_SETTINGS)
                    .and_then(|v| v.get("closeToTray"))
                    .and_then(|v| v.as_bool()),
                Some(true),
                "the write pending at the signal must be on disk"
            );
            drop(shell);
        }

        #[cfg(unix)]
        #[test]
        fn sigterm_flushes_a_pending_write_to_disk() {
            a_signal_flushes_a_pending_write(libc::SIGTERM, "sigterm-flush");
        }

        // Regression: `SIGHUP` (a closed terminal, a session hanging up) kept
        // its default action and ended the process with the write unsaved.
        #[cfg(unix)]
        #[test]
        fn sighup_flushes_a_pending_write_to_disk() {
            a_signal_flushes_a_pending_write(libc::SIGHUP, "sighup-flush");
        }
    }
}
