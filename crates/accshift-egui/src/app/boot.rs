//! Boot: the model's constructors, the boot job (the boot payload and, on a
//! fresh install, launcher detection), then the stores hydrated from the
//! payload's storage snapshot and the UI state built on them.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use accshift_app::accounts::loading::is_platform_usable;
use accshift_app::actions::dialogs::AppDialogs;
use accshift_app::actions::keyboard::KeyboardController;
use accshift_app::actions::toasts::ToastQueue;
use accshift_app::backend::Backend;
use accshift_app::error::{BackendError, BackendResult};
use accshift_app::i18n::Locale;
use accshift_app::jobs::{Jobs, Pending};
use accshift_app::lifecycle::app_shell::{
    first_run_platforms, migration_toast, settings_snapshot, stores_reset_toast,
};
#[cfg(any(test, feature = "harness"))]
use accshift_app::mock::MockBackend;
use accshift_app::platforms::{PlatformAdapter, PlatformRegistry, StartupSnapshot};
use accshift_app::real::RealBackend;
use accshift_app::secure::screen::SecureScreen;
use accshift_app::settings::sanitize_settings;
use accshift_app::storage::{self, LegacyLocalStorage};
use accshift_app::stores::{ClientStores, StoreContext};
use accshift_app::streamer::StreamerModeController;
use accshift_app::types::{BootPayload, UserPlatformReport};
use accshift_theme::{CustomThemePayload, ThemeRegistry};
use egui::Context;
use serde_json::Value;

use super::accounts::{self, Accounts};
use super::clock::Clock;
use super::platforms::{self, PlatformDef, RuntimeOs};
use super::theme::compute_theme;
#[cfg(any(test, feature = "harness"))]
use super::MockSetup;
use super::{
    deep_link, onboarding, personas, shortcuts, ui_scale, updates, wallpaper, AppModel, Booted,
    Navigation,
};
use crate::screens::workspace::Workspace;
use crate::ui::anim;

/// The opening tab's startup snapshot, started on the boot thread once the
/// boot payload has been handed off so a slow launcher never delays boot.
pub(super) struct EarlySnapshot {
    platform_id: String,
    pending: Pending<BackendResult<StartupSnapshot>>,
}

/// The boot payload, launcher detection on a fresh install, the registries
/// built from the payload, and any early snapshot for the opening tab.
pub(super) struct Boot {
    payload: BootPayload,
    detected: Vec<String>,
    platforms: Vec<PlatformDef>,
    platform_registry: PlatformRegistry,
    theme_registry: ThemeRegistry,
    early_snapshot: Option<EarlySnapshot>,
}

pub(super) type BootResult = BackendResult<Boot>;

/// How long frame 0 waits for an [`EarlyBoot`] and its early snapshot
/// combined: long enough for a payload or snapshot a few milliseconds late,
/// short enough that a slow disk or launcher shows the window with its
/// loading state instead of a stall.
const EARLY_BOOT_WAIT: Duration = Duration::from_millis(50);

/// What the boot payload hydrates before the UI state is built on it.
struct Hydrated {
    runtime_os: RuntimeOs,
    stores: ClientStores,
    platforms: Vec<PlatformDef>,
    registry: ThemeRegistry,
    platform_registry: PlatformRegistry,
    user_platforms: UserPlatformReport,
    detected: Vec<String>,
    init_error: Option<String>,
    early_snapshot: Option<EarlySnapshot>,
}

/// On a first run, once the stores are read: without stored settings, the
/// usable platforms `detected` found become the enabled set, the first one
/// the default. Returns the detected platforms the onboarding lists.
pub(super) fn enable_detected_platforms_on_first_run(
    stores: &mut ClientStores,
    detected: &[String],
    registry: &PlatformRegistry,
    os: accshift_app::platforms::RuntimeOs,
) -> Vec<String> {
    if stores.has_stored_settings() {
        return Vec::new();
    }
    let first = first_run_platforms(detected, registry, os);
    if let Some((enabled, default)) = first.enable {
        let mut next = stores.settings().clone();
        next.enabled_platforms = enabled;
        next.default_platform_id = default;
        stores.save_settings(&next);
    }
    first.detected
}

/// The boot payload, then launcher detection when no settings were ever
/// stored, awaited before the first tab is picked. Asked in the same job so
/// boot waits once; a detection error counts as nothing found.
fn start_boot(jobs: &Jobs) -> Pending<BootResult> {
    jobs.run(load_boot)
}

