//! The end of a restore holds only once the journal says so on disk.

use super::*;
use std::sync::Mutex;

/// Nothing can replace or delete the journal until this drops.
struct Locked {
    #[cfg(windows)]
    _file: fs::File,
    #[cfg(unix)]
    folder: PathBuf,
}

impl Locked {
    #[cfg(windows)]
    fn new(journal: &Path) -> Self {
        Self {
            _file: super::captures::hold(journal),
        }
    }

    #[cfg(unix)]
    fn new(journal: &Path) -> Self {
        let folder = journal.parent().unwrap().to_path_buf();
        set_mode(&folder, 0o500);
        Self { folder }
    }
}

#[cfg(unix)]
impl Drop for Locked {
    fn drop(&mut self) {
        set_mode(&self.folder, 0o700);
    }
}

#[cfg(unix)]
fn set_mode(folder: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
}

// Regression: the restore counted as done without its journal saying so. The
// outgoing session's copies were deleted, and the next pass named its account
// over the incoming session.
#[test]
fn a_restore_whose_end_cannot_be_written_is_undone() {
    let _config = config_guard();
    let root = scratch("journal-locked");
    let live = root.join("live");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&live);
    seed_live_session(&live, b"aaaa1111");
    // Stored as 1.0 did, in clear: no keyring to ask for a key.
    seed_live_session(
        &service.snapshot_root(&ctx, "bbbb2222").unwrap(),
        b"bbbb2222",
    );
    for id in ["aaaa1111", "bbbb2222"] {
        config_bridge::touch_account(&ctx, "gog", id, 1).unwrap();
    }
    config_bridge::set_current_account(&ctx, "gog", "aaaa1111").unwrap();
    let journal = service.journal_path(&ctx).unwrap();

    let locked: std::sync::Arc<Mutex<Option<Locked>>> = std::sync::Arc::default();
    let (lock, path) = (locked.clone(), journal.clone());
    // Two items, then the account recorded: what is left is to say so.
    *service.probes.at_restore_step.lock().unwrap() = Some(Box::new(move |step| {
        if step == 3 {
            *lock.lock().unwrap() = Some(Locked::new(&path));
        }
    }));
    let restored = service.restore_snapshot(&ctx, "bbbb2222");
    *service.probes.at_restore_step.lock().unwrap() = None;

    let owner = || {
        let token = live.join("auth").join("nested").join("token.bin");
        let files = [live.join("session.json"), token];
        let [session, token] = files.map(|path| fs::read_to_string(path).unwrap_or_default());
        let named = config_bridge::current_account(&ctx, "gog").unwrap_or_default();
        [session, token, named]
    };
    assert!(restored.is_err());
    assert_eq!(owner(), ["aaaa1111"; 3]);

    drop(locked.lock().unwrap().take());
    service.settle_at_startup(&ctx).unwrap();
    assert_eq!(owner(), ["aaaa1111"; 3]);
    assert!(!journal.exists());
    let _ = fs::remove_dir_all(&root);
}

// Regression: a journal cut halfway through a copy is dropped, and with it the
// undo it asked for. A finished one asks for nothing.
#[test]
fn only_a_finished_journal_is_copied_over() {
    let root = scratch("journal-copied");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&root.join("live"));
    let mut journal =
        journal::RestoreJournal::new("gog", "bbbb2222", None, false, Vec::new(), Vec::new());
    service.write_journal(&ctx, &journal).unwrap();
    let path = service.journal_path(&ctx).unwrap();
    let before = fs::read(&path).unwrap();

    crate::storage::force_rename_failures(true);
    let asking = service.write_journal(&ctx, &journal);
    let kept = fs::read(&path).unwrap();
    let finished = service.mark_done(&ctx, &mut journal);
    crate::storage::force_rename_failures(false);

    assert!(asking.is_err());
    assert_eq!(kept, before);
    assert!(finished.is_ok());
    assert_ne!(fs::read(&path).unwrap(), before);
    let _ = fs::remove_dir_all(&root);
}

