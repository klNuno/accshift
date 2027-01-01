use crate::error::AppError;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use winreg::enums::*;
use winreg::RegKey;

use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CREATE_NO_WINDOW: u32 = 0x08000000;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A `Command` with `CREATE_NO_WINDOW`, so spawning console tools from the
/// GUI process doesn't flash a console window. Exposed as `os::hidden_command`.
pub(crate) fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Clear the inherit flag on stdin, stdout and stderr. `Command` spawns with
/// handle inheritance on, and `Stdio::inherit` duplicates what it passes, so
/// only handles a child would pick up without asking are affected.
pub(crate) fn stop_std_handle_inheritance() {
    use windows_sys::Win32::Foundation::{
        SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle takes no pointer; SetHandleInformation only
        // flips a flag on a handle this process owns, and fails harmlessly
        // on anything else.
        unsafe {
            let handle = GetStdHandle(id);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------------------
// DPAPI encryption
// ---------------------------------------------------------------------------

/// A string secret as stored in the account JSON: the DPAPI ciphertext of its
/// UTF-8 bytes, base64 encoded. A blank secret stores as an empty string.
pub fn encrypt_secret(secret: &str) -> Result<String, AppError> {
    if secret.trim().is_empty() {
        return Ok(String::new());
    }
    Ok(base64_encode(&encrypt_bytes(secret.as_bytes())?))
}

/// Reads back what [`encrypt_secret`] stored.
pub fn decrypt_secret(secret: &str) -> Result<String, AppError> {
    if secret.trim().is_empty() {
        return Ok(String::new());
    }
    let encrypted = base64_decode(secret)
        .map_err(|_| AppError::ProcessStart("Invalid base64 in encrypted secret".into()))?;
    Ok(String::from_utf8_lossy(&decrypt_bytes(&encrypted)?).into_owned())
}

/// DPAPI encrypt raw bytes. Returns encrypted bytes (no encoding).
pub fn encrypt_bytes(data: &[u8]) -> Result<Vec<u8>, AppError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    dpapi(data, "DPAPI encryption failed", |input, output| {
        // SAFETY: both blobs outlive the call; DPAPI allocates the output.
        unsafe {
            CryptProtectData(
                input,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        }
    })
}

/// DPAPI decrypt raw bytes.
pub fn decrypt_bytes(data: &[u8]) -> Result<Vec<u8>, AppError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    dpapi(data, "DPAPI decryption failed", |input, output| {
        // SAFETY: both blobs outlive the call; DPAPI allocates the output.
        unsafe {
            CryptUnprotectData(
                input,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        }
    })
}

/// Hands `data` to a CryptProtectData or CryptUnprotectData `call`, then
/// copies the output blob out and frees it with LocalFree.
fn dpapi(
    data: &[u8],
    failure: &str,
    call: impl FnOnce(&CRYPT_INTEGER_BLOB, &mut CRYPT_INTEGER_BLOB) -> i32,
) -> Result<Vec<u8>, AppError> {
    use windows_sys::Win32::Foundation::LocalFree;

    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    // SAFETY: an all-zero blob is the empty output DPAPI expects.
    let mut output_blob: CRYPT_INTEGER_BLOB = unsafe { std::mem::zeroed() };
    if call(&input_blob, &mut output_blob) == 0 {
        return Err(AppError::ProcessStart(failure.into()));
    }
    // SAFETY: on success DPAPI hands back `cbData` bytes at `pbData`, which
    // stay valid until the LocalFree below.
    let output =
        unsafe { std::slice::from_raw_parts(output_blob.pbData, output_blob.cbData as usize) }
            .to_vec();
    unsafe {
        LocalFree(output_blob.pbData as _);
    }
    Ok(output)
}

/// Windows stores the DPAPI ciphertext inline in the account JSON, there is no
/// keyring entry to remove. Provided for cross-platform parity with the
/// keyring backends; nothing to do.
pub fn delete_secret(_token: &str) -> Result<(), AppError> {
    Ok(())
}

/// See [`delete_secret`]. Inline DPAPI bytes have no external entry to remove.
pub fn delete_bytes(_token: &[u8]) -> Result<(), AppError> {
    Ok(())
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with `=` padding. Each 3-byte chunk is read as the low 24
/// bits of a word, then written as four 6-bit digits; a short last chunk
/// writes one digit per byte plus one, and pads the rest.
fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut word = [0u8; 4];
        word[1..=chunk.len()].copy_from_slice(chunk);
        let triple = u32::from_be_bytes(word);
        for digit in 0..4 {
            if digit <= chunk.len() {
                let index = (triple >> (18 - 6 * digit)) & 0x3F;
                out.push(BASE64_ALPHABET[index as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The inverse of [`base64_encode`]. Line breaks are ignored; one or two `=`
/// are accepted at the end of the very last chunk only, and anything else that
/// is not an alphabet digit is an error.
fn base64_decode(input: &str) -> Result<Vec<u8>, ()> {
    fn digit(c: u8) -> Result<u32, ()> {
        let index = BASE64_ALPHABET.iter().position(|&d| d == c).ok_or(())?;
        Ok(index as u32)
    }
    let bytes: Vec<u8> = input
        .trim()
        .bytes()
        .filter(|&b| b != b'\r' && b != b'\n')
        .collect();
    if !bytes.len().is_multiple_of(4) {
        return Err(());
    }
    let chunk_count = bytes.len() / 4;
    let mut out = Vec::with_capacity(chunk_count * 3);
    for (idx, chunk) in bytes.chunks(4).enumerate() {
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && idx + 1 != chunk_count) {
            return Err(());
        }
        let mut triple = 0u32;
        for (at, &c) in chunk[..4 - pad].iter().enumerate() {
            triple |= digit(c)? << (18 - 6 * at);
        }
        out.extend_from_slice(&triple.to_be_bytes()[1..4 - pad]);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Steam paths & registry
// ---------------------------------------------------------------------------

pub fn steam_installation_path() -> Result<PathBuf, AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let steam_key = hkcu
        .open_subkey("Software\\Valve\\Steam")
        .map_err(|e| AppError::RegistryOpen(e.to_string()))?;
    let steam_path: String = steam_key
        .get_value("SteamPath")
        .map_err(|e| AppError::RegistryRead(e.to_string()))?;
    Ok(PathBuf::from(steam_path))
}

pub fn steam_executable_name() -> &'static str {
    "steam.exe"
}

pub fn steam_process_name() -> &'static str {
    "steam.exe"
}

pub fn steam_web_helper_process_name() -> &'static str {
    "steamwebhelper.exe"
}

pub fn steam_htmlcache_path() -> Result<PathBuf, AppError> {
    let local_app_data = std::env::var("LOCALAPPDATA")
        .map_err(|e| AppError::FileRead(format!("Could not resolve LOCALAPPDATA: {e}")))?;
    Ok(PathBuf::from(local_app_data)
        .join("Steam")
        .join("htmlcache"))
}

pub fn set_auto_login_user(username: &str) -> Result<(), AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let steam_key = hkcu
        .open_subkey_with_flags("Software\\Valve\\Steam", KEY_WRITE | KEY_QUERY_VALUE)
        .map_err(|e| AppError::RegistryWrite(e.to_string()))?;

    // Capture whatever was there before so a partial failure below can be
    // rolled back instead of leaving the registry pointing at the new
    // account while the caller is told the write failed.
    let previous_username: Option<String> = steam_key.get_value("AutoLoginUser").ok();

    steam_key
        .set_value("AutoLoginUser", &username)
        .map_err(|e| AppError::RegistryWrite(e.to_string()))?;

    if let Err(e) = steam_key.set_value("RememberPassword", &1u32) {
        // Roll back AutoLoginUser so the reported error matches the actual
        // registry state instead of leaving it half-applied.
        match &previous_username {
            Some(prev) => {
                let _ = steam_key.set_value("AutoLoginUser", prev);
            }
            None => {
                let _ = steam_key.set_value("AutoLoginUser", &"");
            }
        }
        super::registry::save_to_disk(&steam_key);
        return Err(AppError::RegistryWrite(e.to_string()));
    }
    super::registry::save_to_disk(&steam_key);
    Ok(())
}

pub fn clear_auto_login_user() -> Result<(), AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let steam_key = hkcu
        .open_subkey_with_flags("Software\\Valve\\Steam", KEY_WRITE | KEY_QUERY_VALUE)
        .map_err(|e| AppError::RegistryWrite(e.to_string()))?;
    steam_key
        .set_value("AutoLoginUser", &"")
        .map_err(|e| AppError::RegistryWrite(e.to_string()))?;
    super::registry::save_to_disk(&steam_key);
    Ok(())
}

pub fn get_auto_login_user() -> Result<String, AppError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let steam_key = hkcu
        .open_subkey("Software\\Valve\\Steam")
        .map_err(|e| AppError::RegistryOpen(e.to_string()))?;
    // Only a genuinely absent value means "no previous auto-login user".
    // Any other error (e.g. the value exists but is not REG_SZ) must not be
    // mistaken for that, since callers use an empty result as a safe-to-clear
    // signal on the switch-failure rollback path.
    match steam_key.get_value::<String, _>("AutoLoginUser") {
        Ok(value) => Ok(value),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(AppError::RegistryRead(e.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Process launch (native ShellExecuteEx for elevation)
// ---------------------------------------------------------------------------

fn shell_execute(verb: &str, file: &str, args: &str) -> Result<(), AppError> {
    let verb_w = to_wide_null(verb);
    let file_w = to_wide_null(file);
    let params_w = to_wide_null(args);
    // Else the program starts in the folder accshift happens to run from.
    let folder_w = Path::new(file)
        .parent()
        .map(|folder| to_wide_null(&folder.to_string_lossy()));
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ptr(),
            folder_w
                .as_ref()
                .map_or(std::ptr::null(), |folder| folder.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns HINSTANCE > 32 on success
    if (result as isize) <= 32 {
        return Err(AppError::ProcessStart(
            "ShellExecute failed or was cancelled".into(),
        ));
    }
    Ok(())
}

/// How long a program run as administrator may take, once the user accepted.
const ADMIN_RUN_LIMIT_MS: u32 = 30_000;

/// Gives the current user the right to change what is in `folder`, through
/// UAC: a program installed for everyone keeps its files where a user only
/// reads. Comes back once it is done, refused, or too long.
pub(super) fn grant_write_access(folder: &Path) -> Result<(), AppError> {
    let (program, args) =
        write_access_command(folder).map_err(|e| AppError::ProcessStart(e.to_string()))?;
    run_as_admin(&program, &args)
}

/// `icacls` of Windows itself, by its full path, and what it is told. The right
/// is inherited by what the folder holds and will hold. `/T` would set it again
/// on each of them, and follows a junction out of the folder; `/L` keeps the
/// folder itself from being followed, should it have become one.
pub(crate) fn write_access_command(folder: &Path) -> std::io::Result<(String, Vec<String>)> {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buffer = [0_u16; 260];
    // SAFETY: the size is that of the buffer.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(std::io::Error::last_os_error());
    }
    let program = format!(
        "{}\\icacls.exe",
        String::from_utf16_lossy(&buffer[..length])
    );
    // `icacls` reads a forward slash as an option.
    let folder: PathBuf = folder.components().collect();
    let target = folder
        .to_str()
        .filter(|_| folder.is_absolute())
        .ok_or_else(|| std::io::Error::other("not a folder Windows can be told of"))?;
    let grant = format!("*{}:(OI)(CI)M", current_user_sid()?);
    let args = [target, "/grant", &grant, "/L", "/Q"];
    Ok((program, args.map(str::to_string).to_vec()))
}

/// Runs a program as administrator, without a window of its own, and waits for
/// it to succeed.
fn run_as_admin(program: &str, args: &[String]) -> Result<(), AppError> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let verb = to_wide_null("runas");
    let file = to_wide_null(program);
    let parameters = to_wide_null(&quote_windows_args(args));
    let failed = |what: String| AppError::ProcessStart(format!("{program}: {what}"));
    let mut run = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: parameters.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: the texts outlive the call, and the process it hands over gets
    // one owner.
    unsafe {
        if ShellExecuteExW(&mut run) == 0 {
            return Err(failed(std::io::Error::last_os_error().to_string()));
        }
        if run.hProcess.is_null() {
            return Err(failed("Windows gave no process to wait for".into()));
        }
        let process = OwnedHandle::from_raw_handle(run.hProcess);
        if WaitForSingleObject(process.as_raw_handle(), ADMIN_RUN_LIMIT_MS) != WAIT_OBJECT_0 {
            return Err(failed("still running after its time".into()));
        }
        let mut code = 0;
        if GetExitCodeProcess(process.as_raw_handle(), &mut code) == 0 || code != 0 {
            return Err(failed(format!("ended with {code}")));
        }
    }
    Ok(())
}

/// Re-assemble already-tokenized launch options into a single ShellExecuteW
/// parameter string with standard Windows quoting. A bare `join(" ")` would
/// let a token containing spaces or quotes split into several arguments or
/// break out of its own.
fn quote_windows_args(args: &[String]) -> String {
    let mut out = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            out.push_str(arg);
            continue;
        }
        // MSVC CRT quoting rules: backslashes are literal except when they
        // precede a double quote, where they must be doubled; quotes escape
        // as backslash-quote.
        out.push('"');
        let mut backslashes = 0;
        for ch in arg.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            } else {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(ch);
                backslashes = 0;
            }
        }
        out.extend(std::iter::repeat_n('\\', backslashes * 2));
        out.push('"');
    }
    out
}

pub fn request_steam_shutdown(steam_path: &Path, elevated: bool) -> super::ShutdownRequest {
    let steam_exe = steam_path.join(steam_executable_name());
    if !steam_exe.exists() {
        return super::ShutdownRequest::default();
    }
    request_shutdown_with(
        elevated,
        |args| {
            super::detach_stdio(hidden_command(&steam_exe).args(args))
                .spawn()
                .map(drop)
        },
        |args| shell_execute("runas", &steam_exe.to_string_lossy(), args),
    )
}

/// `-shutdown` takes the same way as the launch: started directly, and
/// through UAC when the executable requires elevation or `elevated` asks for
/// it. A client that runs as administrator only listens to the latter.
fn request_shutdown_with(
    elevated: bool,
    spawn: impl FnOnce(&[String]) -> std::io::Result<()>,
    run_as_admin: impl FnOnce(&str) -> Result<(), AppError>,
) -> super::ShutdownRequest {
    let args = ["-shutdown".to_string()];
    let through_uac = std::cell::Cell::new(false);
    let run_as_admin = || {
        through_uac.set(true);
        run_as_admin(&quote_windows_args(&args))
    };
    let sent = if elevated {
        run_as_admin()
    } else {
        spawn_or_elevate(|| spawn(&args), run_as_admin)
    };
    super::ShutdownRequest {
        delivered: sent.is_ok(),
        through_uac: through_uac.get(),
    }
}

pub fn launch_steam(
    steam_path: &Path,
    run_as_admin: bool,
    launch_options: &[String],
) -> Result<(), AppError> {
    let steam_exe = steam_path.join(steam_executable_name());
    if run_as_admin {
        let args = quote_windows_args(launch_options);
        shell_execute("runas", &steam_exe.to_string_lossy(), &args)
    } else {
        spawn_or_elevate(
            || {
                super::start_launcher(
                    hidden_command(&steam_exe)
                        .args(launch_options)
                        .current_dir(steam_path),
                )
            },
            || {
                let args = quote_windows_args(launch_options);
                shell_execute("runas", &steam_exe.to_string_lossy(), &args)
            },
        )
    }
}

/// The process that owns the desktop, `explorer.exe` unless the user runs
/// another shell. `None` in a session without a desktop.
fn shell_process_id() -> Option<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
    let mut process_id = 0;
    // SAFETY: both calls take a window handle Windows checks, and the pointer
    // is a local.
    unsafe {
        let window = GetShellWindow();
        if !window.is_null() {
            GetWindowThreadProcessId(window, &mut process_id);
        }
    }
    (process_id != 0).then_some(process_id)
}