fn load_boot(backend: &dyn Backend) -> BootResult {
    let payload = backend.get_boot_payload()?;
    crate::bench::mark("payload_read");
    // The snapshot lists every store, `null` for one that has no file.
    let fresh = payload
        .storage_snapshot
        .stores
        .get(storage::CLIENT_STORE_SETTINGS)
        .is_none_or(Value::is_null);
    let detected = if fresh {
        backend.platform_detect_installed().unwrap_or_default()
    } else {
        Vec::new()
    };
    let loaded: Vec<Value> = payload
        .user_platforms
        .loaded
        .iter()
        .filter_map(|d| serde_json::to_value(d).ok())
        .collect();
    let platforms = platforms::with_user(&loaded);
    let platform_registry = accounts::platform_registry(&loaded);
    let custom: Vec<CustomThemePayload> = payload
        .custom_themes
        .iter()
        .filter_map(|t| serde_json::to_value(t).ok())
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    let mut theme_registry = ThemeRegistry::new();
    theme_registry.apply_custom_theme_payloads(&custom);
    Ok(Boot {
        payload,
        detected,
        platforms,
        platform_registry,
        theme_registry,
        early_snapshot: None,
    })
}

/// Picks the opening tab and its adapter from the boot payload so the boot
/// thread can fetch its startup snapshot before the window exists.
fn early_snapshot_target(boot: &Boot) -> Option<(String, Arc<PlatformAdapter>)> {
    let runtime_os = RuntimeOs::parse(&boot.payload.runtime_os);
    let raw_settings = boot
        .payload
        .storage_snapshot
        .stores
        .get(storage::CLIENT_STORE_SETTINGS);
    let fresh = raw_settings.is_none_or(Value::is_null);
    let (enabled, default) = if fresh {
        match first_run_platforms(&boot.detected, &boot.platform_registry, runtime_os).enable {
            Some(picked) => picked,
            None => {
                let mut ctx = StoreContext::shipped();
                ctx.platform_ids = platforms::store_ids(
                    &boot.platforms,
                    boot.payload.user_platforms.incomplete,
                    raw_settings,
                );
                let defaults = sanitize_settings(&Value::Null, &ctx);
                (defaults.enabled_platforms, defaults.default_platform_id)
            }
        }
    } else {
        let mut ctx = StoreContext::shipped();
        ctx.platform_ids = platforms::store_ids(
            &boot.platforms,
            boot.payload.user_platforms.incomplete,
            raw_settings,
        );
        let settings = sanitize_settings(raw_settings.unwrap_or(&Value::Null), &ctx);
        (settings.enabled_platforms, settings.default_platform_id)
    };
    let tab = platforms::initial_tab(&boot.platforms, &enabled, &default, runtime_os);
    if !is_platform_usable(&boot.platform_registry, &tab, runtime_os) {
        return None;
    }
    let adapter = boot.platform_registry.adapter(&tab)?;
    Some((tab, adapter))
}

/// The boot job of a normal run, started from `main` before the window
/// exists: the event loop and the window take about 12 ms to build, and
/// the window waits for boot to show. [`AppModel::real`] polls it as its
/// own boot job.
pub struct EarlyBoot {
    pending: Pending<BootResult>,
    wake: Arc<OnceLock<Context>>,
}

/// The working half of an [`EarlyBoot`], for the thread that runs it.
pub struct BootTask {
    tx: mpsc::Sender<BootResult>,
    wake: Arc<OnceLock<Context>>,
}

pub fn early_boot() -> (EarlyBoot, BootTask) {
    let (tx, rx) = mpsc::channel();
    let wake: Arc<OnceLock<Context>> = Arc::default();
    let early = EarlyBoot {
        pending: Pending::from_receiver(rx),
        wake: Arc::clone(&wake),
    };
    (early, BootTask { tx, wake })
}

impl BootTask {
    /// The boot payload and opening tab's startup snapshot, then a repaint
    /// once the model polls for them. A result in before the model exists
    /// waits for its first frame.
    pub fn run(self, backend: &dyn Backend) {
        self.run_with(backend, false);
    }

    /// Like [`Self::run`]; `skip_snapshot` skips the early account snapshot
    /// when a legacy web-storage migration may change the default platform.
    pub fn run_with(self, backend: &dyn Backend, skip_snapshot: bool) {
        self.run_inner(backend, skip_snapshot, None);
    }

