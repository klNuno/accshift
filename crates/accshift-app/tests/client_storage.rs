//! The client storage layer. The debounce and the writes in flight are
//! explicit steps: a write is
//! pending until `take_*_saves` hands it out, in flight until `finish_save`.

use accshift_app::mock::MockBackend;
use accshift_app::storage::{
    initialize, ClientStorage, LegacyLocalStorage, CLIENT_STORE_FOLDERS, CLIENT_STORE_SETTINGS,
    CLIENT_STORE_STEAM_PROFILE_CACHE, SAVE_DEBOUNCE,
};
use accshift_app::types::{ClientStorageSnapshot, StorageManifest};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn manifest(entries: &[(&str, &str)]) -> StorageManifest {
    StorageManifest {
        schema_version: 1,
        stores: entries
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    }
}

fn snapshot(entries: &[(&str, &str)], stores: Value) -> ClientStorageSnapshot {
    ClientStorageSnapshot {
        manifest: manifest(entries),
        stores: serde_json::from_value(stores).unwrap(),
    }
}

/// Every store `{}`, so nothing looks missing.
fn booted() -> ClientStorage {
    let stores: BTreeMap<String, Value> = accshift_app::storage::CLIENT_STORE_IDS
        .iter()
        .map(|id| (id.to_string(), json!({})))
        .collect();
    ClientStorage::from_snapshot(ClientStorageSnapshot {
        manifest: manifest(&[]),
        stores,
    })
}

fn later() -> Instant {
    Instant::now() + SAVE_DEBOUNCE + Duration::from_millis(1)
}

// ------------------------------------------------------------ flushing pending saves

#[test]
fn debounces_a_save_instead_of_persisting_immediately() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "a": 1 }));
    assert_eq!(storage.get(CLIENT_STORE_FOLDERS), Some(&json!({ "a": 1 })));
    assert!(storage.take_due_saves(Instant::now()).is_empty());
    assert!(storage.has_pending_save(CLIENT_STORE_FOLDERS));
}

#[test]
fn flush_persists_pending_stores_immediately_and_cancels_the_timer() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["x"] }));
    let saves = storage.take_all_saves();
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].store_id, CLIENT_STORE_FOLDERS);
    assert_eq!(saves[0].value, json!({ "folders": ["x"] }));
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(None));
    // The debounce is gone: past it, nothing more is due.
    assert!(storage
        .take_due_saves(later() + Duration::from_secs(1))
        .is_empty());
}

#[test]
fn flush_is_a_no_op_when_nothing_is_pending() {
    let mut storage = booted();
    assert!(storage.take_all_saves().is_empty());
    assert!(!storage.has_unsaved());
}

#[test]
fn flush_waits_for_a_save_already_started_by_the_timer() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["slow"] }));
    let started = storage.take_due_saves(later());
    assert_eq!(started.len(), 1);
    // Flushing hands out nothing new while that save is in flight, and the
    // storage still owes it to disk.
    assert!(storage.take_all_saves().is_empty());
    assert!(storage.has_unsaved());
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(None));
    assert!(!storage.has_unsaved());
}

#[test]
fn marks_its_own_write_as_seen_so_the_next_focus_finds_no_change() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["x"] }));
    for save in storage.take_all_saves() {
        storage.finish_save(save.store_id, &Ok(Some("file:42:4242".to_string())));
    }
    let next = manifest(&[(CLIENT_STORE_FOLDERS, "file:42:4242")]);
    assert_eq!(storage.begin_refresh(&next), None);
}

// ------------------------------------------------------------ external refresh

/// Both stores recorded as seen.
fn seen() -> ClientStorage {
    let mut storage = booted();
    storage.replace_manifest(manifest(&[
        (CLIENT_STORE_FOLDERS, "seen"),
        (CLIENT_STORE_SETTINGS, "seen"),
    ]));
    storage
}

fn refresh(
    storage: &mut ClientStorage,
    next: &[(&str, &str)],
    snap: ClientStorageSnapshot,
) -> Vec<String> {
    match storage.begin_refresh(&manifest(next)) {
        None => Vec::new(),
        Some(plan) if !plan.needs_snapshot() => plan.other_targets,
        Some(plan) => storage.finish_refresh(plan, snap),
    }
}

