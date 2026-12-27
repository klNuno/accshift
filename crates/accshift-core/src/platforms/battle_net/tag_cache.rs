//! The signed-in BattleTag, read from the launcher's logs and cache.

#[allow(unused_imports)]
use super::*;

#[cfg(windows)]
pub(super) fn battle_net_cached_data_path() -> Result<PathBuf, String> {
    let local_app_data =
        env::var("LOCALAPPDATA").map_err(|_| "LOCALAPPDATA is not available".to_string())?;
    Ok(PathBuf::from(local_app_data)
        .join("Battle.net")
        .join("CachedData.db"))
}

#[cfg(windows)]
pub(super) fn latest_opened_account_id_from_logs() -> Result<Option<u64>, String> {
    let local_app_data =
        env::var("LOCALAPPDATA").map_err(|_| "LOCALAPPDATA is not available".to_string())?;
    let log_dir = PathBuf::from(local_app_data)
        .join("Battle.net")
        .join("Logs");
    if !log_dir.exists() {
        return Ok(None);
    }

    let mut newest_logs = fs::read_dir(&log_dir)
        .map_err(|e| format!("Could not read Battle.net logs {}: {e}", log_dir.display()))?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let file_name = path.file_name()?.to_str()?;
            if !file_name.starts_with("battle.net-") || !file_name.ends_with(".log") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect::<Vec<_>>();

    newest_logs.sort_by_key(|entry| std::cmp::Reverse(entry.0));

    for (_, path) in newest_logs.into_iter().take(8) {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };

        if let Some(account_id) = content.lines().rev().find_map(opened_account_id) {
            return Ok(Some(account_id));
        }
    }

    Ok(None)
}

/// The account id of a log line where the client opened an account database:
/// `Opened database at: <...>\Account\<id>\account.db`.
#[cfg(windows)]
fn opened_account_id(line: &str) -> Option<u64> {
    let needle = "Opened database at: ";
    let db_path = line[line.find(needle)? + needle.len()..].trim();
    let marker = "\\Account\\";
    let suffix = &db_path[db_path.rfind(marker)? + marker.len()..];
    let (account_id, _) = suffix.split_once("\\account.db")?;
    account_id.trim().parse().ok()
}

// The battle tag is a cosmetic label enriched from the client's SQLite login
// cache, which only exists on Windows (LOCALAPPDATA\Battle.net\CachedData.db).
// macOS has no equivalent we read, so accounts simply show without a tag until
// the user sets one; the switch itself never depends on it.
#[cfg(not(windows))]
pub(super) fn current_battle_tag_from_cache() -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(windows)]
pub(super) fn current_battle_tag_from_cache() -> Result<Option<String>, String> {
    let Some(account_id_lo) = latest_opened_account_id_from_logs()? else {
        return Ok(None);
    };

    let db_path = battle_net_cached_data_path()?;
    if !db_path.exists() {
        return Ok(None);
    }

    battle_tag_from_cache_db(&db_path, account_id_lo)
}

#[cfg(windows)]
fn battle_tag_from_cache_db(db_path: &Path, account_id_lo: u64) -> Result<Option<String>, String> {
    let connection = crate::os::winsqlite::ReadOnlyDb::open(db_path)
        .map_err(|e| format!("Could not open Battle.net cached data: {e}"))?;
    query_battle_tag(&connection, account_id_lo)
}