    #[cfg(test)]
    pub(super) fn run_for_tab(self, backend: &dyn Backend, platform_id: &str) {
        self.run_inner(backend, false, Some(platform_id));
    }

    fn run_inner(self, backend: &dyn Backend, skip_snapshot: bool, override_tab: Option<&str>) {
        let mut boot = match load_boot(backend) {
            Ok(boot) => boot,
            Err(err) => {
                if self.tx.send(Err(err)).is_ok() {
                    if let Some(ctx) = self.wake.get() {
                        ctx.request_repaint();
                    }
                }
                return;
            }
        };
        let target = if let Some(tab) = override_tab {
            boot.platform_registry
                .adapter(tab)
                .map(|adapter| (tab.to_string(), adapter))
        } else if skip_snapshot {
            None
        } else {
            early_snapshot_target(&boot)
        };
        let Some((platform_id, adapter)) = target else {
            if self.tx.send(Ok(boot)).is_ok() {
                if let Some(ctx) = self.wake.get() {
                    ctx.request_repaint();
                }
            }
            return;
        };
        let (snap_tx, snap_rx) = mpsc::channel();
        boot.early_snapshot = Some(EarlySnapshot {
            platform_id,
            pending: Pending::from_receiver(snap_rx),
        });
        // Hand the boot payload off first so a slow launcher never delays the
        // window or blocks `poll_boot`.
        if self.tx.send(Ok(boot)).is_err() {
            return;
        }
        if let Some(ctx) = self.wake.get() {
            ctx.request_repaint();
        }
        match catch_unwind(AssertUnwindSafe(|| adapter.startup_snapshot(backend))) {
            Ok(snapshot) => {
                crate::bench::mark("snapshot_read");
                if snap_tx.send(snapshot).is_err() {
                    return;
                }
            }
            Err(_) => drop(snap_tx),
        }
        if let Some(ctx) = self.wake.get() {
            ctx.request_repaint();
        }
    }
}

impl AppModel {
    /// A scene run: the mock on `<data_dir>/<scenario>.json`, the clock
    /// pinned to the scenario's `NOW`, the stand-in desktop behind.
    #[cfg(any(test, feature = "harness"))]
    pub fn mock(ctx: &Context, setup: MockSetup) -> Result<AppModel, String> {
        // The OS override patches the scenario's spec before the mock is
        // built, so it holds for the frozen `demo` scenario too, which
        // refuses a later `set_runtime_os`.
        let file = setup.data_dir.join(format!("{}.json", setup.scenario));
        let text =
            std::fs::read_to_string(&file).map_err(|e| format!("read {}: {e}", file.display()))?;
        let mut scenario: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        if let Some(os) = &setup.os {
            scenario["spec"]["runtimeOs"] = Value::String(os.clone());
        }
        let mock = MockBackend::from_json(&scenario.to_string(), setup.repo_root.as_deref())
            .map_err(|e| format!("{}: {e}", file.display()))?;
        mock.set_streaming(setup.streaming);
        mock.set_cs2(setup.cs2.clone());
        if let Some(game) = &setup.steam_game {
            mock.run_steam_game(game);
        }
        mock.set_onboarding(setup.onboarding);
        mock.set_setup(setup.setup.clone());
        mock.set_wallpaper(
            setup
                .wallpaper
                .as_ref()
                .map(|(snapshot, ..)| snapshot.clone()),
        );
        for (command, message) in &setup.failures {
            mock.fail(command, Some(message));
        }
        for (command, args, message) in &setup.failures_once {
            mock.fail_once(command, args.clone(), message);
        }
        let mock = Arc::new(mock);
        let clock = Clock::pinned(mock.now());
        let backend: Arc<dyn Backend> = mock.clone();
        let mut model = AppModel::with_backend(ctx, backend, Some(mock), clock);
        if let Some((_, window, scale)) = &setup.wallpaper {
            model.liquid.pin_window(*window, *scale);
        }
        model.shortcuts = shortcuts::Shortcuts::mock(&setup.failures);
        if let Some(state) = &setup.update {
            model.updates = updates::Updates::scene(state)?;
        }
        model.setup = Some(setup);
        model.desktop = Some(ctx.load_texture(
            "desktop",
            crate::backdrop::render(860, 440, 2.0),
            egui::TextureOptions::LINEAR,
        ));
        Ok(model)
    }

