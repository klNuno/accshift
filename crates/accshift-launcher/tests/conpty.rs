//! Windows ConPTY integration test for `accshift-launcher` + a real
//! `windows_subsystem = "windows"` child binary.
//!
//! Because this test binary is built with `windows_subsystem = "windows"` on
//! Windows, Windows does not auto-attach it to a parent console when spawned
//! by `accshift.exe`. It exercises the exact `AttachConsole` + handle
//! preservation path inside a real ConPTY pseudo console.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::ffi::{c_void, OsStr, OsString};
    use std::fs;
    use std::io::Write;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetHandleInformation, HANDLE, INVALID_HANDLE_VALUE, STATUS_CONTROL_C_EXIT,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows_sys::Win32::System::Console::{
        ClosePseudoConsole, CreatePseudoConsole, GetConsoleMode, GetStdHandle,
        SetConsoleCtrlHandler, SetConsoleMode, COORD, ENABLE_ECHO_INPUT, HPCON, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
        EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    const MARKER: &str = "--accshift-cli";

    pub fn main() -> ExitCode {
        let mut args = std::env::args_os();
        let _exe = args.next();
        if args.next().as_deref() == Some(OsStr::new(MARKER)) {
            return run_gui_child(args);
        }

        test_conpty_tty_and_human_output();
        test_conpty_preserves_redirected_stdout();
        test_pin_prompt_answers_and_ctrl_c();
        ExitCode::SUCCESS
    }

    fn valid_std_handle(kind: u32) -> Option<HANDLE> {
        let h = unsafe { GetStdHandle(kind) };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut flags: u32 = 0;
        if unsafe { GetHandleInformation(h, &mut flags) } == 0 {
            return None;
        }
        Some(h)
    }

    fn is_console(kind: u32) -> bool {
        let Some(h) = valid_std_handle(kind) else {
            return false;
        };
        let mut mode: u32 = 0;
        unsafe { GetConsoleMode(h, &mut mode) != 0 }
    }

    fn test_echo_toggle() -> bool {
        let Some(h) = valid_std_handle(STD_INPUT_HANDLE) else {
            return false;
        };
        let mut mode: u32 = 0;
        if unsafe { GetConsoleMode(h, &mut mode) } == 0 {
            return false;
        }
        if unsafe { SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) } == 0 {
            return false;
        }
        unsafe { SetConsoleMode(h, mode) != 0 }
    }

    fn run_gui_child(mut args: impl Iterator<Item = OsString>) -> ExitCode {
        accshift_cli::attach_parent_console();
        let mode = args
            .next()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stdout_tty = is_console(STD_OUTPUT_HANDLE);
        let stdin_tty = is_console(STD_INPUT_HANDLE);

        match mode.as_str() {
            // The real command, as the GUI runs it.
            "switch" => ExitCode::from(accshift_cli::run(
                std::iter::once(OsString::from(mode)).chain(args),
            )),
            "tty-check" => {
                let echo_ok = test_echo_toggle();
                println!(
                    "ACCSHIFT_CONPTY_OK stdout_tty={stdout_tty} stdin_tty={stdin_tty} echo_ok={echo_ok} utf8=café"
                );
                let _ = std::io::stdout().flush();
                if stdout_tty && stdin_tty && echo_ok {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(10)
                }
            }
            "redirect-check" => {
                println!(
                    "ACCSHIFT_REDIRECT_OK stdout_tty={stdout_tty} stdin_tty={stdin_tty} utf8=café"
                );
                let _ = std::io::stdout().flush();
                if !stdout_tty && stdin_tty {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(11)
                }
            }
            _ => ExitCode::from(2),
        }
    }

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "accshift-conpty-test-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create scratch dir");
            Self(path)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup_pair(tag: &str) -> (ScratchDir, PathBuf) {
        let dir = ScratchDir::new(tag);
        let launcher_dst = dir.0.join("accshift.exe");
        let gui_dst = dir.0.join("accshift-gui.exe");
        fs::copy(env!("CARGO_BIN_EXE_accshift"), &launcher_dst).expect("copy launcher");
        fs::copy(std::env::current_exe().expect("current_exe"), &gui_dst).expect("copy gui");
        (dir, launcher_dst)
    }

    fn run_in_conpty(cmdline_str: &str) -> (u32, String) {
        run_in_conpty_typing(cmdline_str, None)
    }

    /// `typed` is a text to wait for on the screen, then the keys to send.
    fn run_in_conpty_typing(
        cmdline_str: &str,
        typed: Option<(&'static str, &'static [u8])>,
    ) -> (u32, String) {
        let mut pty_in_read: HANDLE = null_mut();
        let mut pty_in_write: HANDLE = null_mut();
        let mut pty_out_read: HANDLE = null_mut();
        let mut pty_out_write: HANDLE = null_mut();

        unsafe {
            assert_ne!(
                CreatePipe(&mut pty_in_read, &mut pty_in_write, null(), 0),
                0,
                "CreatePipe in"
            );
            assert_ne!(
                CreatePipe(&mut pty_out_read, &mut pty_out_write, null(), 0),
                0,
                "CreatePipe out"
            );
        }

        let mut hpc: HPCON = 0;
        let hr = unsafe {
            CreatePseudoConsole(
                COORD { X: 120, Y: 30 },
                pty_in_read,
                pty_out_write,
                0,
                &mut hpc,
            )
        };
        assert_eq!(hr, 0, "CreatePseudoConsole failed with HRESULT {hr:#x}");

        // Close the ConPTY-side ends in our process so `ClosePseudoConsole`
        // closes the last writer and the reader thread hits EOF cleanly.
        unsafe {
            CloseHandle(pty_in_read);
            CloseHandle(pty_out_write);
        }

        let out_handle = pty_out_read as usize;
        let in_handle = pty_in_write as usize;
        let reader = std::thread::spawn(move || {
            let mut typed = typed;
            let handle = out_handle as HANDLE;
            let mut collected = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let mut read = 0u32;
                let ok = unsafe {
                    ReadFile(
                        handle,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut read,
                        null_mut(),
                    )
                };
                if ok == 0 || read == 0 {
                    break;
                }
                collected.extend_from_slice(&buf[..read as usize]);
                if let Some((prompt, keys)) = typed {
                    if String::from_utf8_lossy(&collected).contains(prompt) {
                        typed = None;
                        let mut written = 0u32;
                        let ok = unsafe {
                            WriteFile(
                                in_handle as HANDLE,
                                keys.as_ptr(),
                                keys.len() as u32,
                                &mut written,
                                null_mut(),
                            )
                        };
                        assert_ne!(ok, 0, "write keys to the console");
                    }
                }
            }
            unsafe {
                CloseHandle(handle);
            }
            String::from_utf8_lossy(&collected).into_owned()
        });

        let mut attr_size: usize = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
        }
        let mut storage = vec![0usize; attr_size.div_ceil(size_of::<usize>())];
        let attr_ptr: LPPROC_THREAD_ATTRIBUTE_LIST = storage.as_mut_ptr().cast::<c_void>();
        unsafe {
            assert_ne!(
                InitializeProcThreadAttributeList(attr_ptr, 1, 0, &mut attr_size),
                0,
                "InitializeProcThreadAttributeList"
            );
            assert_ne!(
                UpdateProcThreadAttribute(
                    attr_ptr,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    hpc as *const c_void,
                    size_of::<HPCON>(),
                    null_mut(),
                    null(),
                ),
                0,
                "UpdateProcThreadAttribute PSEUDOCONSOLE"
            );
        }

        let mut si: STARTUPINFOEXW = unsafe { zeroed() };
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Keep cargo test's redirected pipes out of the ConPTY child so Windows
        // binds its standard handles to the pseudo console instead.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.lpAttributeList = attr_ptr;

        let mut cmdline: Vec<u16> = OsStr::new(cmdline_str)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };
        let created = unsafe {
            CreateProcessW(
                null(),
                cmdline.as_mut_ptr(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT,
                null(),
                null(),
                &si.StartupInfo,
                &mut pi,
            )
        };
        let create_err = std::io::Error::last_os_error();
        unsafe {
            DeleteProcThreadAttributeList(attr_ptr);
        }
        assert_ne!(
            created, 0,
            "CreateProcessW under ConPTY failed: {create_err}"
        );

        let mut exit_code: u32 = 1;
        let ended = unsafe {
            CloseHandle(pi.hThread);
            let ended = WaitForSingleObject(pi.hProcess, 60_000);
            GetExitCodeProcess(pi.hProcess, &mut exit_code);
            CloseHandle(pi.hProcess);
            ClosePseudoConsole(hpc);
            CloseHandle(pty_in_write);
            ended
        };

        let output = reader.join().expect("reader thread");
        assert_eq!(ended, WAIT_OBJECT_0, "still running: {output:?}");
        (exit_code, output)
    }

    fn test_conpty_tty_and_human_output() {
        let (_dir, launcher) = setup_pair("tty");
        let cmd = format!("\"{}\" tty-check", launcher.display());
        let (code, output) = run_in_conpty(&cmd);
        assert_eq!(code, 0, "conpty tty-check exited {code}, output={output:?}");
        assert!(
            output.contains("ACCSHIFT_CONPTY_OK stdout_tty=true stdin_tty=true echo_ok=true"),
            "missing expected ConPTY output: {output:?}"
        );
        assert!(
            output.contains("utf8=café"),
            "UTF-8 output corrupted in ConPTY: {output:?}"
        );
    }

    fn test_conpty_preserves_redirected_stdout() {
        let (dir, launcher) = setup_pair("redirect");
        let out_file = dir.0.join("out.txt");
        let cmd = format!(
            "cmd.exe /c \"\"{}\" redirect-check > \"{}\"\"",
            launcher.display(),
            out_file.display()
        );
        let (code, pty_output) = run_in_conpty(&cmd);
        assert_eq!(
            code, 0,
            "conpty redirect-check exited {code}, pty={pty_output:?}"
        );
        let file_text = fs::read_to_string(&out_file).expect("read redirected out.txt");
        assert!(
            file_text.contains("ACCSHIFT_REDIRECT_OK stdout_tty=false stdin_tty=true utf8=café"),
            "redirected stdout was clobbered or lost: file={file_text:?} pty={pty_output:?}"
        );
    }

    /// The hidden PIN question of a real `switch`: a wrong PIN is read and
    /// refused, Ctrl+C ends the command and the launcher with it.
    fn test_pin_prompt_answers_and_ctrl_c() {
        // A release build ignores the test folder and would read the real one.
        if !cfg!(debug_assertions) {
            return;
        }
        let (dir, launcher) = setup_pair("pin");
        let config = dir.0.join("config");
        let root = Some(config.clone());
        let app_dirs = accshift_core::app_dirs::AppDirs::new(accshift_core::app_dirs::BaseDirs {
            config: root.clone(),
            data: root.clone(),
            local_data: root.clone(),
            cache: root,
        });
        let settings = accshift_core::storage::client_store_path(
            &app_dirs,
            accshift_core::storage::STORE_SETTINGS,
        )
        .expect("settings path");
        let hash = accshift_core::pin::hash_pin_code("1234").expect("hash");
        fs::create_dir_all(settings.parent().expect("settings parent")).expect("create config");
        fs::write(
            &settings,
            format!(r#"{{"pinEnabled":true,"pinHash":"{hash}"}}"#),
        )
        .expect("write settings");
        std::env::set_var("ACCSHIFT_CLI_TEST_DIR", &config);
        // A parent that ignores Ctrl+C passes that on to its children.
        unsafe { SetConsoleCtrlHandler(None, 0) };

        let cmd = format!("\"{}\" switch roblox no-such-account", launcher.display());
        let (code, output) = run_in_conpty_typing(&cmd, Some(("Enter PIN:", b"0000\r")));
        assert_eq!(code, 6, "wrong PIN: {output:?}");
        assert!(output.contains("Incorrect PIN"), "{output:?}");
        assert!(!output.contains("0000"), "the PIN was shown: {output:?}");

        let (code, output) = run_in_conpty_typing(&cmd, Some(("Enter PIN:", b"\x03")));
        assert_eq!(code, STATUS_CONTROL_C_EXIT as u32, "Ctrl+C: {output:?}");
    }
}
