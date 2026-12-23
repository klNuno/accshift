//! Store writes: the debounced saves through the job pool each frame, the
//! toast that says they keep failing, and the blocking flush on close.

use std::time::{Duration, Instant};

use accshift_app::accounts::{Toast, ToastKind};
use accshift_app::error::BackendError;
use accshift_app::i18n::translate;
use accshift_app::jobs::Poll;
use accshift_app::real::{CLOSE_LOCK_TIMEOUT, LOCK_TIMEOUT};
use accshift_app::storage::{persist, StoreId};
use accshift_app::text::Text;
use egui::Context;

use super::AppModel;

/// The failed writes in a row before the user is told. The fourth comes
/// about 22 s after an edit a running switch holds back, past the slowest
/// launcher shutdown, and 14 s after one the disk refuses.
const FAILURES_BEFORE_TOAST: u32 = 4;

impl AppModel {
    /// The app state written while the window stays up (an update install,
    /// a restart): the pending UI scale, the settings panel's debounced
    /// save, the saves in flight, then every store write still queued,
    /// blocking. The error names each store that could not be written; it
    /// stays owed to disk.
    pub fn flush_app_state(&mut self) -> Result<(), String> {
        self.flush_stores(LOCK_TIMEOUT)
    }

    /// [`Self::flush_app_state`] for a window already hidden: a switch still
    /// running gets the time to end, since nothing writes the edits after
    /// this.
    pub fn flush_on_close(&mut self) -> Result<(), String> {
        self.flush_stores(CLOSE_LOCK_TIMEOUT)
    }

    /// `lock_wait`: how long the accounts still to forget, then the queued
    /// writes, wait for a running operation, all together.
    pub(super) fn flush_stores(&mut self, lock_wait: Duration) -> Result<(), String> {
        self.flush_ui_scale();
        self.flush_settings(Instant::now());
        self.settle_backup_on_close();
        let until = Instant::now() + lock_wait;
        self.finish_forgets(lock_wait);
        let Some(b) = self.booted.as_mut() else {
            return Ok(());
        };
        // One that fails is queued again, for the writes below.
        for (id, pending) in self.saves.drain(..) {
            let result = pending
                .wait()
                .unwrap_or_else(|| Err(BackendError::new("job panicked")));
            b.stores.finish_save(id, &result);
        }
        let saves = b.stores.take_all_saves();
        if saves.is_empty() {
            return Ok(());
        }
        // Taken once for every write, which nest in it on this thread:
        // each would otherwise wait for the running operation in turn.
        let lock = self
            .real_backend
            .as_ref()
            .map(|real| {
                let left = until.saturating_duration_since(Instant::now());
                accshift_core::lock::acquire_exclusive(&**real.context(), left)
            })
            .transpose()
            .map_err(|error| BackendError::new(error.to_string()));
        let mut failures = Vec::new();
        for save in saves {
            let result = match &lock {
                Ok(_) => persist(&*self.backend, &save),
                Err(error) => Err(error.clone()),
            };
            if let Err(error) = &result {
                failures.push(format!("{}: {error}", save.store_id));
            }
            b.stores.finish_save(save.store_id, &result);
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    /// Writes the UI scale a shortcut changed and the debounce has not saved
    /// yet into the settings.
    fn flush_ui_scale(&mut self) {
        let live = self.ui_scale_live;
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        let stored = b.stores.settings().ui_scale_percent;
        let Some(value) = self.ui_scale.destroy(live.unwrap_or(stored)) else {
            return;
        };
        if stored == value {
            return;
        }
        let mut next = b.stores.settings().clone();
        next.ui_scale_percent = value;
        b.stores.save_settings(&next);
    }

    /// Saves the stores asked for, through the job pool, and wakes the UI
    /// for the next debounced write: without input nothing else draws a frame
    /// at its deadline, and the change would wait for the next mouse move.
    pub(super) fn pump_saves(&mut self, ctx: &Context) {
        let panel_deadline = self.settings_panel_deadline();
        let Some(b) = self.booted.as_mut() else {
            return;
        };
        // Written on the first frame the lock screen is gone.
        if !b.secure.is_pin_locked() {
            b.stores.storage_mut().resume_locked_saves();
        }
        let now = Instant::now();
        let next = [b.stores.next_save_due(), panel_deadline]
            .into_iter()
            .flatten()
            .filter(|due| *due > now)
            .min();
        if let Some(due) = next {
            ctx.request_repaint_after(due.saturating_duration_since(now));
        }
        // A backup under way holds every new write until it is over.
        let due = if self.backup.holds_writes() {
            Vec::new()
        } else {
            b.stores.take_due_saves(now)
        };
        for save in due {
            let store_id = save.store_id;
            let pending = self
                .jobs
                .run(move |backend| backend.save_client_storage_store(store_id, &save.value));
            self.saves.push((store_id, pending));
        }
        let mut reported = false;
        let mut failed: Vec<(StoreId, BackendError)> = Vec::new();
        self.saves.retain_mut(|(id, pending)| {
            let result = match pending.poll() {
                Poll::Waiting => return true,
                Poll::Ready(result) => result,
                // A job that died is a failed write: its store is freed.
                Poll::Gone => Err(BackendError::new("job panicked")),
            };
            if let Err(error) = &result {
                self.backup.save_failed(error);
                // The backend holds a lock this window may not show yet.
                if error.is_pin_locked() {
                    b.secure.handle_backend_locked();
                }
                // Once for a write that keeps failing the same way.
                if b.stores.storage().save_error(id) != Some(error) {
                    failed.push((*id, error.clone()));
                }
            }
            b.stores.finish_save(id, &result);
            reported = true;
            false
        });
        // The job's wake brought this frame and is spent. A write that ends
        // frees its store, whose next write the timed repaint above left
        // out and may be due already, and a backup's drain ran earlier in
        // this frame: without one more frame both wait for the next input.
        if reported {
            ctx.request_repaint();
        }
        for (store_id, error) in failed {
            self.log_failed_save(store_id, error);
        }
        self.sync_unsaved_toast();
    }

    fn log_failed_save(&self, store_id: StoreId, error: BackendError) {
        let details =
            serde_json::json!({ "storeId": store_id, "error": error.message }).to_string();
        drop(self.jobs.run(move |backend| {
            backend.log_app_event(
                "error",
                "frontend.storage",
                "Failed to save client storage store",
                Some(&details),
            )
        }));
    }

    /// The one toast up while writes keep failing: why, until they land. A
    /// dismissed one comes back only for another reason.
    fn sync_unsaved_toast(&mut self) {
        let Some(b) = self.booted.as_ref() else {
            return;
        };
        let text = b
            .stores
            .storage()
            .failing_save()
            .filter(|(failures, _)| *failures >= FAILURES_BEFORE_TOAST)
            .map(|(_, error)| {
                let why = if error.is_lock_contended() {
                    translate(b.locale, "platform.setupBusy")
                } else {
                    error.message.clone()
                };
                Text::with("toast.changesNotSaved", [("error", why)])
            });
        if self.unsaved_toast == text {
            return;
        }
        if let Some(old) = self.unsaved_toast.take() {
            self.toasts.remove_text(&old);
        }
        if let Some(text) = &text {
            let toast = Toast::new(text.clone(), ToastKind::Error);
            self.toasts.push_sticky(toast, Instant::now());
        }
        self.unsaved_toast = text;
    }
}