    /// A normal run on the user's real app folders, the backend shared with
    /// the window ([`crate::window::Host`]).
    pub fn real(
        ctx: &Context,
        backend: Arc<RealBackend>,
        legacy: Option<LegacyLocalStorage>,
        early: Option<EarlyBoot>,
    ) -> AppModel {
        let real = Arc::clone(&backend);
        let marker = accshift_app::lifecycle::update_marker::path_for(real.context().as_ref());
        let backend: Arc<dyn Backend> = backend;
        let mut model = AppModel::from_backend(ctx, backend, Clock::wall(), early);
        model.real_backend = Some(real);
        model.legacy = legacy;
        model.os_reduced_motion = os_prefers_reduced_motion();
        model.updates = updates::Updates::real(Instant::now(), marker);
        model
    }

    /// Any backend; the boot payload is requested at once.
    #[cfg(any(test, feature = "harness"))]
    pub fn with_backend(
        ctx: &Context,
        backend: Arc<dyn Backend>,
        mock: Option<Arc<MockBackend>>,
        clock: Clock,
    ) -> AppModel {
        let mut model = AppModel::from_backend(ctx, backend, clock, None);
        model.mock = mock;
        model
    }

    /// The model on `backend`, its boot job the [`EarlyBoot`] when there
    /// is one.
    pub(super) fn from_backend(
        ctx: &Context,
        backend: Arc<dyn Backend>,
        clock: Clock,
        early: Option<EarlyBoot>,
    ) -> AppModel {
        let wake = ctx.clone();
        let jobs = Jobs::new(Arc::clone(&backend), 2, move || wake.request_repaint());
        let early_boot_wait = early.is_some().then_some(EARLY_BOOT_WAIT);
        let boot_job = Some(match early {
            Some(early) => {
                let _ = early.wake.set(ctx.clone());
                early.pending
            }
            None => start_boot(&jobs),
        });
        // A Chinese UI draws Han from its first frame: load those faces now
        // rather than rebuild the fonts mid frame.
        crate::ui::text::install(ctx, prefers_cjk());
        // A click hits exactly what is under the pointer: no 5 px slop.
        ctx.all_styles_mut(|style| style.interaction.interact_radius = 0.0);
        let overlay_ctx = Context::default();
        overlay_ctx.all_styles_mut(|style| style.interaction.interact_radius = 0.0);
        AppModel {
            backend,
            real_backend: None,
            #[cfg(any(test, feature = "harness"))]
            mock: None,
            #[cfg(any(test, feature = "harness"))]
            setup: None,
            jobs,
            clock,
            boot_job,
            early_boot_wait,
            early_snapshot_deadline: None,
            legacy: None,
            boot_error: None,
            booted: None,
            saves: Vec::new(),
            unsaved_toast: None,
            external_refresh: Default::default(),
            backup: super::backup_flow::BackupFlow::waking(ctx),
            ui_scale: Default::default(),
            ui_scale_live: None,
            stage_raster: ui_scale::StageRaster::Unknown,
            desktop: None,
            maximize_button: None,
            settings_panel: None,
            toasts: ToastQueue::new(),
            dialogs: AppDialogs::new(),
            menu_open_id: 0,
            submenus: Vec::new(),
            submenu_jobs: Vec::new(),
            task_jobs: Vec::new(),
            menu_switch: None,
            waiting_switch: None,
            undo: Default::default(),
            logs_job: None,
            running_game: None,
            rename_jobs: Vec::new(),
            input_mount: None,
            confirm_mount: None,
            mounts: 0,
            // The modality starts as keyboard, not mouse: a focus set by
            // code before any click shows its ring (a deep link's dialog).
            focus_visible: true,
            last_time: 0.0,
            os_reduced_motion: false,
            pin_focus: false,
            frames: 0,
            ready_marked: false,
            boot_marks: 0,
            keyboard: KeyboardController::default(),
            palette: None,
            card_focus_context: None,
            card_focus_widget: None,
            card_focus_cards: None,
            onboarding: onboarding::Onboarding::default(),
            personas: personas::PersonasState::default(),
            deep_links: deep_link::DeepLinks::started(),
            shortcuts: shortcuts::Shortcuts::default(),
            updates: updates::Updates::off(),
            liquid: wallpaper::Liquid::default(),
            overlay_ctx,
            overlay_fonts_cjk: None,
            overlay_output: None,
            overlay_active: false,
            overlay_captures: false,
            overlay_a11y: Default::default(),
        }
    }

