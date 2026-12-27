//! Cross-process exclusive lock covering mutating operations.
//!
//! Both the egui GUI and the CLI take this lock before writing config, so
//! two instances can't clobber each other mid-switch. The lock is released
//! when the returned `LockGuard` is dropped.
//!
//! There is one lock file and two ways in. [`acquire_exclusive`] owns it for
//! a whole operation. [`acquire_for_write`] owns it for one write, or nests
//! inside an operation already holding it on the same thread. Who takes what:
//!
//! | Caller | Entry | Budget | When it cannot get the lock |
//! | --- | --- | --- | --- |
//! | GUI switch, forget, begin setup, Steam game launch, copy settings, browser cache, bulk edit, Riot capture, Roblox cookie add (`run_locked_blocking`) | exclusive | 2 s | "Another instance" error, or "another operation" when this process holds it |
//! | GUI setup status poll | exclusive | 2 s | reports `busy`, the next poll retries |
//! | GUI cancel setup | exclusive | 30 s | waits out a detached setup launch |
//! | Riot and Steam detached setup launch ([`with_exclusive`]) | exclusive | 30 s | the setup reports the failure |
//! | CLI switch | exclusive | 2 s | exits with "Another instance", or with "installing an update" |
//! | `config::save_config` and every `update_config` | write | 5 s | the write fails, nothing is half-written |
//! | GUI client store save (settings, folders, caches) | write | 2 s | the store stays owed to disk and is retried after 2 s, then less often |
//! | GUI last store writes at close | exclusive | 120 s | the stores not written are logged |
//! | GUI window geometry after a move | write | 120 s, off the UI thread | the next move or the close saves it |
//! | GUI window geometry at close | write | what the store writes left of their 120 s | the loss is logged |
//! | GUI last store writes before an update | exclusive | 2 s | the install fails, the stores stay owed to disk |
//! | GUI update install (Windows), held until the app exits, then [`install_under_way`] | exclusive | 2 s | the install fails, the app stays open |
//! | CLI PIN writes | write | 5 s | the command fails |
//! | Boot maintenance, per step | write | 2 s | that step is skipped and logged |
//! | Keyring GC sweep | write | 0 | the sweep is skipped until the next run |
//!
//! Writes that take no operation lock of their own (label, path, descriptor
//! install and remove) still go through `update_config`, so the config file
//! itself is never written by two processes at once.

use crate::AppContext;
use fs4::{FileExt, TryLockError};
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::marker::PhantomData;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const LOCK_FILE_NAME: &str = ".accshift.lock";

/// Written in the local data folder right before an update installs, deleted
/// by the next launch of the GUI.
pub const INSTALL_MARKER: &str = "update-install.json";

/// How long an install that never came back keeps switches out.
const INSTALL_TIME: Duration = Duration::from_secs(60);

/// Whether the Windows installer may still be running. The app's lock ends
/// with the app, before the installer closes what is left of it.
pub fn install_under_way(ctx: &dyn AppContext) -> bool {
    let written = ctx
        .app_local_data_dir()
        .ok()
        .and_then(|dir| std::fs::metadata(dir.join(INSTALL_MARKER)).ok())
        .and_then(|meta| meta.modified().ok());
    written.is_some_and(|at| at.elapsed().is_ok_and(|age| age < INSTALL_TIME))
}
const POLL_INTERVAL_MS: u64 = 50;

thread_local! {
    /// Number of `LockGuard`s currently alive **on this thread**. Lets nested
    /// config writes (e.g. `update_config` inside a switch that already holds
    /// the operation lock) skip re-acquiring the file lock, which would
    /// self-deadlock.
    ///
    /// This is deliberately thread-local rather than process-global: a switch
    /// running on one GUI job thread must not let an unrelated write on another
    /// thread nest past the file lock. Cross-thread callers see a count of 0
    /// and block on the real cross-process lock.
    static GUARDS_HELD: Cell<u32> = const { Cell::new(0) };
}

/// The lock files this process holds, whatever the thread: tells contention
/// between two operations of one app from another instance's. Locked around
/// every step on the file lock, so the two never disagree.
static HELD_HERE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn held_here() -> MutexGuard<'static, Vec<PathBuf>> {
    HELD_HERE.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another thread of this process holds the lock.
    #[error("Another accshift operation is still running")]
    Busy,

    #[error("Another accshift instance is holding the lock")]
    Contended,

    #[error("Could not open lock file: {0}")]
    Io(String),
}