#[test]
fn keeps_an_edit_still_in_the_save_debounce_and_saves_it_afterwards() {
    let mut storage = seen();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["local"] }));
    let external = [
        (CLIENT_STORE_FOLDERS, "external"),
        (CLIENT_STORE_SETTINGS, "seen"),
    ];
    refresh(
        &mut storage,
        &external,
        snapshot(
            &external,
            json!({ CLIENT_STORE_FOLDERS: { "folders": ["external"] } }),
        ),
    );
    assert_eq!(
        storage.get(CLIENT_STORE_FOLDERS),
        Some(&json!({ "folders": ["local"] }))
    );
    let saves = storage.take_due_saves(later());
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].value, json!({ "folders": ["local"] }));
}

#[test]
fn a_snapshot_already_loading_does_not_replace_a_save_that_finished() {
    let mut storage = seen();
    let external = [
        (CLIENT_STORE_FOLDERS, "external"),
        (CLIENT_STORE_SETTINGS, "seen"),
    ];
    let plan = storage.begin_refresh(&manifest(&external)).expect("plan");
    // While the snapshot is in flight, the user edits and the save lands.
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["local"] }));
    let saves = storage.take_due_saves(later());
    assert_eq!(saves[0].value, json!({ "folders": ["local"] }));
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(Some("local:1".to_string())));
    storage.finish_refresh(
        plan,
        snapshot(
            &external,
            json!({ CLIENT_STORE_FOLDERS: { "folders": ["stale"] } }),
        ),
    );
    assert_eq!(
        storage.get(CLIENT_STORE_FOLDERS),
        Some(&json!({ "folders": ["local"] }))
    );
}

#[test]
fn keeps_an_edit_whose_save_is_still_in_flight() {
    let mut storage = seen();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["local"] }));
    assert_eq!(storage.take_due_saves(later()).len(), 1);
    let external = [
        (CLIENT_STORE_FOLDERS, "external"),
        (CLIENT_STORE_SETTINGS, "seen"),
    ];
    refresh(
        &mut storage,
        &external,
        snapshot(
            &external,
            json!({ CLIENT_STORE_FOLDERS: { "folders": ["external"] } }),
        ),
    );
    assert_eq!(
        storage.get(CLIENT_STORE_FOLDERS),
        Some(&json!({ "folders": ["local"] }))
    );
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(Some("local:slow".to_string())));
}

#[test]
fn still_applies_external_changes_to_stores_with_no_pending_save() {
    let mut storage = seen();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["local"] }));
    let external = [
        (CLIENT_STORE_FOLDERS, "external"),
        (CLIENT_STORE_SETTINGS, "external"),
    ];
    let changed = refresh(
        &mut storage,
        &external,
        snapshot(
            &external,
            json!({
                CLIENT_STORE_FOLDERS: { "folders": ["external"] },
                CLIENT_STORE_SETTINGS: { "language": "fr" },
            }),
        ),
    );
    assert_eq!(changed, [CLIENT_STORE_SETTINGS]);
    assert_eq!(
        storage.get(CLIENT_STORE_SETTINGS),
        Some(&json!({ "language": "fr" }))
    );
    assert_eq!(
        storage.get(CLIENT_STORE_FOLDERS),
        Some(&json!({ "folders": ["local"] }))
    );
}

#[test]
fn does_not_mark_a_store_as_seen_when_it_changed_after_the_manifest_read() {
    let mut storage = seen();
    let first = [
        (CLIENT_STORE_FOLDERS, "external"),
        (CLIENT_STORE_SETTINGS, "seen"),
    ];
    let later_manifest = [
        (CLIENT_STORE_FOLDERS, "external"),
        (CLIENT_STORE_SETTINGS, "later"),
    ];
    let stores = json!({
        CLIENT_STORE_FOLDERS: { "folders": ["external"] },
        CLIENT_STORE_SETTINGS: { "language": "de" },
    });
    let changed = refresh(
        &mut storage,
        &first,
        snapshot(&later_manifest, stores.clone()),
    );
    assert_eq!(changed, [CLIENT_STORE_FOLDERS]);
    let changed = refresh(
        &mut storage,
        &later_manifest,
        snapshot(&later_manifest, stores),
    );
    assert_eq!(changed, [CLIENT_STORE_SETTINGS]);
    assert_eq!(
        storage.get(CLIENT_STORE_SETTINGS),
        Some(&json!({ "language": "de" }))
    );
}

// ------------------------------------------------------------ store revisions