/// The executable a process runs.
fn process_exe(process_id: u32) -> Option<PathBuf> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let process_id = sysinfo::Pid::from_u32(process_id);
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[process_id]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    system.process(process_id)?.exe().map(Path::to_owned)
}

/// Whether `exe` is `file` of Windows' own folder.
fn is_windows_file(exe: &Path, file: &str) -> bool {
    std::env::var_os("SystemRoot").is_some_and(|windows| {
        let file = Path::new(&windows).join(file);
        exe.as_os_str().eq_ignore_ascii_case(&file)
    })
}

/// The processes a launcher may be started under, best first. `shell` is the
/// one that owns the desktop, and the only one when it is Explorer.
///
/// The Task Manager counts a program without a window of its own as part of its
/// parent, unless that is Windows' own `explorer.exe` or `sihost.exe`. Another
/// shell would be shown with the memory of the launcher, so `sihost.exe` goes
/// before it: every desktop session has one, with the plain rights of the user
/// and in no job.
fn launcher_parents(shell: u32) -> Vec<u32> {
    if process_exe(shell).is_some_and(|exe| is_windows_file(&exe, "explorer.exe")) {
        return vec![shell];
    }
    super::common::own_process(|exe| is_windows_file(exe, r"System32\sihost.exe"))
        .into_iter()
        .chain([shell])
        .collect()
}

