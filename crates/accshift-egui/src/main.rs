#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use accshift_app::backend::Backend as _;
use accshift_app::legacy_web_storage;
use accshift_app::lifecycle::single_instance::{self, Launch, SingleInstance};
use accshift_app::real::{RealBackend, BUNDLE_IDENTIFIER};
use accshift_core::config;
use accshift_egui::{bench, harness, window, AppModel, Screen, Shell};
use raw_window_handle::HasWindowHandle;
use std::sync::{Arc, OnceLock};

/// The probe's single-instance name: never the installed app's, so a probe
/// neither forwards to it nor answers its launches.
#[cfg(all(debug_assertions, windows))]
const PROBE_IDENTIFIER: &str = "com.accshift.desktop-egui-probe";

fn main() {
    let mut args = std::env::args_os();
    let _exe = args.next();
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--accshift-cli")) {
        accshift_cli::attach_parent_console();
        std::process::exit(i32::from(accshift_cli::run(args)));
    }

    let bench_build = cfg!(feature = "startup-bench");
    // `--scene <scene.json>... --out <dir>`: replay parity scenes in a hidden
    // window, see src/harness/mod.rs. Only a `harness` build reads it.
    let (scene_files, out_dir) = harness::scene_args(std::env::args().skip(1));
    let scene_mode = !scene_files.is_empty();
    // `--tray`: the autostart launch. The window starts hidden in the tray.
    let tray_start = std::env::args().skip(1).any(|arg| arg == "--tray");
    let scenes = scene_mode.then(|| load_scenes(&scene_files, out_dir));
    let hidden = bench_build || scene_mode;
    // Experiment knob for the boot breakdown: an opaque window without the
    // acrylic, to price the transparent framebuffer.
    let opaque = std::env::var_os("ACCSHIFT_EGUI_OPAQUE").is_some();
    bench::mark_with(
        "main",
        &format!(
            "\"build\":\"{}\",\"renderer\":\"software\"",
            if bench_build { bench::MARKER } else { "dev" },
        ),
    );
    // Debug builds: the window shell on a scratch folder, unseen
    // (window/probe.rs).
    #[cfg(all(debug_assertions, windows))]
    let probe = window::probe::dir();
    #[cfg(not(all(debug_assertions, windows)))]
    let probe: Option<std::path::PathBuf> = None;
    let probing = probe.is_some();

    // The single-instance guard comes first: a second launch hands its
    // arguments to the running app and leaves. This launch's own
    // `accshift://` URL goes to the window host, which replays it once the
    // app can take it.
    let wake: Arc<OnceLock<egui::Context>> = Arc::default();
    let single = if hidden {
        None
    } else {
        #[cfg(all(debug_assertions, windows))]
        let identifier = if probing {
            PROBE_IDENTIFIER
        } else {
            BUNDLE_IDENTIFIER
        };
        #[cfg(not(all(debug_assertions, windows)))]
        let identifier = BUNDLE_IDENTIFIER;
        acquire_single_instance(identifier, Arc::clone(&wake))
    };
    if let Some(single) = &single {
        accshift_app::lifecycle::process::set_instance_hooks(single.releaser(), single.restorer());
    }
    bench::mark("single_instance");

    if hidden || probing {
        // Safety net: a hidden process never outlives its run by much.
        let budget = 60 + 30 * scene_files.len() as u64;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(budget));
            eprintln!("scene: still running after {budget} s, giving up");
            std::process::exit(3);
        });
    }

    if bench_build {
        // The core is called directly, no IPC: read the real Steam login
        // list (read-only) off the UI thread, to time the link.
        std::thread::spawn(|| {
            let path = std::path::Path::new(r"C:\Program Files (x86)\Steam");
            let count = accshift_core::platforms::steam::accounts::get_accounts(path)
                .map(|accounts| accounts.len())
                .unwrap_or(0);
            bench::mark_with("core_accounts", &format!("\"count\":{count}"));
        });
    }

    // The probe's stand-in for the user's local app data, where a v0.x
    // install left its WebView2 profile (window/probe.rs).
    let legacy_root = probe.as_ref().map(|dir| dir.join("webview"));
    // A normal run: the backend on the user's app folders, and the window
    // at its saved place. A bench build too, unseen, to time the real boot.
    let real = (!scene_mode).then(|| {
        #[cfg(all(debug_assertions, windows))]
        if let Some(dir) = probe {
            return Arc::new(RealBackend::with_context(window::probe::context(dir)));
        }
        if bench_build {
            // A bench run works on the copy of the app folders the harness
            // made, so it never writes the user's (geometry, logs).
            let Some(dir) = std::env::var_os("ACCSHIFT_EGUI_BENCH_DIR") else {
                eprintln!("accshift: a bench build needs ACCSHIFT_EGUI_BENCH_DIR");
                std::process::exit(2);
            };
            return Arc::new(RealBackend::with_context(Arc::new(BenchDirs(dir.into()))));
        }
        match RealBackend::new() {
            Ok(backend) => Arc::new(backend),
            Err(err) => {
                eprintln!("accshift: {err}");
                std::process::exit(1);
            }
        }
    });
    // One warm-up helper thread (with the session thread, at most two helper
    // threads run at once) overlaps CPU-only work with the event loop and
    // window creation, in the order the UI thread reaches each piece:
    // coverage tables -> UI Automation -> UI font book -> avatar pack ->
    // DirectWrite factory and faces -> the rasterizer's threads.
    let text_warm = accshift_egui::ui::text::prepare_warm_up(move || {
        !scene_mode && accshift_egui::app::prefers_cjk()
    });
    let pack_warm = real
        .as_ref()
        .and_then(|backend| backend.avatar_cache_dir())
        .map(accshift_egui::app::avatars::prepare_pack);
    std::thread::spawn(move || {
        let _ = accshift_egui::ui::text::coverage_tables();
        #[cfg(windows)]
        warm_ui_automation();
        let dwrite = text_warm.run();
        if let Some(pack) = pack_warm {
            pack.run();
        }
        dwrite.run();
        egui_software_backend::start_threads();
    });
    // The log rotation, "App setup started" and the panic hook, on a thread
    // while the window builds, waited for before anything else logs.
    // The `localStorage` of a v0.x install is read first, before the hook: a
    // corrupt LevelDB panics inside the reader, which catches it, and the
    // hook would report it. The boot job follows on the same thread, after
    // the hook: the window shows once boot is done, and no longer waits for
    // its own creation before boot starts (about 11 ms in the bench). The
    // saved geometry is read before the thread starts, and the legacy read
    // arrives once the config is migrated (app/session.rs).
    // The probe's folders are a scratch copy: no telemetry from it, and the
    // keyring sweep would read every real entry as an orphan. Neither does a
    // bench run, nor does it register the scheme or run the maintenance.
    let quiet = probing || bench_build;
    bench::mark("backend");
    let session = real.as_ref().map(|backend| {
        accshift_egui::app::session::start_with(
            backend,
            move |backend| {
                let ctx = backend.context().as_ref();
                match legacy_root {
                    Some(root) => legacy_web_storage::read_for_boot_with(ctx, || {
                        legacy_web_storage::read_in(&root, BUNDLE_IDENTIFIER)
                    }),
                    None => legacy_web_storage::read_for_boot(ctx, BUNDLE_IDENTIFIER),
                }
            },
            move |backend| {
                backend.begin_session();
                if !quiet {
                    backend.start_telemetry();
                    register_schemes(backend);
                    let _ = backend.spawn_maintenance();
                    after_update(backend);
                }
            },
        )
    });
    bench::mark("saved_window");
    let saved = session.as_ref().map(|session| session.saved);
    let (early, legacy_rx, session_thread) = match session {
        Some(session) => (
            Some(session.early),
            Some(session.legacy),
            Some(session.thread),
        ),
        None => (None, None, None),
    };

    let mut viewport = window::chrome(
        egui::ViewportBuilder::default()
            .with_title("Accshift")
            .with_app_id("accshift-egui")
            .with_inner_size([860.0, 440.0])
            .with_transparent(!opaque)
            // No file drops in this app, and winit's drop target costs an
            // `OleInitialize` on the UI thread before the window exists.
            .with_drag_and_drop(false)
            .with_resizable(true),
        cfg!(target_os = "macos"),
    );
    if let Some(saved) = &saved {
        // The frame (window/frame.rs) moves and sizes it on Windows,
        // `window::restore_position` moves it elsewhere.
        let (width, height) = saved
            .size
            .unwrap_or((config::DEFAULT_WINDOW_WIDTH, config::DEFAULT_WINDOW_HEIGHT));
        viewport = viewport
            .with_inner_size([width as f32, height as f32])
            .with_min_inner_size([
                config::MIN_WINDOW_WIDTH as f32,
                config::MIN_WINDOW_HEIGHT as f32,
            ]);
    }
    if hidden {
        // Never activated, never in the taskbar, off every monitor, and
        // cloaked below: both runners show the window after its first frame
        // whatever the builder says, so this is what keeps it unseen.
        viewport = viewport
            .with_active(false)
            .with_taskbar(false)
            .with_position([-32000.0, -32000.0]);
    } else if probing {
        // On screen where the frame puts it, but cloaked below.
        viewport = viewport.with_active(false).with_taskbar(false);
    }

    // The saved origin, put back on the hidden window off Windows.
    #[cfg(all(feature = "software", not(windows)))]
    let restore = saved.filter(|_| !hidden);

    // Shared by both runners once the window exists.
    let build = move |ctx: &egui::Context, handle: &dyn HasWindowHandle| {
        let _ = wake.set(ctx.clone());
        #[cfg(windows)]
        {
            // A bench run's window stays off screen, at the saved size.
            if let (Some(saved), Some(hwnd), false) = (&saved, hwnd(handle), hidden) {
                window::frame::install(hwnd, saved);
                window::frame::wake_on_maximize_hover(ctx);
                #[cfg(debug_assertions)]
                if probing {
                    window::probe::spawn(hwnd);
                }
            }
            // A normal run's backdrop follows the theme (window::Host).
            window_effects(handle, hidden || probing, !opaque && real.is_none());
        }
        #[cfg(not(windows))]
        let _ = (handle, &saved);
        bench::mark("app_created");
        let scenes = scenes.map(|(scenes, out)| {
            std::fs::create_dir_all(&out).ok();
            harness::SceneRun::new(scenes, out)
        });
        match real {
            // The real app folders, through accshift-core.
            Some(backend) => {
                // A panic on the thread drops the sender: no legacy storage.
                let legacy = legacy_rx.and_then(|rx| rx.recv().ok()).flatten();
                if let Some(read) = &legacy {
                    // Places and key names, never a value.
                    let _ = accshift_core::logging::append_app_log(
                        backend.context(),
                        "info",
                        "storage.legacy",
                        "Read the legacy web storage",
                        Some(&read.notes.join("; ")),
                    );
                }
                #[cfg(windows)]
                let hwnd = hwnd(handle).map_or(0, |h| h as isize);
                #[cfg(not(windows))]
                let hwnd = 0;
                window::color::set_owner(hwnd);
                let shell = Shell::new(
                    Screen::App(Box::new(AppModel::real(
                        ctx,
                        Arc::clone(&backend),
                        legacy.map(|read| read.storage),
                        early,
                    ))),
                    scenes,
                );
                shell.with_window(
                    window::Host::new(backend, hwnd)
                        .focus_on_show(!quiet)
                        .start_hidden(tray_start && !quiet)
                        .with_single_instance(single)
                        .with_launch_args(&single_instance::current_args()),
                )
            }
            None => {
                // Each scene builds its own screen once the window has its
                // size. Fonts set mid-frame only apply a frame later: before
                // the first one.
                accshift_egui::ui::text::install(ctx, false);
                Shell::new(Screen::Blank, scenes)
            }
        }
    };

    #[cfg(feature = "software")]
    let result = accshift_egui::soft::run(
        viewport,
        Box::new(
            move |ctx: &egui::Context, window: &egui_winit::winit::window::Window| {
                #[cfg(not(windows))]
                if let Some(saved) = &restore {
                    window::restore_position(window, saved);
                }
                build(ctx, window)
            },
        ),
    )
    .map_err(|err| err.to_string());

    // The model's jobs were joined with it; the boot ran on its own thread
    // and may still be migrating the config.
    if let Some(thread) = session_thread {
        let _ = thread.join();
    }
    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(1);
    }
    if scene_mode && harness::failures() > 0 {
        eprintln!("scene: {} failure(s)", harness::failures());
        std::process::exit(1);
    }
}

