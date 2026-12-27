//! Thin launcher for the installed `accshift` command.
//!
//! Locates the sibling `accshift-gui` binary (falling back to the Cargo name
//! `accshift-egui` for `target/release`) and hands off execution with the
//! internal `--accshift-cli` marker and the caller's exact arguments.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const MARKER: &str = "--accshift-cli";

#[cfg(windows)]
const TARGET_NAMES: [&str; 2] = ["accshift-gui.exe", "accshift-egui.exe"];
#[cfg(not(windows))]
const TARGET_NAMES: [&str; 2] = ["accshift-gui", "accshift-egui"];

fn main() -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("accshift: could not locate launcher executable: {err}");
            return ExitCode::from(1);
        }
    };

    // Resolve symlinks on Unix so a link such as `/usr/local/bin/accshift`
    // pointing into `Accshift.app/Contents/MacOS/accshift` finds the sibling
    // GUI binary inside the bundle.
    #[cfg(unix)]
    let resolved = std::fs::canonicalize(&exe).unwrap_or(exe);
    #[cfg(not(unix))]
    let resolved = exe;

    let Some(target) = find_gui_binary(&resolved) else {
        eprintln!(
            "accshift: could not find {} beside {}",
            TARGET_NAMES[0],
            resolved.display()
        );
        return ExitCode::from(1);
    };

    launch(&target)
}

fn find_gui_binary(launcher: &Path) -> Option<PathBuf> {
    let dir = launcher.parent()?;
    for name in TARGET_NAMES {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Skips `argv[0]` in a Windows UTF-16 command line using the documented
/// Microsoft CRT rule, then skips the separating spaces or tabs and returns
/// the raw tail unchanged.
///
/// In the MSVC/UCRT parser, `argv[0]` toggles quote state on every `"` and
/// treats backslashes as ordinary characters (because Windows paths contain
/// `\`), ending at the first unquoted space or tab.
#[cfg(any(windows, test))]
fn command_line_tail(cmd: &[u16]) -> &[u16] {
    let mut i = 0;
    let mut in_quotes = false;
    while i < cmd.len() {
        let ch = cmd[i];
        if ch == b'"' as u16 {
            in_quotes = !in_quotes;
            i += 1;
        } else if !in_quotes && (ch == b' ' as u16 || ch == b'\t' as u16) {
            break;
        } else {
            i += 1;
        }
    }
    while i < cmd.len() && (cmd[i] == b' ' as u16 || cmd[i] == b'\t' as u16) {
        i += 1;
    }
    &cmd[i..]
}

#[cfg(unix)]
fn launch(target: &Path) -> ExitCode {
    use std::os::unix::process::CommandExt;

    let err = std::process::Command::new(target)
        .arg(MARKER)
        .args(std::env::args_os().skip(1))
        .exec();
    eprintln!("accshift: could not start {}: {err}", target.display());
    ExitCode::from(1)
}

#[cfg(windows)]
fn launch(target: &Path) -> ExitCode {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetHandleInformation, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Environment::GetCommandLineW;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    };

    // Custom handlers are not inherited by child processes, so the GUI child
    // still receives Ctrl+C and Ctrl+Break while the launcher stays alive to
    // wait for it before returning control to the shell prompt.
    unsafe extern "system" fn ignore_ctrl(ctrl_type: u32) -> i32 {
        match ctrl_type {
            CTRL_C_EVENT | CTRL_BREAK_EVENT => 1,
            _ => 0,
        }
    }

    struct AttrList {
        _storage: Vec<usize>,
        ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
    }

    impl Drop for AttrList {
        fn drop(&mut self) {
            // SAFETY: initialized by `InitializeProcThreadAttributeList`.
            unsafe {
                DeleteProcThreadAttributeList(self.ptr);
            }
        }
    }

    unsafe fn prepare_std_handle(kind: u32, inherit_list: &mut Vec<HANDLE>) -> HANDLE {
        let handle = GetStdHandle(kind);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return handle;
        }
        let mut flags: u32 = 0;
        if GetHandleInformation(handle, &mut flags) == 0 {
            return INVALID_HANDLE_VALUE;
        }
        if (flags & HANDLE_FLAG_INHERIT) == 0
            && SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0
        {
            return INVALID_HANDLE_VALUE;
        }
        if !inherit_list.contains(&handle) {
            inherit_list.push(handle);
        }
        handle
    }

    let raw_cmd = unsafe {
        let ptr = GetCommandLineW();
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(ptr, len)
    };
    let tail = command_line_tail(raw_cmd);

    let target_wide: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // Child command line: "<target>" --accshift-cli[ <raw tail>]
    // Wrapping the executable path in quotes is always valid for argv[0]
    // because Windows paths cannot contain `"`, and the tail is passed
    // verbatim without re-quoting.
    let mut cmdline: Vec<u16> =
        Vec::with_capacity(target_wide.len() + MARKER.len() + tail.len() + 6);
    cmdline.push(b'"' as u16);
    cmdline.extend_from_slice(&target_wide[..target_wide.len() - 1]);
    cmdline.push(b'"' as u16);
    cmdline.push(b' ' as u16);
    cmdline.extend(MARKER.encode_utf16());
    if !tail.is_empty() {
        cmdline.push(b' ' as u16);
        cmdline.extend_from_slice(tail);
    }
    cmdline.push(0);

    let mut inherit_list: Vec<HANDLE> = Vec::with_capacity(3);
    let (h_in, h_out, h_err) = unsafe {
        (
            prepare_std_handle(STD_INPUT_HANDLE, &mut inherit_list),
            prepare_std_handle(STD_OUTPUT_HANDLE, &mut inherit_list),
            prepare_std_handle(STD_ERROR_HANDLE, &mut inherit_list),
        )
    };

    // Ignore Ctrl+C and Ctrl+Break before spawning so there is no window where
    // an early signal terminates the launcher ahead of the child.
    unsafe {
        SetConsoleCtrlHandler(Some(ignore_ctrl), 1);
    }

    let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };

    let created = if inherit_list.is_empty() {
        let mut si: STARTUPINFOW = unsafe { zeroed() };
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdInput = h_in;
        si.hStdOutput = h_out;
        si.hStdError = h_err;
        // SAFETY: all pointers are valid for the duration of the call; no
        // handles are inherited because `inherit_list` is empty.
        unsafe {
            CreateProcessW(
                target_wide.as_ptr(),
                cmdline.as_mut_ptr(),
                null(),
                null(),
                0,
                0,
                null(),
                null(),
                &si,
                &mut pi,
            )
        }
    } else {
        let mut attr_size: usize = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
        }
        let words = attr_size.div_ceil(size_of::<usize>());
        let mut storage = vec![0usize; words];
        let attr_ptr = storage.as_mut_ptr().cast::<c_void>();
        if unsafe { InitializeProcThreadAttributeList(attr_ptr, 1, 0, &mut attr_size) } == 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("accshift: could not prepare process attributes: {err}");
            return ExitCode::from(1);
        }
        let attr_list = AttrList {
            _storage: storage,
            ptr: attr_ptr,
        };
        if unsafe {
            UpdateProcThreadAttribute(
                attr_list.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inherit_list.as_ptr().cast::<c_void>(),
                inherit_list.len() * size_of::<HANDLE>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            let err = std::io::Error::last_os_error();
            eprintln!("accshift: could not set inherited handles: {err}");
            return ExitCode::from(1);
        }

        let mut si: STARTUPINFOEXW = unsafe { zeroed() };
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = h_in;
        si.StartupInfo.hStdOutput = h_out;
        si.StartupInfo.hStdError = h_err;
        si.lpAttributeList = attr_list.ptr;

        // SAFETY: `attr_list` and `inherit_list` outlive the `CreateProcessW`
        // call, and only the valid std handles in `inherit_list` are inherited.
        // The child is deliberately not placed in a job object because `switch`
        // spawns game launchers that must outlive the CLI command.
        unsafe {
            CreateProcessW(
                target_wide.as_ptr(),
                cmdline.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT,
                null(),
                null(),
                &si.StartupInfo,
                &mut pi,
            )
        }
    };

    if created == 0 {
        let err = std::io::Error::last_os_error();
        eprintln!("accshift: could not start {}: {err}", target.display());
        return ExitCode::from(1);
    }

    let mut exit_code: u32 = 1;
    unsafe {
        CloseHandle(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        GetExitCodeProcess(pi.hProcess, &mut exit_code);
        CloseHandle(pi.hProcess);
    }

    // Preserve the full 32-bit Windows exit status (for example
    // STATUS_CONTROL_C_EXIT on Ctrl+C) instead of truncating to u8.
    std::process::exit(exit_code as i32);
}