/// Starts a launcher as if the user had opened it from the desktop: child of
/// the shell or of what stands in for it, with the rights and the variables of
/// the user, outside our process tree and our job. When Windows refuses any
/// part of that, it starts as our own child: a switch never fails over who the
/// parent is.
pub(super) fn start_launcher(command: &mut Command) -> std::io::Result<()> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};
    // Windows lets what the window in front starts come in front of it. The
    // child of another process has to be let through, or it opens behind ours.
    // SAFETY: the call takes no pointer. It fails when we are not in front, and
    // there is then nothing to give.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    start_launcher_under(shell_process_id(), command)
}

/// [`start_launcher`], through UAC when the executable asks for administrator
/// rights, as some games do.
pub(super) fn open_launcher(command: &mut Command) -> Result<(), AppError> {
    let program = command.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    spawn_or_elevate(
        || start_launcher(command),
        || shell_execute("runas", &program, &quote_windows_args(&args)),
    )
}

fn start_launcher_under(shell: Option<u32>, command: &mut Command) -> std::io::Result<()> {
    start_as_child_of_first(&shell.map(launcher_parents).unwrap_or_default(), command)
}

/// Starts `command` under the first of `parents` that Windows accepts, or as
/// our own child.
fn start_as_child_of_first(parents: &[u32], command: &mut Command) -> std::io::Result<()> {
    if parents
        .iter()
        .any(|&parent| start_as_child_of(parent, command).is_ok())
    {
        return Ok(());
    }
    super::detach_stdio(command).spawn().map(drop)
}

