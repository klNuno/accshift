//! Minimal read-only SQLite wrapper over Windows' built-in `winsqlite3.dll`.
//!
//! Windows 10 and 11 ship `winsqlite3.dll` in `System32`. Loading it at run
//! time with `LOAD_LIBRARY_SEARCH_SYSTEM32` keeps the bundled ~1 MB C SQLite
//! amalgamation out of the Windows binaries while serving the one read-only
//! query Battle.net needs.

use std::ffi::{c_char, c_int, CStr, CString};
use std::path::Path;
use std::ptr::{null, null_mut, NonNull};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{FreeLibrary, GetLastError, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

#[repr(C)]
struct Sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct Sqlite3Stmt {
    _private: [u8; 0],
}

const SQLITE_OK: c_int = 0;
const SQLITE_NULL: c_int = 5;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;

/// Matches rusqlite's `InnerConnection::open_with_flags` default busy timeout.
pub const DEFAULT_BUSY_TIMEOUT_MS: i32 = 5_000;

// `winsqlite3.h` declares every public entry point with `SQLITE_APICALL`,
// which expands to `__stdcall` on `_WIN32`. Rust's `extern "system"` matches
// `__stdcall` on x86 and the standard C ABI on x64 and ARM64.
type OpenV2Fn =
    unsafe extern "system" fn(*const c_char, *mut *mut Sqlite3, c_int, *const c_char) -> c_int;
type CloseFn = unsafe extern "system" fn(*mut Sqlite3) -> c_int;
type BusyTimeoutFn = unsafe extern "system" fn(*mut Sqlite3, c_int) -> c_int;
type PrepareV2Fn = unsafe extern "system" fn(
    *mut Sqlite3,
    *const c_char,
    c_int,
    *mut *mut Sqlite3Stmt,
    *mut *const c_char,
) -> c_int;
type BindInt64Fn = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int, i64) -> c_int;
type StepFn = unsafe extern "system" fn(*mut Sqlite3Stmt) -> c_int;
type ColumnTypeFn = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> c_int;
type ColumnTextFn = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> *const u8;
type ColumnBytesFn = unsafe extern "system" fn(*mut Sqlite3Stmt, c_int) -> c_int;
type FinalizeFn = unsafe extern "system" fn(*mut Sqlite3Stmt) -> c_int;
type ErrmsgFn = unsafe extern "system" fn(*mut Sqlite3) -> *const c_char;

struct WinSqliteApi {
    open_v2: OpenV2Fn,
    close: CloseFn,
    busy_timeout: BusyTimeoutFn,
    prepare_v2: PrepareV2Fn,
    bind_int64: BindInt64Fn,
    step: StepFn,
    column_type: ColumnTypeFn,
    column_text: ColumnTextFn,
    column_bytes: ColumnBytesFn,
    finalize: FinalizeFn,
    errmsg: ErrmsgFn,
}

static API: OnceLock<Result<WinSqliteApi, String>> = OnceLock::new();

fn api() -> Result<&'static WinSqliteApi, String> {
    API.get_or_init(|| load_dll("winsqlite3.dll"))
        .as_ref()
        .map_err(Clone::clone)
}

fn load_dll(dll_name: &str) -> Result<WinSqliteApi, String> {
    let wide: Vec<u16> = dll_name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call. Restricting the
    // search to System32 prevents DLL hijacking from the working directory or PATH.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        // SAFETY: `GetLastError` reads the calling thread's last-error slot.
        let code = unsafe { GetLastError() };
        return Err(format!(
            "Could not load {dll_name} from System32 (error {code})"
        ));
    }

    match resolve_api(module) {
        Ok(resolved) => Ok(resolved),
        Err(error) => {
            // SAFETY: `module` came from `LoadLibraryExW` and no symbols are retained.
            unsafe { FreeLibrary(module) };
            Err(error)
        }
    }
}