    /// Blocks until the boot payload is in and applied. For tests and tools;
    /// a frame never waits.
    pub fn wait_boot(&mut self, ctx: &Context) -> Result<(), String> {
        if let Some(job) = self.boot_job.take() {
            let result = job
                .wait()
                .unwrap_or_else(|| Err(BackendError::new("boot job panicked")));
            self.finish_boot(ctx, result, None);
        }
        match (&self.booted, &self.boot_error) {
            (Some(_), _) => Ok(()),
            (None, Some(e)) => Err(e.clone()),
            (None, None) => Err("boot never ran".into()),
        }
    }

    pub(super) fn finish_boot(
        &mut self,
        ctx: &Context,
        result: BootResult,
        deadline: Option<Instant>,
    ) {
        #[cfg_attr(not(any(test, feature = "harness")), allow(unused_mut))]
        let Boot {
            mut payload,
            detected,
            platforms,
            platform_registry,
            theme_registry,
            early_snapshot,
        } = match result {
            Ok(boot) => boot,
            Err(error) => {
                self.boot_error = Some(error.message);
                return;
            }
        };
        #[cfg(any(test, feature = "harness"))]
        if let Some(setup) = &self.setup {
            setup.patch_stores(&mut payload.storage_snapshot.stores);
        }
        let boot_toasts = [
            migration_toast(&payload.migration),
            stores_reset_toast(&payload.recovered_stores),
        ];
        // A theme the boot could not read is read again on the next focus,
        // even when the themes folder did not change meanwhile.
        let themes_unread = payload.custom_themes_incomplete;
        let hydrated = self.hydrate(
            payload,
            &detected,
            platforms,
            platform_registry,
            theme_registry,
            early_snapshot,
        );
        let (booted, attached) = self.boot_state(ctx, hydrated);
        self.booted = Some(booted);
        // Reuse the remaining frame-0 budget for the early snapshot only when
        // it matched the opening tab.
        self.early_snapshot_deadline = attached.then_some(deadline).flatten();
        // Mark the window ready synchronously so Host::take_show sees it on
        // this same frame instead of racing the background job pool.
        if let Some(real) = &self.real_backend {
            real.boot_state().mark_ready();
        }
        if themes_unread {
            self.unsee_themes();
        }
        for toast in boot_toasts.into_iter().flatten() {
            self.toasts.push(toast, Instant::now());
        }
        // The backend's boot marks and startup event; fire and forget.
        drop(self.jobs.run(|backend| backend.finish_boot("egui", None)));
        self.onboarding.start(&self.jobs);
    }

    /// The stores from the payload's snapshot (or a legacy install's data),
    /// the platforms and registries built on the boot thread, then the
    /// first-run platform pick.
    fn hydrate(
        &mut self,
        payload: BootPayload,
        detected: &[String],
        platforms: Vec<PlatformDef>,
        platform_registry: PlatformRegistry,
        registry: ThemeRegistry,
        early_snapshot: Option<EarlySnapshot>,
    ) -> Hydrated {
        let runtime_os = RuntimeOs::parse(&payload.runtime_os);
        let legacy = self.legacy.take();
        #[cfg(any(test, feature = "harness"))]
        let is_mock = self.mock.is_some();
        #[cfg(not(any(test, feature = "harness")))]
        let is_mock = false;
        let (storage, report) = storage::initialize(
            self.backend.as_ref(),
            Some(payload.storage_snapshot),
            legacy.as_ref(),
            is_mock,
        );
        let mut store_ctx = StoreContext::shipped();
        // A descriptor still locked (the restart a restore asked for) keeps
        // the platform the stored settings name until it reads.
        store_ctx.platform_ids = platforms::store_ids(
            &platforms,
            payload.user_platforms.incomplete,
            storage.get(accshift_app::storage::CLIENT_STORE_SETTINGS),
        );
        store_ctx.theme_ids = registry.all_themes().into_iter().map(|t| t.id).collect();
        store_ctx.preferred_languages = preferred_languages();
        let mut stores = ClientStores::new(storage, store_ctx);
        let detected = enable_detected_platforms_on_first_run(
            &mut stores,
            detected,
            &platform_registry,
            runtime_os,
        );
        #[cfg(any(test, feature = "harness"))]
        if let Some(mock) = &self.mock {
            // The mock reads the live settings for its PIN gate.
            mock.set_pin_settings(&stores.settings().to_value());
        }
        Hydrated {
            runtime_os,
            stores,
            platforms,
            registry,
            platform_registry,
            user_platforms: payload.user_platforms,
            detected,
            init_error: report.load_error,
            early_snapshot,
        }
    }