/// Starts `command` as a child of the process `parent_id`, which must run as
/// our own user. On an error nothing was started.
fn start_as_child_of(parent_id: u32, command: &Command) -> std::io::Result<()> {
    use std::io::Error;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
        InitializeProcThreadAttributeList, OpenProcess, UpdateProcThreadAttribute,
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, PROCESS_CREATE_PROCESS,
        PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTUPINFOEXW,
    };

    let text = |value: &std::ffi::OsStr| {
        value
            .to_str()
            .filter(|value| !value.contains('\0'))
            .map(str::to_owned)
            .ok_or_else(|| Error::other("not a string Windows can take"))
    };
    let program = text(command.get_program())?;
    let args = command
        .get_args()
        .map(text)
        .collect::<Result<Vec<_>, _>>()?;
    let directory = command
        .get_current_dir()
        .map(|directory| text(directory.as_os_str()))
        .transpose()?
        .map(|directory| to_wide_null(&directory));
    let mut command_line = to_wide_null(&format!("\"{program}\" {}", quote_windows_args(&args)));
    let program = to_wide_null(&program);

    // SAFETY: every pointer is to a local that outlives the call, the
    // attribute list has the size Windows asked for and is deleted once, and
    // each handle Windows returns gets one owner.
    unsafe {
        let parent = OpenProcess(
            PROCESS_CREATE_PROCESS | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            parent_id,
        );
        if parent.is_null() {
            return Err(Error::last_os_error());
        }
        let parent = OwnedHandle::from_raw_handle(parent);
        let token = process_token(parent.as_raw_handle(), TOKEN_QUERY | TOKEN_DUPLICATE)?;
        // Another account owns the desktop when accshift was started with
        // that of an administrator: Steam would open on the wrong profile.
        let own_token = process_token(GetCurrentProcess(), TOKEN_QUERY)?;
        if !same_user(&token, &own_token)? {
            return Err(Error::other("the desktop belongs to another user"));
        }

        let mut size = 0;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
        let mut attributes = vec![0usize; size.div_ceil(size_of::<usize>())];
        let attributes = attributes.as_mut_ptr().cast();
        if InitializeProcThreadAttributeList(attributes, 1, 0, &mut size) == 0 {
            return Err(Error::last_os_error());
        }
        let parent_handle = parent.as_raw_handle();
        let mut environment = std::ptr::null_mut();
        let mut started = false;
        if UpdateProcThreadAttribute(
            attributes,
            0,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
            (&raw const parent_handle).cast(),
            size_of_val(&parent_handle),
            std::ptr::null_mut(),
            std::ptr::null(),
        ) != 0
            && CreateEnvironmentBlock(&mut environment, token.as_raw_handle(), 0) != 0
        {
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = attributes;
            let mut process = PROCESS_INFORMATION::default();
            started = CreateProcessW(
                program.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                // A launcher has a window of its own: no console for it.
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                environment,
                directory
                    .as_ref()
                    .map_or(std::ptr::null(), |directory| directory.as_ptr()),
                &startup.StartupInfo,
                &mut process,
            ) != 0;
            if started {
                drop(OwnedHandle::from_raw_handle(process.hThread));
                drop(OwnedHandle::from_raw_handle(process.hProcess));
            }
        }
        let error = (!started).then(Error::last_os_error);
        if !environment.is_null() {
            DestroyEnvironmentBlock(environment);
        }
        DeleteProcThreadAttributeList(attributes);
        error.map_or(Ok(()), Err)
    }
}