// Regression: a finished journal may still say that nobody knows whose session
// is live, and nothing else does.
#[test]
fn a_finished_journal_that_tells_of_a_doubt_is_never_copied_over() {
    let root = scratch("journal-doubt");
    let ctx = TempCtx { root: root.clone() };
    let service = service(&root.join("live"));
    let mut journal =
        journal::RestoreJournal::new("gog", "bbbb2222", None, true, Vec::new(), Vec::new());
    service.mark_done(&ctx, &mut journal).unwrap();
    let path = service.journal_path(&ctx).unwrap();
    let before = fs::read(&path).unwrap();

    journal.steps.push(restore::Undo::File {
        live: root.join("live").join("session.json"),
        backup: None,
    });
    crate::storage::force_rename_failures(true);
    let written = service.write_journal(&ctx, &journal);
    crate::storage::force_rename_failures(false);

    assert!(written.is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    let _ = fs::remove_dir_all(&root);
}

// Regression: the doubt a cut left could not be written, and the account the
// launcher names was believed over a session that may be two.
#[test]
fn nobody_is_named_when_the_doubt_cannot_be_written() {
    let _config = config_guard();
    let root = scratch("journal-doubt-unwritten");
    let ctx = TempCtx { root: root.clone() };
    let live = root.join("live");
    let json = hook_fixture(&live).replace(r#""current": "config""#, r#""current": "identity""#);
    let service = DescriptorService::new(
        Descriptor::parse("test", &json).unwrap(),
        DescriptorOrigin::Embedded,
    );
    seed_store(&live, SNOWFLAKE, None);
    assert_eq!(service.current_account_id(&ctx).as_deref(), Some(SNOWFLAKE));

    // Nothing the restore knows of is there: the launcher was used since.
    let places = vec![journal::Place::Path {
        live: live.join("Local Storage").join("leveldb"),
        known: Vec::new(),
    }];
    let journal =
        journal::RestoreJournal::new("discord", "bbbb2222", None, false, Vec::new(), places);
    service.write_journal(&ctx, &journal).unwrap();
    crate::storage::force_rename_failures(true);
    let settled = service.settle_at_startup(&ctx);
    crate::storage::force_rename_failures(false);

    assert!(settled.is_err());
    assert_eq!(service.current_account_id(&ctx), None);
    let _ = fs::remove_dir_all(&root);
}

// Regression: an undo was held to the roots by the item it puts back, not by
// the copy it takes or deletes.
#[test]
fn a_journal_touches_no_copy_a_restore_did_not_make() {
    let _config = config_guard();
    let root = scratch("journal-copies");
    let ctx = TempCtx { root: root.clone() };
    let live = root.join("live");
    let service = service(&live);
    seed_live_session(&live, b"aaaa1111");
    let elsewhere = root.join("elsewhere.json");
    fs::write(&elsewhere, b"not ours").unwrap();
    let session = live.join("session.json");
    let ours = live.join("session.json.accshift-restore-old-2");

    for done in [false, true] {
        fs::write(&ours, b"ours").unwrap();
        let mut journal =
            journal::RestoreJournal::new("gog", "bbbb2222", None, false, Vec::new(), Vec::new());
        journal.done = done;
        for backup in [&elsewhere, &live.join("other.json"), &ours] {
            journal.steps.push(restore::Undo::File {
                live: session.clone(),
                backup: Some(backup.clone()),
            });
        }
        service.write_journal(&ctx, &journal).unwrap();
        service.settle_at_startup(&ctx).unwrap();
        let expected: &[u8] = if done { b"aaaa1111" } else { b"ours" };
        assert_eq!(fs::read(&elsewhere).unwrap(), b"not ours");
        assert_eq!(fs::read(&session).unwrap(), expected, "done: {done}");
        assert!(!ours.exists());
        seed_live_session(&live, b"aaaa1111");
    }
    let _ = fs::remove_dir_all(&root);
}