    /// The UI state on the hydrated stores: the first tab, the theme, the
    /// accounts' first load, the secure screen and streamer mode. Returns
    /// whether the early snapshot was attached to the opening tab.
    fn boot_state(&self, ctx: &Context, hydrated: Hydrated) -> (Booted, bool) {
        let Hydrated {
            runtime_os,
            mut stores,
            platforms,
            registry,
            platform_registry,
            user_platforms,
            detected,
            init_error,
            early_snapshot,
        } = hydrated;
        let settings = stores.settings();
        let nav = Navigation {
            active_tab: platforms::initial_tab(
                &platforms,
                &settings.enabled_platforms,
                &settings.default_platform_id,
                runtime_os,
            ),
            ..Navigation::default()
        };
        let locale = stores.language();
        let secure = SecureScreen::new(stores.settings(), Instant::now());
        let streamer = StreamerModeController::new(stores.settings());
        let theme = compute_theme(
            &registry,
            &stores,
            runtime_os,
            self.os_reduced_motion,
            self.liquid.present(),
        );
        anim::set_motion(ctx, theme.motion);
        let panel = nav.panel_key();
        #[cfg(any(test, feature = "harness"))]
        let (app_clock, is_mock) = match &self.mock {
            Some(mock) => (accshift_app::time::Clock::mock(mock.now()), true),
            None => (accshift_app::time::Clock::system(), false),
        };
        #[cfg(not(any(test, feature = "harness")))]
        let (app_clock, is_mock) = (accshift_app::time::Clock::system(), false);
        let (accounts, attached) = Accounts::boot(
            &self.jobs,
            &mut stores,
            platform_registry,
            &nav.active_tab,
            runtime_os,
            app_clock,
            is_mock,
            early_snapshot.map(|s| (s.platform_id, s.pending)),
        );
        let persona_controller = personas::controller(&stores);
        // One anonymous picture of the settings per launch. The telemetry
        // queue drops it unless the user agreed to usage statistics.
        let snapshot = settings_snapshot(stores.settings());
        drop(
            self.jobs
                .run(move |backend| backend.telemetry_track_settings_snapshot(&snapshot)),
        );
        (
            Booted {
                runtime_os,
                stores,
                platforms,
                registry,
                theme,
                theme_preview: None,
                locale,
                nav,
                panel,
                init_error,
                accounts,
                workspace: Workspace::new(),
                secure,
                streamer,
                user_platforms: Some(user_platforms),
                detected_platforms: detected,
                personas: persona_controller,
                bulk: Default::default(),
                bulk_mount: 0,
                bulk_key: None,
                drag_held: false,
                drag_scroll: 0.0,
                secure_mounted: false,
                secure_in_settings: false,
            },
            attached,
        )
    }
}

/// Whether the OS UI language prefers Chinese, so Han faces are loaded up front
/// instead of triggering a mid-frame font rebuild.
pub fn prefers_cjk() -> bool {
    accshift_app::i18n::detect_preferred_locale(&preferred_languages()) == Locale::Zh
}

/// The OS UI languages, most preferred first. Windows has no `LANG` in a
/// normal session, so the OS API answers there; cached once per process so
/// macOS does not spawn `defaults` multiple times during launch.
pub(super) fn preferred_languages() -> Vec<String> {
    static LANGUAGES: OnceLock<Vec<String>> = OnceLock::new();
    LANGUAGES
        .get_or_init(|| {
            let posix = ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .find_map(|var| std::env::var(var).ok().filter(|v| !v.is_empty()));
            posix
                .or_else(accshift_core::telemetry::detect_locale)
                // `fr_FR.UTF-8` reads as `fr-FR`.
                .map(|v| vec![v.split('.').next().unwrap_or("").replace('_', "-")])
                .unwrap_or_default()
        })
        .clone()
}

/// Whether Windows turned client-area animations off, which asks for
/// reduced motion.
#[cfg(windows)]
fn os_prefers_reduced_motion() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut on: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL into `on`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut on as *mut i32 as *mut _,
            0,
        )
    };
    ok != 0 && on == 0
}

#[cfg(not(windows))]
fn os_prefers_reduced_motion() -> bool {
    false
}