/// # Safety
/// `process` must be an open process handle.
unsafe fn process_token(
    process: std::os::windows::io::RawHandle,
    access: windows_sys::Win32::Security::TOKEN_ACCESS_MASK,
) -> std::io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    let mut token = std::ptr::null_mut();
    // SAFETY: the caller vouches for `process`; the token gets one owner.
    unsafe {
        if windows_sys::Win32::System::Threading::OpenProcessToken(process, access, &mut token) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

/// Aligned room for a `TOKEN_USER` and the SID it points to.
type TokenUserRoom = [usize;
    (size_of::<windows_sys::Win32::Security::TOKEN_USER>()
        + windows_sys::Win32::Security::SECURITY_MAX_SID_SIZE as usize)
        / 8
        + 1];

/// The user of a token opened with `TOKEN_QUERY`, as Windows writes it down.
fn token_user(token: &std::os::windows::io::OwnedHandle) -> std::io::Result<Box<TokenUserRoom>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser};
    let mut room: Box<TokenUserRoom> = Box::new([0; _]);
    let mut written = 0;
    // SAFETY: the token is open and the size is that of the buffer.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            room.as_mut_ptr().cast(),
            size_of::<TokenUserRoom>() as u32,
            &mut written,
        )
    };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(room)
}

/// The SID in what [`token_user`] read, good for as long as that is.
fn sid_in(room: &TokenUserRoom) -> windows_sys::Win32::Security::PSID {
    // SAFETY: Windows filled the buffer with a `TOKEN_USER`.
    unsafe {
        (*room
            .as_ptr()
            .cast::<windows_sys::Win32::Security::TOKEN_USER>())
        .User
        .Sid
    }
}

/// The SID of the user accshift runs as, in letters.
fn current_user_sid() -> std::io::Result<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the pseudo handle of this process is always open.
    let token = unsafe { process_token(GetCurrentProcess(), TOKEN_QUERY)? };
    let user = token_user(&token)?;
    let mut text = std::ptr::null_mut();
    // SAFETY: the SID lives as long as `user`. The text ends with a zero, is
    // copied, then freed the way Windows asks.
    unsafe {
        if ConvertSidToStringSidW(sid_in(&user), &mut text) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(sid)
    }
}

/// Whether both tokens, opened with `TOKEN_QUERY`, are of the same user.
fn same_user(
    a: &std::os::windows::io::OwnedHandle,
    b: &std::os::windows::io::OwnedHandle,
) -> std::io::Result<bool> {
    let (a, b) = (token_user(a)?, token_user(b)?);
    // SAFETY: both SIDs are in a buffer that outlives the call.
    Ok(unsafe { windows_sys::Win32::Security::EqualSid(sid_in(&a), sid_in(&b)) != 0 })
}

/// `ERROR_ELEVATION_REQUIRED`: the executable asks for admin rights, most
/// often through the "Run this program as an administrator" compatibility
/// setting on steam.exe. CreateProcess refuses to start it; ShellExecute
/// shows the UAC prompt instead.
const ERROR_ELEVATION_REQUIRED: i32 = 740;

/// Starts a launcher with `spawn`, and with `elevate` when Windows answers
/// that the executable requires elevation.
fn spawn_or_elevate(
    spawn: impl FnOnce() -> std::io::Result<()>,
    elevate: impl FnOnce() -> Result<(), AppError>,
) -> Result<(), AppError> {
    match spawn() {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => elevate(),
        Err(e) => Err(AppError::ProcessStart(e.to_string())),
    }
}

pub use super::picker::{select_file, select_folder};

#[cfg(test)]
mod elevation_tests {
    use super::{request_shutdown_with, spawn_or_elevate, ERROR_ELEVATION_REQUIRED};
    use crate::error::AppError;
    use std::cell::Cell;

    #[test]
    fn executable_requiring_elevation_is_started_through_uac() {
        let elevated = Cell::new(false);
        let result = spawn_or_elevate(
            || Err(std::io::Error::from_raw_os_error(ERROR_ELEVATION_REQUIRED)),
            || {
                elevated.set(true);
                Ok(())
            },
        );
        assert!(result.is_ok(), "{result:?}");
        assert!(elevated.get());
    }

    #[test]
    fn other_spawn_errors_are_reported_without_uac() {
        let elevated = Cell::new(false);
        let result = spawn_or_elevate(
            || Err(std::io::Error::from_raw_os_error(2)),
            || {
                elevated.set(true);
                Ok(())
            },
        );
        assert!(matches!(result, Err(AppError::ProcessStart(_))));
        assert!(!elevated.get());
    }