/// The scenes of `--scene`, and the `--out` folder they render to. A
/// missing `--out` or a scene that does not load ends the process.
fn load_scenes(
    files: &[std::path::PathBuf],
    out_dir: Option<std::path::PathBuf>,
) -> (Vec<harness::Scene>, std::path::PathBuf) {
    let Some(out) = out_dir else {
        eprintln!("usage: accshift-egui --scene <scene.json>... --out <dir>");
        std::process::exit(2);
    };
    let mut loaded = Vec::new();
    for file in files {
        match harness::load(file) {
            Ok(scene) => loaded.push(scene),
            Err(err) => {
                eprintln!("scene: {err}");
                std::process::exit(2);
            }
        }
    }
    (loaded, out)
}

/// Initializes UI Automation, as AccessKit would on the UI thread before
/// the window may show.
#[cfg(windows)]
fn warm_ui_automation() {
    use windows_sys::Win32::UI::Accessibility::{
        AutomationIdentifierType_Property, ControlType_Property_GUID, UiaLookupId,
    };
    // SAFETY: plain lookup of a built-in property id, the same call
    // accesskit_windows makes to force UIA initialization.
    unsafe {
        UiaLookupId(
            AutomationIdentifierType_Property,
            &ControlType_Property_GUID,
        )
    };
    bench::mark("uia_warm");
}