fn resolve_api(module: HMODULE) -> Result<WinSqliteApi, String> {
    // SAFETY: Every signature matches `winsqlite3.h` (`SQLITE_APICALL`).
    unsafe {
        Ok(WinSqliteApi {
            open_v2: resolve_symbol(module, c"sqlite3_open_v2")?,
            close: resolve_symbol(module, c"sqlite3_close")?,
            busy_timeout: resolve_symbol(module, c"sqlite3_busy_timeout")?,
            prepare_v2: resolve_symbol(module, c"sqlite3_prepare_v2")?,
            bind_int64: resolve_symbol(module, c"sqlite3_bind_int64")?,
            step: resolve_symbol(module, c"sqlite3_step")?,
            column_type: resolve_symbol(module, c"sqlite3_column_type")?,
            column_text: resolve_symbol(module, c"sqlite3_column_text")?,
            column_bytes: resolve_symbol(module, c"sqlite3_column_bytes")?,
            finalize: resolve_symbol(module, c"sqlite3_finalize")?,
            errmsg: resolve_symbol(module, c"sqlite3_errmsg")?,
        })
    }
}

/// # Safety
/// `T` must be the exact function pointer type exported under `name` by `module`.
unsafe fn resolve_symbol<T>(module: HMODULE, name: &CStr) -> Result<T, String> {
    let Some(symbol) = GetProcAddress(module, name.as_ptr().cast()) else {
        return Err(format!(
            "winsqlite3.dll is missing symbol {}",
            name.to_string_lossy()
        ));
    };
    Ok(std::mem::transmute_copy(&symbol))
}

/// A read-only SQLite connection backed by System32's `winsqlite3.dll`.
pub struct ReadOnlyDb {
    api: &'static WinSqliteApi,
    raw: NonNull<Sqlite3>,
}

impl ReadOnlyDb {
    /// Open `path` read-only with rusqlite's default 5-second busy timeout.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_busy_timeout(path, DEFAULT_BUSY_TIMEOUT_MS)
    }

    /// Open `path` read-only with an explicit busy timeout in milliseconds.
    pub fn open_with_busy_timeout(path: &Path, busy_timeout_ms: i32) -> Result<Self, String> {
        let api = api()?;
        let path_str = path
            .to_str()
            .ok_or_else(|| format!("Database path is not valid UTF-8: {}", path.display()))?;
        let c_path = CString::new(path_str)
            .map_err(|_| "Database path contains an interior NUL byte".to_string())?;

        let mut raw: *mut Sqlite3 = null_mut();
        // SAFETY: `c_path` is NUL-terminated UTF-8 and `raw` is a writable out-pointer.
        let rc = unsafe { (api.open_v2)(c_path.as_ptr(), &mut raw, SQLITE_OPEN_READONLY, null()) };
        if rc != SQLITE_OK {
            let message = error_message(api, raw, rc);
            if !raw.is_null() {
                // SQLite may still allocate a handle on open failure so errmsg works.
                // SAFETY: `raw` was returned by `sqlite3_open_v2` and is closed once here.
                unsafe { (api.close)(raw) };
            }
            return Err(message);
        }

        let raw = NonNull::new(raw)
            .ok_or_else(|| "winsqlite3 returned a null database handle".to_string())?;
        let db = Self { api, raw };

        // SAFETY: `db.raw` is an open SQLite handle; `Drop` closes it if this fails.
        let rc = unsafe { (api.busy_timeout)(db.raw.as_ptr(), busy_timeout_ms) };
        if rc != SQLITE_OK {
            return Err(db.last_error(rc));
        }

        Ok(db)
    }

    /// Prepare a single UTF-8 SQL statement against this connection.
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>, String> {
        let len = c_int::try_from(sql.len()).map_err(|_| "SQL query is too long".to_string())?;
        let mut raw: *mut Sqlite3Stmt = null_mut();
        // SAFETY: `self.raw` is open, `sql` has `len` valid UTF-8 bytes, and `raw` is writable.
        let rc = unsafe {
            (self.api.prepare_v2)(
                self.raw.as_ptr(),
                sql.as_ptr().cast(),
                len,
                &mut raw,
                null_mut(),
            )
        };
        if rc != SQLITE_OK {
            return Err(self.last_error(rc));
        }
        let raw = NonNull::new(raw)
            .ok_or_else(|| "SQL query produced no executable statement".to_string())?;
        Ok(Statement { db: self, raw })
    }

    fn last_error(&self, rc: c_int) -> String {
        error_message(self.api, self.raw.as_ptr(), rc)
    }
}