/// Exclusive lock on the state directory. Released on drop.
pub struct LockGuard {
    file: File,
    path: PathBuf,
    // The nesting counter is thread-local, so acquisition and drop must happen
    // on the same thread. Making the guard !Send turns an async-thread hop into
    // a compile error instead of corrupting the counter.
    _not_send: PhantomData<Rc<()>>,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let mut held = held_here();
        if let Some(at) = held.iter().position(|p| *p == self.path) {
            held.swap_remove(at);
        }
        let _ = FileExt::unlock(&self.file);
        drop(held);
        GUARDS_HELD.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Guard returned by [`acquire_for_write`]. Either owns the file lock, or is
/// a no-op because this thread already holds it at the operation level.
pub enum WriteGuard {
    Owned(LockGuard),
    Nested,
}

/// Take the cross-process lock for a config write. If **this thread** already
/// holds the operation lock (switch/forget), the write is nested inside it
/// and protected by the outer guard, so skip the file lock instead of
/// self-deadlocking on a second handle.
///
/// A write running on a different thread (e.g. another GUI job thread
/// mid-switch) sees a thread-local count of 0 and falls through to
/// `acquire_exclusive`, blocking on the real cross-process file lock.
pub fn acquire_for_write(ctx: &dyn AppContext, timeout: Duration) -> Result<WriteGuard, LockError> {
    if GUARDS_HELD.with(|c| c.get()) > 0 {
        return Ok(WriteGuard::Nested);
    }
    acquire_exclusive(ctx, timeout).map(WriteGuard::Owned)
}

fn lock_path(ctx: &dyn AppContext) -> Result<PathBuf, LockError> {
    let dir = ctx
        .app_local_data_dir()
        .map_err(LockError::Io)?
        .join("state");
    std::fs::create_dir_all(&dir).map_err(|e| LockError::Io(e.to_string()))?;
    Ok(dir.join(LOCK_FILE_NAME))
}

/// Try to acquire the exclusive lock, polling until `timeout` elapses.
/// Returns `LockError::Contended` if another process holds it past the
/// timeout, `LockError::Busy` if this one does.
pub fn acquire_exclusive(ctx: &dyn AppContext, timeout: Duration) -> Result<LockGuard, LockError> {
    let path = lock_path(ctx)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| LockError::Io(e.to_string()))?;

    let deadline = Instant::now() + timeout;
    loop {
        let mut held = held_here();
        match FileExt::try_lock(&file) {
            Ok(()) => {
                GUARDS_HELD.with(|c| c.set(c.get() + 1));
                held.push(path.clone());
                return Ok(LockGuard {
                    file,
                    path,
                    _not_send: PhantomData,
                });
            }
            // fs4 maps "already locked" to WouldBlock; Error is a real I/O
            // failure (bad descriptor, filesystem error). Waiting on it would
            // just mislabel it as contention.
            Err(TryLockError::Error(e)) => return Err(LockError::Io(e.to_string())),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    let here = held.contains(&path);
                    return Err(if here {
                        LockError::Busy
                    } else {
                        LockError::Contended
                    });
                }
                drop(held);
                thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
            }
        }
    }
}