/// [`single_instance::acquire`] on this launch's arguments; a second
/// launch arriving later repaints the window through `wake` once it exists.
fn acquire_single_instance(
    identifier: &str,
    wake: Arc<OnceLock<egui::Context>>,
) -> Option<SingleInstance> {
    let wake: single_instance::Wake = Arc::new(move || {
        if let Some(ctx) = wake.get() {
            ctx.request_repaint();
        }
    });
    match single_instance::acquire(
        identifier,
        &single_instance::current_args(),
        &single_instance::current_cwd(),
        Some(wake),
    ) {
        Launch::Primary(single) => Some(single),
        Launch::Forwarded => std::process::exit(0),
        Launch::Alone(single) => single,
    }
}

/// After an update: report what the last install ended on (the marker an
/// install leaves, read once the telemetry queue runs), then delete the
/// setups earlier Windows updates left in the temp folder, on a thread of
/// its own.
/// Release builds only, as the update flow.
fn after_update(backend: &RealBackend) {
    use accshift_app::lifecycle::{update_marker, updater};
    if cfg!(debug_assertions) {
        return;
    }
    if let Some(marker) = update_marker::path_for(backend.context().as_ref()) {
        update_marker::report_last_install(backend, &marker, updater::APP_VERSION);
    }
    // Only the Windows install keeps a setup folder.
    if !cfg!(windows) {
        return;
    }
    std::thread::spawn(|| {
        updater::remove_stale_setups(
            &std::env::temp_dir(),
            updater::PRODUCT_NAME,
            std::time::SystemTime::now(),
        );
    });
}