impl Drop for ReadOnlyDb {
    fn drop(&mut self) {
        // Every `Statement<'_>` borrows `&ReadOnlyDb` and is finalized before this runs.
        // SAFETY: `self.raw` is a live handle owned solely by `self`.
        unsafe { (self.api.close)(self.raw.as_ptr()) };
    }
}

/// A prepared SQLite statement finalized automatically on drop.
pub struct Statement<'db> {
    db: &'db ReadOnlyDb,
    raw: NonNull<Sqlite3Stmt>,
}

impl<'db> Statement<'db> {
    /// Bind a 64-bit signed integer to 1-based parameter `index`.
    pub fn bind_int64(&mut self, index: i32, value: i64) -> Result<(), String> {
        // SAFETY: `self.raw` is a live prepared statement.
        let rc = unsafe { (self.db.api.bind_int64)(self.raw.as_ptr(), index, value) };
        if rc != SQLITE_OK {
            return Err(self.db.last_error(rc));
        }
        Ok(())
    }

    /// Advance the statement to the next row, or `Ok(None)` when finished.
    pub fn step(&mut self) -> Result<Option<Row<'_, 'db>>, String> {
        // SAFETY: `self.raw` is a live prepared statement.
        match unsafe { (self.db.api.step)(self.raw.as_ptr()) } {
            SQLITE_ROW => Ok(Some(Row { stmt: self })),
            SQLITE_DONE => Ok(None),
            rc => Err(self.db.last_error(rc)),
        }
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` came from `sqlite3_prepare_v2` and is finalized once here.
        unsafe { (self.db.api.finalize)(self.raw.as_ptr()) };
    }
}

/// The current row of a stepped [`Statement`].
pub struct Row<'stmt, 'db> {
    stmt: &'stmt Statement<'db>,
}

impl Row<'_, '_> {
    /// Read column `col` (0-based) as UTF-8 text, or `Ok(None)` for SQL `NULL`.
    pub fn column_text(&self, col: i32) -> Result<Option<String>, String> {
        let api = self.stmt.db.api;
        let stmt = self.stmt.raw.as_ptr();
        // SAFETY: `Row` only exists while `stmt` is positioned on a `SQLITE_ROW`.
        if unsafe { (api.column_type)(stmt, col) } == SQLITE_NULL {
            return Ok(None);
        }

        // Call `sqlite3_column_text` before `sqlite3_column_bytes` so any
        // SQLite type conversion completes before measuring the UTF-8 byte length.
        // SAFETY: `stmt` is positioned on a live row.
        let ptr = unsafe { (api.column_text)(stmt, col) };
        if ptr.is_null() {
            return Err(self.stmt.db.last_error(0));
        }
        // SAFETY: `stmt` is still on the same row and `column_text` already ran.
        let len = unsafe { (api.column_bytes)(stmt, col) };
        if len < 0 {
            return Err("SQLite returned a negative column length".to_string());
        }
        if len == 0 {
            return Ok(Some(String::new()));
        }
        // SAFETY: `ptr` points to `len` readable bytes valid until the next step or finalize.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|e| format!("Invalid UTF-8 in SQLite text column: {e}"))
    }
}

fn error_message(api: &WinSqliteApi, db: *mut Sqlite3, rc: c_int) -> String {
    if !db.is_null() {
        // SAFETY: `db` is a valid SQLite handle; the returned C string stays valid until the next call on `db`.
        let ptr = unsafe { (api.errmsg)(db) };
        if !ptr.is_null() {
            // SAFETY: SQLite guarantees `sqlite3_errmsg` returns a NUL-terminated UTF-8 string.
            let msg = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
            if !msg.is_empty() {
                return msg.into_owned();
            }
        }
    }
    format!("SQLite error code {rc}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_dll_returns_an_ordinary_error() {
        let err = load_dll("accshift_missing_winsqlite3_test.dll")
            .err()
            .expect("missing DLL must fail");
        assert!(err.contains("System32"), "{err}");
    }

    #[test]
    fn system_winsqlite3_loads_all_symbols() {
        assert!(api().is_ok(), "{:?}", api().err());
    }
}
