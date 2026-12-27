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

    // A symlink such as `/usr/local/bin/accshift` has no GUI beside it: look
    // again next to what it points to.
    let target =
        find_gui_binary(&exe).or_else(|| find_gui_binary(&std::fs::canonicalize(&exe).ok()?));
    let Some(target) = target else {
        eprintln!(
            "accshift: could not find {} beside {}",
            TARGET_NAMES[0],
            exe.display()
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
    use std::mem::{size_of, size_of_val, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{from_ref, null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetHandleInformation, SetHandleInformation, ERROR_ELEVATION_REQUIRED, HANDLE,
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Environment::GetCommandLineW;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetExitCodeProcess, InitializeProcThreadAttributeList,
        UpdateProcThreadAttribute, WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
        PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
        STARTF_FORCEOFFFEEDBACK, STARTF_USESTDHANDLES, STARTUPINFOEXW,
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

    fn fail(what: &str) -> ExitCode {
        let err = std::io::Error::last_os_error();
        eprintln!("accshift: {what}: {err}");
        ExitCode::from(1)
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

    // Killing the launcher (a caller's timeout) must end the command, as when
    // both were one process: the job ends its members once its only handle,
    // ours and never inherited, closes. What the command starts itself, a
    // game launcher above all, stays out of the job and outlives it.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    // SAFETY: `limits` is the structure this information class expects.
    if job.is_null()
        || unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
    {
        return fail("could not prepare the command's job");
    }

    let mut attr_size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut attr_size);
    }
    let mut attrs = vec![0usize; attr_size.div_ceil(size_of::<usize>())];
    let attr_list = attrs.as_mut_ptr().cast();
    // SAFETY: the buffer has the size asked for; `job` and `inherit_list`
    // outlive the `CreateProcessW` call that reads them. An empty handle list
    // is refused, so it is left out and nothing is inherited.
    let prepared = unsafe {
        InitializeProcThreadAttributeList(attr_list, 2, 0, &mut attr_size) != 0
            && UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                from_ref(&job).cast(),
                size_of_val(&job),
                null_mut(),
                null(),
            ) != 0
            && (inherit_list.is_empty()
                || UpdateProcThreadAttribute(
                    attr_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    inherit_list.as_ptr().cast(),
                    size_of_val(inherit_list.as_slice()),
                    null_mut(),
                    null(),
                ) != 0)
    };
    if !prepared {
        return fail("could not prepare process attributes");
    }

    let mut si: STARTUPINFOEXW = unsafe { zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    // No busy cursor: Windows shows one when a windowed program starts.
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_FORCEOFFFEEDBACK;
    si.StartupInfo.hStdInput = h_in;
    si.StartupInfo.hStdOutput = h_out;
    si.StartupInfo.hStdError = h_err;
    si.lpAttributeList = attr_list;

    let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: every pointer is valid for the call, and only the valid std
    // handles of `inherit_list` are inherited.
    let created = unsafe {
        CreateProcessW(
            target_wide.as_ptr(),
            cmdline.as_mut_ptr(),
            null(),
            null(),
            i32::from(!inherit_list.is_empty()),
            EXTENDED_STARTUPINFO_PRESENT,
            null(),
            null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if created == 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED as i32) {
            eprintln!(
                "accshift: {} is set to always run as administrator: use an elevated terminal, or clear that setting in its properties",
                target.display()
            );
        } else {
            eprintln!("accshift: could not start {}: {err}", target.display());
        }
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
}