#[test]
fn a_write_changes_its_own_store_revision_only() {
    // No listeners: a reader compares revisions.
    let mut storage = booted();
    let settings = storage.revision(CLIENT_STORE_SETTINGS);
    storage.set(CLIENT_STORE_FOLDERS, json!({ "a": 1 }));
    assert_eq!(storage.revision(CLIENT_STORE_SETTINGS), settings);
    storage.set(CLIENT_STORE_SETTINGS, json!({ "uiScalePercent": 110 }));
    assert_eq!(storage.revision(CLIENT_STORE_SETTINGS), settings + 1);
}

// ------------------------------------------------------------ legacy migration

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn mock() -> MockBackend {
    MockBackend::load(&MockBackend::data_dir(&repo_root()), "empty", None).unwrap()
}

fn legacy() -> LegacyLocalStorage {
    BTreeMap::from([(
        "accshift_folders".to_string(),
        json!({ "folders": [{ "id": "real", "name": "Real folder" }] }).to_string(),
    )])
}

/// No store at all: every store is a migration candidate.
fn empty_snapshot() -> ClientStorageSnapshot {
    snapshot(&[], json!({}))
}

#[test]
fn migrates_legacy_keys_against_the_real_backend() {
    let (storage, report) = initialize(&mock(), Some(empty_snapshot()), Some(&legacy()), false);
    assert_eq!(
        storage.get(CLIENT_STORE_FOLDERS),
        Some(&json!({ "folders": [{ "id": "real", "name": "Real folder" }] }))
    );
    assert_eq!(report.migrated, [CLIENT_STORE_FOLDERS]);
    assert!(!storage.has_unsaved());
}

#[test]
fn leaves_the_store_files_alone_when_the_snapshot_cannot_be_read() {
    let backend = mock();
    assert!(backend.fail(
        "load_client_storage_snapshot",
        Some("Could not parse JSON folders.json")
    ));
    let (storage, report) = initialize(&backend, None, Some(&legacy()), false);
    assert!(report.load_error.is_some());
    assert!(report.migrated.is_empty());
    assert_eq!(storage.get(CLIENT_STORE_FOLDERS), None);
    assert!(!storage.has_unsaved());
}

#[test]
fn never_reads_legacy_keys_under_the_mock_backend() {
    let (storage, report) = initialize(&mock(), Some(empty_snapshot()), Some(&legacy()), true);
    assert!(report.migrated.is_empty());
    assert_eq!(storage.get(CLIENT_STORE_FOLDERS), None);
    assert!(!storage.has_unsaved());
}

#[test]
fn refresh_blocking_reads_through_the_backend() {
    // The empty scenario's manifest has no entry, so a storage that recorded
    // one sees it as removed and reloads that store from the snapshot.
    let backend = mock();
    let mut storage = booted();
    storage.replace_manifest(manifest(&[(CLIENT_STORE_FOLDERS, "old")]));
    let changed = storage.refresh_blocking(&backend).unwrap();
    assert_eq!(changed, [CLIENT_STORE_FOLDERS]);
    assert_eq!(
        storage.get(CLIENT_STORE_FOLDERS),
        Some(&json!({ "version": 1, "folders": [], "itemOrder": {} }))
    );
    assert_eq!(
        storage.refresh_blocking(&backend).unwrap(),
        Vec::<String>::new()
    );
}

// ------------------------------------------------------------ failed writes

fn disk_full() -> accshift_app::BackendResult<Option<String>> {
    Err("There is not enough space on the disk".into())
}

#[test]
fn a_failed_write_is_handed_out_again_after_a_delay() {
    // Regression: the store left the queue, so the edit was on screen until
    // the close and gone at the next launch.
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["kept"] }));
    assert_eq!(storage.take_due_saves(later()).len(), 1);
    storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    assert!(storage.has_unsaved(), "the failed write was dropped");
    assert!(storage.take_due_saves(later()).is_empty(), "no delay");
    let due = storage.next_save_due().expect("a retry is planned");
    let saves = storage.take_due_saves(due);
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].value, json!({ "folders": ["kept"] }));
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(None));
    assert!(!storage.has_unsaved());
}

#[test]
fn each_failed_write_waits_longer_than_the_last_up_to_a_cap() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["kept"] }));
    let mut due = later();
    let mut waits = Vec::new();
    for _ in 0..7 {
        assert_eq!(storage.take_due_saves(due).len(), 1);
        let failed_at = Instant::now();
        storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
        due = storage.next_save_due().expect("a retry is planned");
        waits.push((due - failed_at).as_secs());
    }
    assert_eq!(waits, [2, 4, 8, 16, 30, 30, 30]);
    // A write that lands starts the next streak from the first delay.
    assert_eq!(storage.take_due_saves(due).len(), 1);
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(None));
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["next"] }));
    storage.take_all_saves();
    let failed_at = Instant::now();
    storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    assert_eq!((storage.next_save_due().unwrap() - failed_at).as_secs(), 2);
}