    // Regression: `-shutdown` had no way through UAC, so a steam.exe marked
    // "Run as administrator" was never asked to close.
    #[test]
    fn a_shutdown_refused_for_elevation_goes_through_uac() {
        let asked = std::cell::RefCell::new(Vec::new());
        let request = request_shutdown_with(
            false,
            |_| Err(std::io::Error::from_raw_os_error(ERROR_ELEVATION_REQUIRED)),
            |args| {
                asked.borrow_mut().push(args.to_string());
                Ok(())
            },
        );
        assert_eq!(*asked.borrow(), ["-shutdown"]);
        assert!(request.delivered && request.through_uac, "{request:?}");
    }

    #[test]
    fn a_declined_shutdown_prompt_is_not_a_delivered_request() {
        let request = request_shutdown_with(
            false,
            |_| Err(std::io::Error::from_raw_os_error(ERROR_ELEVATION_REQUIRED)),
            |_| Err(AppError::ProcessStart("declined".into())),
        );
        assert!(!request.delivered && request.through_uac, "{request:?}");
    }

    #[test]
    fn an_elevated_shutdown_never_tries_the_plain_launch() {
        let request = request_shutdown_with(
            true,
            |_| panic!("an elevated client ignores a plain request"),
            |args| {
                assert_eq!(args, "-shutdown");
                Ok(())
            },
        );
        assert!(request.delivered && request.through_uac, "{request:?}");
    }

    #[test]
    fn a_plain_shutdown_never_asks_for_uac() {
        let request = request_shutdown_with(false, |_| Ok(()), |_| panic!("no elevation needed"));
        assert!(request.delivered && !request.through_uac, "{request:?}");
    }

    #[test]
    fn a_started_process_never_asks_for_uac() {
        let elevated = Cell::new(false);
        let result = spawn_or_elevate(
            || Ok(()),
            || {
                elevated.set(true);
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert!(!elevated.get());
    }
}

#[cfg(test)]
mod quoting_tests {
    use super::quote_windows_args;

    fn q(args: &[&str]) -> String {
        quote_windows_args(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn plain_tokens_join_unquoted() {
        assert_eq!(
            q(&["-silent", "-applaunch", "730"]),
            "-silent -applaunch 730"
        );
    }

    #[test]
    fn token_with_space_is_quoted() {
        assert_eq!(q(&["-dir", "C:\\My Games"]), "-dir \"C:\\My Games\"");
    }

    #[test]
    fn embedded_quote_is_escaped() {
        assert_eq!(q(&["a\"b"]), "\"a\\\"b\"");
    }

    #[test]
    fn trailing_backslash_before_closing_quote_is_doubled() {
        assert_eq!(q(&["C:\\path with space\\"]), "\"C:\\path with space\\\\\"");
    }

    #[test]
    fn empty_token_stays_visible() {
        assert_eq!(q(&[""]), "\"\"");
    }
}

#[cfg(test)]
mod base64_tests {
    use super::{base64_decode, base64_encode};

    #[test]
    fn encodes_the_standard_alphabet_with_padding() {
        // RFC 4648 test vectors: the stored secrets use this exact encoding.
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(plain.as_bytes()), encoded, "{plain:?}");
        }
        assert_eq!(base64_encode(&[0xfb, 0xff, 0xfe]), "+//+");
    }

    #[test]
    fn decodes_plain_input() {
        // "Man" -> "TWFu"
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
    }

    #[test]
    fn decodes_single_pad() {
        // "Ma" -> "TWE="
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
    }

    #[test]
    fn decodes_double_pad() {
        // "M" -> "TQ=="
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
    }

    #[test]
    fn rejects_malformed_padding_pad_at_third_only() {
        // '=' at index 2 but a valid char at index 3 is not legal base64.
        assert!(base64_decode("AB=C").is_err());
    }

    #[test]
    fn rejects_padding_in_non_final_chunk() {
        // Padding may only appear in the very last 4-byte chunk.
        assert!(base64_decode("TQ==TWFu").is_err());
    }

    #[test]
    fn rejects_non_multiple_of_four() {
        assert!(base64_decode("TWF").is_err());
    }
}

#[cfg(test)]
mod dpapi_tests {
    use super::{
        base64_decode, base64_encode, decrypt_bytes, decrypt_secret, encrypt_bytes, encrypt_secret,
    };

    #[test]
    fn a_secret_and_its_bytes_share_one_stored_format() {
        let secret = "s3cret token \u{e9}";
        // What the string path stores is the byte path's ciphertext in
        // base64, so either side reads what the other wrote.
        let stored = encrypt_secret(secret).unwrap();
        let bytes = decrypt_bytes(&base64_decode(&stored).unwrap()).unwrap();
        assert_eq!(bytes, secret.as_bytes());

        let written_as_bytes = base64_encode(&encrypt_bytes(secret.as_bytes()).unwrap());
        assert_eq!(decrypt_secret(&written_as_bytes).unwrap(), secret);
    }

    #[test]
    fn a_blank_secret_stores_and_reads_as_empty() {
        assert_eq!(encrypt_secret("  ").unwrap(), "");
        assert_eq!(decrypt_secret(" ").unwrap(), "");
    }
}

/// Ask the windows of `pid` to close, as their cross does. False when it has
/// none, or when it cannot be asked.
pub(super) fn ask_to_close(pid: u32) -> bool {
    // Without `/F`, taskkill only posts WM_CLOSE.
    hidden_command("taskkill")
        .args(["/PID", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Terminate `pid` through a handle that asks for `PROCESS_TERMINATE` only.
/// sysinfo kills through `taskkill /F`, which is refused ("Access is
/// denied") on the Riot Client's processes while Vanguard is loaded; this
/// narrower handle is still granted there. False when the process cannot be
/// opened or terminated.
pub(super) fn terminate_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    // SAFETY: the handle comes from OpenProcess, is checked for null, used
    // once and closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let terminated = TerminateProcess(handle, 1) != 0;
        CloseHandle(handle);
        terminated
    }
}

/// Whether Windows keeps `pid` out of our reach, as it may a program that runs
/// as administrator while accshift does not: it may not be opened to be ended,
/// and each of its windows refuses to be asked to close. Running as
/// administrator is not enough for that, some still let themselves be ended.
/// False for one without a window: nothing was refused there yet.
pub(super) fn out_of_reach(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HWND, LPARAM,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };

    struct Asked {
        pid: u32,
        refused: bool,
        delivered: bool,
    }
    unsafe extern "system" fn ask(window: HWND, asked: LPARAM) -> i32 {
        // SAFETY: `asked` is the `Asked` below, which outlives EnumWindows and
        // which nothing else touches meanwhile. Windows checks the handle.
        unsafe {
            let asked = &mut *(asked as *mut Asked);
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == asked.pid && IsWindowVisible(window) != 0 {
                if PostMessageW(window, WM_CLOSE, 0, 0) != 0 {
                    asked.delivered = true;
                } else if GetLastError() == ERROR_ACCESS_DENIED {
                    asked.refused = true;
                }
            }
        }
        1
    }

    let mut asked = Asked {
        pid,
        refused: false,
        delivered: false,
    };
    // SAFETY: the handle is only closed, and the pointer is a local.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            CloseHandle(handle);
            return false;
        }
        if GetLastError() != ERROR_ACCESS_DENIED {
            return false;
        }
        EnumWindows(Some(ask), &raw mut asked as LPARAM);
    }
    asked.refused && !asked.delivered
}