#[cfg(not(any(unix, windows)))]
fn launch(target: &Path) -> ExitCode {
    eprintln!("accshift: unsupported platform for {}", target.display());
    ExitCode::from(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(s: &str) -> String {
        let wide: Vec<u16> = s.encode_utf16().collect();
        String::from_utf16(command_line_tail(&wide)).expect("valid utf-16")
    }

    #[test]
    fn crt_rule_skips_unquoted_and_quoted_program_names() {
        assert_eq!(tail("accshift.exe --version"), "--version");
        assert_eq!(
            tail(r#""C:\Program Files\Accshift\accshift.exe" list steam"#),
            "list steam"
        );
        assert_eq!(
            tail(r#"C:\"Program Files"\accshift.exe   --help"#),
            "--help"
        );
        assert_eq!(tail("accshift.exe"), "");
        assert_eq!(tail(r#""C:\Accshift\accshift.exe""#), "");
    }

    #[test]
    fn crt_rule_treats_backslashes_in_argv0_as_literal_and_preserves_tail_verbatim() {
        // Backslashes never escape quotes in argv[0] under MSVC/UCRT rules.
        assert_eq!(
            tail(r#""C:\dir\" "a \"quote\"" "" "trail\\" café"#),
            r#""a \"quote\"" "" "trail\\" café"#
        );
        assert_eq!(tail("accshift.exe\t\t\"\"  \" \""), "\"\"  \" \"");
    }

    #[test]
    fn launcher_build_script_shares_cli_winres() {
        let build_rs = include_str!("../build.rs");
        assert!(build_rs.contains("../accshift-cli/build.rs"));
    }
}