#[cfg(windows)]
fn query_battle_tag(
    connection: &crate::os::winsqlite::ReadOnlyDb,
    account_id_lo: u64,
) -> Result<Option<String>, String> {
    let mut statement = connection
        .prepare(
            "SELECT battle_tag
             FROM login_cache
             WHERE account_id_lo = ?1
             ORDER BY rowid DESC
             LIMIT 1",
        )
        .map_err(|e| format!("Could not query Battle.net login cache: {e}"))?;

    statement
        .bind_int64(1, account_id_lo as i64)
        .map_err(|e| format!("Could not read Battle.net login cache: {e}"))?;

    let Some(row) = statement
        .step()
        .map_err(|e| format!("Could not iterate Battle.net login cache: {e}"))?
    else {
        return Ok(None);
    };

    let Some(battle_tag) = row
        .column_text(0)
        .map_err(|e| format!("Could not decode Battle.net battle tag: {e}"))?
    else {
        return Ok(None);
    };

    let trimmed = battle_tag.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    Ok(Some(trimmed.to_string()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = env::temp_dir().join(format!(
                "accshift-tag-cache-{label}-{}-{}",
                std::process::id(),
                Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn create_login_cache_db(path: &Path) -> Connection {
        let conn = Connection::open(path).expect("create sqlite fixture");
        conn.execute(
            "CREATE TABLE login_cache (account_id_lo INTEGER, battle_tag TEXT)",
            [],
        )
        .expect("create login_cache table");
        conn
    }

    #[test]
    fn reads_latest_trimmed_utf8_tag_for_account() {
        let dir = TempDir::new("found");
        let db_path = dir.path().join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![42_i64, "OldTag#0001"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![99_i64, "Other#9999"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![42_i64, "  \u{00c9}toile#1234  "],
        )
        .unwrap();
        drop(conn);

        assert_eq!(
            battle_tag_from_cache_db(&db_path, 42).unwrap(),
            Some("\u{00c9}toile#1234".to_string())
        );
    }

    #[test]
    fn returns_none_when_account_has_no_row() {
        let dir = TempDir::new("no-row");
        let db_path = dir.path().join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![7_i64, "SomeoneElse#0007"],
        )
        .unwrap();
        drop(conn);

        assert_eq!(battle_tag_from_cache_db(&db_path, 42).unwrap(), None);
    }

    #[test]
    fn returns_error_when_table_is_missing() {
        let dir = TempDir::new("wrong-table");
        let db_path = dir.path().join("CachedData.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("CREATE TABLE unrelated (id INTEGER)", [])
            .unwrap();
        drop(conn);

        let err = battle_tag_from_cache_db(&db_path, 42).unwrap_err();
        assert!(err.contains("login_cache"), "{err}");
    }

    #[test]
    fn returns_error_when_database_is_locked() {
        let dir = TempDir::new("locked");
        let db_path = dir.path().join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![42_i64, "Locked#0042"],
        )
        .unwrap();
        // Hold an exclusive transaction so a reader hits SQLITE_BUSY.
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let db = crate::os::winsqlite::ReadOnlyDb::open_with_busy_timeout(&db_path, 50).unwrap();
        let err = query_battle_tag(&db, 42).unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("locked")
                || err.to_ascii_lowercase().contains("busy"),
            "{err}"
        );

        conn.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn waits_for_transient_lock_under_default_busy_timeout() {
        let dir = TempDir::new("busy-wait");
        let db_path = dir.path().join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![42_i64, "Waited#0042"],
        )
        .unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let reader_path = db_path.clone();
        let reader = std::thread::spawn(move || battle_tag_from_cache_db(&reader_path, 42));

        std::thread::sleep(Duration::from_millis(120));
        conn.execute_batch("COMMIT").unwrap();
        drop(conn);

        assert_eq!(
            reader.join().unwrap().unwrap(),
            Some("Waited#0042".to_string())
        );
    }

    /// Battle.net running: its last write still sits in the `-wal` file.
    #[test]
    fn reads_the_write_ahead_log_of_an_open_writer() {
        let dir = TempDir::new("wal");
        let db_path = dir.path().join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))
            .unwrap();
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![42_i64, "Fresh#0042"],
        )
        .unwrap();
        assert!(
            dir.path()
                .join("CachedData.db-wal")
                .metadata()
                .unwrap()
                .len()
                > 0
        );

        assert_eq!(
            battle_tag_from_cache_db(&db_path, 42).unwrap(),
            Some("Fresh#0042".to_string())
        );
        drop(conn);
    }

    #[test]
    fn reads_database_at_non_ascii_path() {
        let dir = TempDir::new("non-ascii");
        let nested = dir.path().join("caf\u{00e9}-\u{65e5}\u{672c}\u{8a9e}");
        fs::create_dir_all(&nested).unwrap();
        let db_path = nested.join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![55_i64, "UnicodePath#0055"],
        )
        .unwrap();
        drop(conn);

        assert_eq!(
            battle_tag_from_cache_db(&db_path, 55).unwrap(),
            Some("UnicodePath#0055".to_string())
        );
    }

    #[test]
    fn returns_none_for_null_and_blank_tags() {
        let dir = TempDir::new("null-and-blank");
        let db_path = dir.path().join("CachedData.db");
        let conn = create_login_cache_db(&db_path);
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, NULL)",
            rusqlite::params![1_i64],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![2_i64, ""],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO login_cache (account_id_lo, battle_tag) VALUES (?1, ?2)",
            rusqlite::params![3_i64, "   \t\n  "],
        )
        .unwrap();
        drop(conn);

        assert_eq!(battle_tag_from_cache_db(&db_path, 1).unwrap(), None);
        assert_eq!(battle_tag_from_cache_db(&db_path, 2).unwrap(), None);
        assert_eq!(battle_tag_from_cache_db(&db_path, 3).unwrap(), None);
    }
}