#[cfg(test)]
mod terminate_tests {
    use super::{out_of_reach, terminate_pid};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn terminate_pid_ends_a_process_it_may_open() {
        // A child of this test only: never a process the test did not start.
        let mut child = Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("ping should start");
        assert!(terminate_pid(child.id()));

        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "terminated child still running");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.code(), Some(1));
    }

    #[test]
    fn terminate_pid_reports_a_process_it_cannot_open() {
        // Pid 0 is the idle process: OpenProcess always refuses it.
        assert!(!terminate_pid(0));
    }

    #[test]
    fn a_process_without_a_refused_window_is_within_reach() {
        // Our own process may be opened. The system's may not, and has no
        // window to ask.
        assert!(!out_of_reach(std::process::id()));
        assert!(!out_of_reach(4));
        assert!(!out_of_reach(0));
    }
}

#[cfg(test)]
mod launcher_tests {
    //! Real launches of a harmless child: this test binary, which runs
    //! `report_the_launch` alone, without a window, and writes down how it
    //! was started.

    use super::*;
    use std::time::{Duration, Instant};

    const REPORT: &str = "accshift-launch-report=";

    /// What the child saw: its parent, its folder, its arguments, and a
    /// variable cargo sets for this process only.
    #[derive(Debug)]
    struct Report {
        parent: u32,
        directory: PathBuf,
        args: Vec<String>,
        cargo_variable: bool,
        user_profile: bool,
    }

