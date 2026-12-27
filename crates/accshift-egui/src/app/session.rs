//! The launch's session thread: the boot read while the window builds.

use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use accshift_app::legacy_web_storage::LegacyRead;
use accshift_app::real::RealBackend;
use accshift_core::config::{self, SavedWindow};

use super::boot::{early_boot, EarlyBoot};

/// What [`start`] hands the window and the model.
pub struct Session {
    /// The saved window geometry.
    pub saved: SavedWindow,
    /// The boot result, for [`super::AppModel::real`].
    pub early: EarlyBoot,
    /// The legacy web storage read, sent once the config is migrated.
    pub legacy: mpsc::Receiver<Option<LegacyRead>>,
    /// The thread, joined before the process ends: the boot may be
    /// migrating the config.
    pub thread: JoinHandle<()>,
}

/// Reads the saved window geometry, then starts the session thread:
/// `before_boot` (the legacy web storage read, the log session), the
/// migration of a pre-1.0 config, then the boot payload.
///
/// Nothing may read the config while it migrates into two files: a read
/// between the writes, or between the split files' absence and the legacy
/// file's, gets the defaults. The geometry is therefore read before the
/// thread starts, and [`Session::legacy`] only arrives once the migration
/// is over: what waits for it (the telemetry consent, then the maintenance
/// and its config lock) reads the migrated config.
pub fn start(
    backend: &Arc<RealBackend>,
    before_boot: impl FnOnce(&RealBackend) -> Option<LegacyRead> + Send + 'static,
) -> Session {
    start_with(backend, before_boot, |_| {})
}

/// Like [`start`], keeping startup ordering on one helper thread while
/// overlapping the window creation:
/// 1. `read_legacy` (before the panic hook is installed) and
///    `migrate_config_early` run first so nothing reads the config
///    mid-migration.
/// 2. `after_migrate` (log session, panic hook, telemetry, URL schemes,
///    keyring index and maintenance) runs next, then [`Session::legacy`] is
///    sent so the UI thread can build the model once the window exists.
/// 3. The boot payload and opening tab's startup snapshot follow on the same
///    thread so the launch keeps at most two helper threads running at once.
pub fn start_with(
    backend: &Arc<RealBackend>,
    read_legacy: impl FnOnce(&RealBackend) -> Option<LegacyRead> + Send + 'static,
    after_migrate: impl FnOnce(&RealBackend) + Send + 'static,
) -> Session {
    let saved = config::load_window(backend.context().as_ref());
    let (early, task) = early_boot();
    let (tx, legacy) = mpsc::channel();
    let backend = Arc::clone(backend);
    let thread = std::thread::spawn(move || {
        let legacy = read_legacy(&backend);
        let skip_snapshot = legacy_has_settings(legacy.as_ref());
        crate::bench::mark("legacy_read");
        backend.migrate_config_early();
        crate::bench::mark("migrated");
        // A panic here is the hook's to log: the boot must still run.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| after_migrate(&backend)));
        let _ = tx.send(legacy);
        crate::bench::mark("session_begun");
        task.run_with(backend.as_ref(), skip_snapshot);
    });
    Session {
        saved,
        early,
        legacy,
        thread,
    }
}

/// True only when the legacy WebView read actually carries a settings store
/// that could change the opening tab after migration.
pub(crate) fn legacy_has_settings(legacy: Option<&LegacyRead>) -> bool {
    legacy.is_some_and(|read| {
        accshift_app::storage::read_legacy_value(
            accshift_app::storage::CLIENT_STORE_SETTINGS,
            &read.storage,
        )
        .is_some()
    })
}