#[test]
fn a_newer_edit_wins_over_the_retry() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["old"] }));
    assert_eq!(storage.take_due_saves(later()).len(), 1);
    // Typed while the write that is about to fail still runs.
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["new"] }));
    storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    // Its own debounce stands, not the delay of the failed write.
    let saves = storage.take_due_saves(later());
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].value, json!({ "folders": ["new"] }));
    // Typed while the retry waits.
    storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["newest"] }));
    let saves = storage.take_due_saves(later());
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].value, json!({ "folders": ["newest"] }));
}

#[test]
fn the_failing_store_with_the_longest_streak_is_reported_until_it_lands() {
    let mut storage = booted();
    assert_eq!(storage.failing_save(), None);
    for _ in 0..2 {
        storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": [] }));
        storage.take_all_saves();
        storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    }
    storage.set(CLIENT_STORE_SETTINGS, json!({}));
    for save in storage.take_all_saves() {
        if save.store_id == CLIENT_STORE_SETTINGS {
            storage.finish_save(save.store_id, &Err("held by an antivirus".into()));
        }
    }
    let (failures, error) = storage.failing_save().expect("a store is failing");
    assert_eq!(failures, 2);
    assert_eq!(error.message, "There is not enough space on the disk");
    storage.finish_save(CLIENT_STORE_FOLDERS, &Ok(None));
    let (failures, error) = storage.failing_save().expect("settings still fail");
    assert_eq!(failures, 1);
    assert_eq!(error.message, "held by an antivirus");
}

#[test]
fn a_cache_the_app_fills_is_retried_without_being_reported() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_STEAM_PROFILE_CACHE, json!({}));
    storage.take_all_saves();
    storage.finish_save(CLIENT_STORE_STEAM_PROFILE_CACHE, &disk_full());
    assert!(storage.has_pending_save(CLIENT_STORE_STEAM_PROFILE_CACHE));
    assert_eq!(storage.failing_save(), None);
}

#[test]
fn a_write_the_pin_lock_refused_waits_for_the_unlock() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_SETTINGS, json!({ "pinEnabled": false }));
    storage.take_all_saves();
    storage.finish_save(
        CLIENT_STORE_SETTINGS,
        &Err("pin_locked: Accshift is locked.".into()),
    );
    assert!(storage.has_unsaved(), "the refused write was dropped");
    // No timer: nothing but the unlock can make it pass.
    assert_eq!(storage.next_save_due(), None);
    let much_later = Instant::now() + Duration::from_secs(3600);
    assert!(storage.take_due_saves(much_later).is_empty());
    // A lock the user knows about is not a disk that fails.
    assert_eq!(storage.failing_save(), None);

    storage.resume_locked_saves();
    let saves = storage.take_due_saves(Instant::now());
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].value, json!({ "pinEnabled": false }));
}

#[test]
fn the_last_flush_also_tries_what_failed_or_was_refused() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({}));
    storage.set(CLIENT_STORE_SETTINGS, json!({}));
    storage.take_all_saves();
    storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    storage.finish_save(CLIENT_STORE_SETTINGS, &Err("pin_locked: locked".into()));
    assert_eq!(storage.take_all_saves().len(), 2);
}

#[test]
fn a_restore_drops_the_writes_that_were_failing() {
    let mut storage = booted();
    storage.set(CLIENT_STORE_FOLDERS, json!({ "folders": ["old setup"] }));
    storage.take_all_saves();
    storage.finish_save(CLIENT_STORE_FOLDERS, &disk_full());
    storage.discard_pending_saves();
    assert!(!storage.has_unsaved());
    assert_eq!(storage.failing_save(), None);
}

#[test]
fn a_legacy_store_whose_first_write_failed_is_still_owed_to_disk() {
    let backend = mock();
    assert!(backend.fail("save_client_storage_store", Some("disk full")));
    let (mut storage, report) =
        initialize(&backend, Some(empty_snapshot()), Some(&legacy()), false);
    assert_eq!(report.failed_migrations.len(), 1);
    let saves = storage.take_all_saves();
    assert_eq!(saves.len(), 1);
    assert_eq!(
        saves[0].value,
        json!({ "folders": [{ "id": "real", "name": "Real folder" }] })
    );
}