    #[test]
    fn report_the_launch() {
        let args: Vec<String> = std::env::args().collect();
        let Some(file) = args.iter().find_map(|arg| arg.strip_prefix(REPORT)) else {
            return;
        };
        let own = sysinfo::Pid::from_u32(std::process::id());
        let mut system = sysinfo::System::new().unwrap();
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[own]), true);
        let parent = system.process(own).and_then(|own| own.parent()).unwrap();
        let report = serde_json::json!({
            "parent": parent.as_u32(),
            "directory": std::env::current_dir().unwrap(),
            "args": args,
            "cargoVariable": std::env::var_os("CARGO_PKG_NAME").is_some(),
            "userProfile": std::env::var_os("USERPROFILE").is_some(),
        });
        let written = format!("{file}.tmp");
        std::fs::write(&written, report.to_string()).unwrap();
        std::fs::rename(written, file).unwrap();
    }

    /// A folder with a copy of this binary, standing for a launcher.
    struct Launcher(PathBuf);

    impl Launcher {
        fn new(tag: &str) -> Self {
            let folder = std::env::temp_dir()
                .join(format!("accshift launcher {tag} {}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let folder = folder.canonicalize().unwrap();
            // Without the verbatim prefix, which is no current directory.
            let folder = PathBuf::from(folder.to_str().unwrap().trim_start_matches(r"\\?\"));
            std::fs::copy(
                std::env::current_exe().unwrap(),
                folder.join("launcher.exe"),
            )
            .unwrap();
            Self(folder)
        }

        /// The command, with arguments that need quoting.
        fn command(&self) -> Command {
            let (_, module) = module_path!().split_once("::").unwrap();
            let mut command = hidden_command(self.0.join("launcher.exe"));
            command
                .arg("--exact")
                .arg(format!("{module}::report_the_launch"))
                .arg("--")
                .args(AWKWARD_ARGS)
                .arg(format!("{REPORT}{}", self.0.join("report.json").display()))
                .current_dir(&self.0);
            command
        }

        fn report(&self) -> Report {
            let file = self.0.join("report.json");
            let deadline = Instant::now() + Duration::from_secs(20);
            while !file.exists() {
                assert!(Instant::now() < deadline, "the child wrote no report");
                std::thread::sleep(Duration::from_millis(20));
            }
            let report: serde_json::Value =
                serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            Report {
                parent: report["parent"].as_u64().unwrap() as u32,
                directory: PathBuf::from(report["directory"].as_str().unwrap()),
                args: serde_json::from_value(report["args"].clone()).unwrap(),
                cargo_variable: report["cargoVariable"].as_bool().unwrap(),
                user_profile: report["userProfile"].as_bool().unwrap(),
            }
        }
    }

    impl Drop for Launcher {
        fn drop(&mut self) {
            // The child may still be on its way out, with its exe locked.
            for _ in 0..100 {
                if std::fs::remove_dir_all(&self.0).is_ok() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    const AWKWARD_ARGS: [&str; 4] = [r"C:\My Games\", r#"say "hi" to \"us\""#, "", "-applaunch"];

    // Regression: a launcher started by accshift was grouped under it in the
    // Task Manager, with the rights and the variables accshift started with.
    #[test]
    fn a_launcher_belongs_to_the_desktop_not_to_accshift() {
        let Some(shell) = shell_process_id() else {
            // Not `eprintln!`: the test harness keeps that for failed tests.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "SKIPPED a_launcher_belongs_to_the_desktop_not_to_accshift: \
                 this session has no desktop, so nothing was checked"
            );
            return;
        };
        let launcher = Launcher::new("desktop");
        crate::os::start_launcher(&mut launcher.command()).unwrap();
        let report = launcher.report();

        // Another shell than Explorer is not the parent: see the next test.
        let explorer = process_exe(shell).is_some_and(|exe| is_windows_file(&exe, "explorer.exe"));
        let parent = if explorer {
            shell
        } else {
            launcher_parents(shell)[0]
        };
        assert_eq!(report.parent, parent, "{report:?}");
        assert_eq!(report.directory, launcher.0);
        assert_eq!(report.args[4..8], AWKWARD_ARGS);
        assert!(!report.cargo_variable, "accshift's variables leaked");
        assert!(report.user_profile, "the user's variables are missing");
    }

    // Regression: with another shell than Explorer, the Task Manager counted
    // the launcher as a part of that shell. This process stands for one.
    #[test]
    fn under_another_shell_a_launcher_belongs_to_windows_own_host() {
        if shell_process_id().is_none() || !crate::os::is_process_running("sihost.exe") {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "SKIPPED under_another_shell_a_launcher_belongs_to_windows_own_host: \
                 this session has no sihost.exe, so nothing was checked"
            );
            return;
        }
        let launcher = Launcher::new("another shell");
        start_launcher_under(Some(std::process::id()), &mut launcher.command()).unwrap();
        let report = launcher.report();

        let parent = process_exe(report.parent).unwrap();
        assert!(
            is_windows_file(&parent, r"System32\sihost.exe"),
            "{parent:?} {report:?}"
        );
        assert_eq!(report.directory, launcher.0);
        assert_eq!(report.args[4..8], AWKWARD_ARGS);
        assert!(!report.cargo_variable, "accshift's variables leaked");
        assert!(report.user_profile, "the user's variables are missing");
    }

    #[test]
    fn a_launcher_still_starts_when_the_desktop_cannot_be_its_parent() {
        // No desktop, then a process Windows never lets us open.
        for (tag, parents) in [("no desktop", &[][..]), ("refused", &[0])] {
            let launcher = Launcher::new(tag);
            start_as_child_of_first(parents, &mut launcher.command()).unwrap();
            let report = launcher.report();

            assert_eq!(report.parent, std::process::id(), "{report:?}");
            assert_eq!(report.directory, launcher.0);
            assert_eq!(report.args[4..8], AWKWARD_ARGS);
        }
    }

    #[test]
    fn a_missing_launcher_is_an_error() {
        let mut command = hidden_command(r"C:\nonexistent\accshift launcher.exe");
        assert!(crate::os::start_launcher(&mut command).is_err());
        assert!(crate::os::open_launcher(&mut command).is_err());
    }

    #[test]
    fn write_access_goes_to_this_user_on_that_folder_only() {
        let (program, args) = write_access_command(Path::new("C:/Games/A game/Data")).unwrap();
        assert!(Path::new(&program).is_absolute(), "{program}");
        assert!(program.ends_with("\\icacls.exe"), "{program}");
        assert!(Path::new(&program).is_file(), "{program}");
        let grant = format!("*{}:(OI)(CI)M", current_user_sid().unwrap());
        assert!(grant.starts_with("*S-1-5-"), "{grant}");
        assert_eq!(
            args,
            [r"C:\Games\A game\Data", "/grant", &grant, "/L", "/Q"]
        );
        assert!(write_access_command(Path::new("Data")).is_err());
    }

    #[test]
    fn the_user_of_a_process_is_compared_by_sid() {
        use windows_sys::Win32::Security::TOKEN_QUERY;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: the pseudo handle of this process is always open.
        let own = || unsafe { process_token(GetCurrentProcess(), TOKEN_QUERY).unwrap() };
        assert!(same_user(&own(), &own()).unwrap());
    }
}