/// `wire_deep_links`: claim `accshift://` for this executable when the
/// registry points elsewhere (Windows), rewrite the handler file (Linux).
/// Only the shipped `accshift-gui` exe of a release build does it: any other
/// exe would take the installed app's links.
fn register_schemes(backend: &RealBackend) {
    let stem = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|s| s.to_string_lossy().into_owned()));
    if cfg!(debug_assertions) || stem.as_deref() != Some("accshift-gui") {
        return;
    }
    #[cfg(windows)]
    let failure = match accshift_app::lifecycle::deep_link::current_exe_for_registration() {
        Ok(exe) => accshift_app::lifecycle::deep_link::wire_scheme_registration(
            &mut accshift_app::lifecycle::deep_link::WindowsRegistry,
            accshift_app::lifecycle::deep_link::SCHEMES,
            BUNDLE_IDENTIFIER,
            &exe,
        )
        .err()
        .map(|failure| failure.details),
        Err(err) => Some(err.to_string()),
    };
    #[cfg(target_os = "linux")]
    let failure = accshift_app::lifecycle::deep_link::SCHEMES
        .iter()
        .find_map(|scheme| {
            match accshift_app::lifecycle::deep_link::register_linux(
                scheme,
                accshift_app::lifecycle::updater::PRODUCT_NAME,
            ) {
                Ok(None) => None,
                Ok(Some(skipped)) => {
                    let _ = accshift_core::logging::append_app_log(
                        backend.context(),
                        "warn",
                        "backend.deep-link",
                        "Registered accshift:// scheme without refreshing the MIME cache",
                        Some(&skipped),
                    );
                    None
                }
                Err(err) => Some(err),
            }
        });
    #[cfg(not(any(windows, target_os = "linux")))]
    let failure: Option<String> = None;
    if let Some(details) = failure {
        let _ = accshift_core::logging::append_app_log(
            backend.context(),
            "warn",
            "backend.deep-link",
            "Failed to register accshift:// scheme",
            Some(&details),
        );
    }
}

#[cfg(windows)]
fn hwnd(window: &dyn HasWindowHandle) -> Option<windows_sys::Win32::Foundation::HWND> {
    match window.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get() as _),
        _ => None,
    }
}

/// A bench run's app folders: `config`, `data`, `local` and `cache` under
/// the harness's copy.
struct BenchDirs(std::path::PathBuf);

impl accshift_core::AppContext for BenchDirs {
    fn app_config_dir(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.0.join("config"))
    }
    fn app_data_dir(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.0.join("data"))
    }
    fn app_local_data_dir(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.0.join("local"))
    }
    fn app_cache_dir(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.0.join("cache"))
    }
}

#[cfg(windows)]
fn window_effects(window: &dyn HasWindowHandle, cloak: bool, acrylic: bool) {
    if let Some(hwnd) = hwnd(window).filter(|_| cloak) {
        let on: i32 = 1;
        // SAFETY: valid HWND owned by the runner, 4-byte BOOL attribute.
        unsafe {
            windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows_sys::Win32::Graphics::Dwm::DWMWA_CLOAK as u32,
                &on as *const i32 as *const _,
                4,
            );
        }
    }
    // Glass Dark's material: acrylic with a heavy black tint.
    if acrylic {
        let _ = window_vibrancy::apply_acrylic(window, Some((0, 0, 0, 150)));
    }
}