/// Run `f` with the cross-process lock held on this thread, and release it
/// when `f` returns.
///
/// For work a command hands to a detached task: the command's own guard is
/// dropped when the command returns, so the task has to take the lock itself
/// before it stops a launcher or deletes live files. `f` never runs when the
/// lock cannot be taken within `timeout`.
pub fn with_exclusive<T>(
    ctx: &dyn AppContext,
    timeout: Duration,
    f: impl FnOnce() -> T,
) -> Result<T, LockError> {
    let _guard = acquire_exclusive(ctx, timeout)?;
    Ok(f())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct TempCtx {
        root: crate::test_fs::TempDir,
    }

    impl AppContext for TempCtx {
        fn app_config_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.clone())
        }
        fn app_data_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.clone())
        }
        fn app_local_data_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.clone())
        }
        fn app_cache_dir(&self) -> Result<PathBuf, String> {
            Ok(self.root.clone())
        }
    }

    fn tmp_ctx(tag: &str) -> Arc<TempCtx> {
        let root = crate::test_fs::TempDir::new(format!("accshift-lock-test-{tag}"));
        Arc::new(TempCtx { root })
    }

    #[test]
    fn acquire_succeeds_when_uncontended() {
        let ctx = tmp_ctx("uncontended");
        let guard = acquire_exclusive(&*ctx, Duration::from_millis(500)).unwrap();
        drop(guard);
    }

    #[test]
    fn an_install_is_under_way_for_a_minute() {
        let ctx = tmp_ctx("install");
        assert!(!install_under_way(&*ctx));
        let marker = File::create(ctx.root.join(INSTALL_MARKER)).unwrap();
        assert!(install_under_way(&*ctx));
        let old = std::time::SystemTime::now() - INSTALL_TIME;
        marker.set_modified(old).unwrap();
        assert!(!install_under_way(&*ctx));
    }

    #[test]
    fn second_acquire_fails_while_first_is_held() {
        let ctx = tmp_ctx("contended");
        let first = acquire_exclusive(&*ctx, Duration::from_millis(500)).unwrap();
        let second = acquire_exclusive(&*ctx, Duration::from_millis(250));
        let message = second.err().unwrap().to_string();
        assert!(!message.contains("instance"), "{message}");
        drop(first);
    }

    #[test]
    fn contention_between_threads_never_names_another_instance() {
        // Regression: the file lock and the list of what this process holds
        // moved one after the other, so a thread looking in between took
        // its own app for another instance.
        let ctx = tmp_ctx("own-contention");
        let end = Instant::now() + Duration::from_secs(2);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let ctx = Arc::clone(&ctx);
                thread::spawn(move || {
                    let (mut busy, mut wrong) = (0, 0);
                    while Instant::now() < end {
                        match acquire_exclusive(&*ctx, Duration::ZERO) {
                            Err(LockError::Busy) => busy += 1,
                            Err(LockError::Contended) => wrong += 1,
                            _ => {}
                        }
                    }
                    (busy, wrong)
                })
            })
            .collect();
        let (busy, wrong) = threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .fold((0, 0), |(b, w), (busy, wrong)| (b + busy, w + wrong));
        assert!(busy > 0, "the threads never met");
        assert_eq!(
            wrong,
            0,
            "OTHER_INSTANCE: {wrong} of {} refusals",
            busy + wrong
        );
    }

    #[test]
    fn lock_released_after_guard_drop() {
        let ctx = tmp_ctx("released");
        {
            let _guard = acquire_exclusive(&*ctx, Duration::from_millis(500)).unwrap();
        }
        // Should now succeed.
        let again = acquire_exclusive(&*ctx, Duration::from_millis(500));
        assert!(again.is_ok());
    }

    #[test]
    fn nested_write_on_same_thread_skips_file_lock() {
        let ctx = tmp_ctx("nested-same");
        // Outer operation lock held by this thread.
        let _outer = acquire_exclusive(&*ctx, Duration::from_millis(500)).unwrap();
        // A config write on the same thread nests inside it instead of
        // deadlocking on a second handle.
        let nested = acquire_for_write(&*ctx, Duration::from_millis(50)).unwrap();
        assert!(matches!(nested, WriteGuard::Nested));
    }

    #[test]
    fn write_on_other_thread_does_not_nest_and_contends() {
        let ctx = tmp_ctx("nested-cross");
        // This thread holds the operation lock for the whole test.
        let _outer = acquire_exclusive(&*ctx, Duration::from_millis(500)).unwrap();

        // A write attempted on a different thread must NOT see this thread's
        // guard and must actually try to acquire the file lock, which is held,
        // so it times out as contended rather than bypassing the lock.
        let ctx2 = Arc::clone(&ctx);
        let handle = thread::spawn(move || {
            matches!(
                acquire_for_write(&*ctx2, Duration::from_millis(150)),
                Err(LockError::Busy)
            )
        });
        let result = handle.join().unwrap();
        assert!(result);
    }

    #[test]
    fn with_exclusive_does_not_run_the_work_while_another_holder_has_the_lock() {
        let ctx = tmp_ctx("with-contended");
        let _outer = acquire_exclusive(&*ctx, Duration::from_millis(500)).unwrap();

        let ctx2 = Arc::clone(&ctx);
        let (ran, result) = thread::spawn(move || {
            let mut ran = false;
            let result = with_exclusive(&*ctx2, Duration::from_millis(150), || ran = true);
            (ran, matches!(result, Err(LockError::Busy)))
        })
        .join()
        .unwrap();

        assert!(!ran, "the work ran without the lock");
        assert!(result);
    }

    #[test]
    fn with_exclusive_holds_the_lock_for_the_whole_work() {
        let ctx = tmp_ctx("with-held");
        let ctx2 = Arc::clone(&ctx);
        let contended_inside = thread::spawn(move || {
            with_exclusive(&*ctx2, Duration::from_millis(500), || {
                // A holder on another thread must be refused while the work runs.
                let ctx3 = Arc::clone(&ctx2);
                thread::spawn(move || {
                    matches!(
                        acquire_exclusive(&*ctx3, Duration::from_millis(100)),
                        Err(LockError::Busy)
                    )
                })
                .join()
                .unwrap()
            })
            .unwrap()
        })
        .join()
        .unwrap();

        assert!(contended_inside);
        // Released once the work returned.
        assert!(acquire_exclusive(&*ctx, Duration::from_millis(500)).is_ok());
    }

    #[test]
    fn write_on_other_thread_succeeds_when_uncontended() {
        let ctx = tmp_ctx("cross-uncontended");
        // No outer lock here: a write on another thread owns the file lock.
        let ctx2 = Arc::clone(&ctx);
        let handle = thread::spawn(move || {
            let guard = acquire_for_write(&*ctx2, Duration::from_millis(500)).unwrap();
            assert!(matches!(guard, WriteGuard::Owned(_)));
            // Drop here releases both the file lock and this thread's counter.
        });
        handle.join().unwrap();

        // After that thread finishes, the lock is free again.
        let again = acquire_exclusive(&*ctx, Duration::from_millis(500));
        assert!(again.is_ok());
    }
}
