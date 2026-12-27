//! Windows ConPTY integration test for the real `accshift_cli::attach_parent_console`
//! and `accshift_cli::run` entry points inside a `windows_subsystem = "windows"`
//! executable (mirroring `accshift-gui.exe` in release builds).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(windows)]
mod win {
    use std::ffi::{c_void, OsStr};
    use std::fs;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::Console::{
        ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, UpdateProcThreadAttribute, WaitForSingleObject,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    const MARKER: &str = "--accshift-cli";

    pub fn main() -> ExitCode {
        let mut args = std::env::args_os();
        let _exe = args.next();
        if args.next().as_deref() == Some(OsStr::new(MARKER)) {
            accshift_cli::attach_parent_console();
            return ExitCode::from(accshift_cli::run(args));
        }

        test_real_cli_human_output_in_conpty();
        ExitCode::SUCCESS
    }

    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "accshift-cli-conpty-{tag}-{}-{n}",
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

    fn run_in_conpty(cmdline_str: &str, test_dir: &std::path::Path) -> (u32, String) {
        let mut pty_in_read: HANDLE = null_mut();
        let mut pty_in_write: HANDLE = null_mut();
        let mut pty_out_read: HANDLE = null_mut();
        let mut pty_out_write: HANDLE = null_mut();

        unsafe {
            assert_ne!(
                CreatePipe(&mut pty_in_read, &mut pty_in_write, null(), 0),
                0
            );
            assert_ne!(
                CreatePipe(&mut pty_out_read, &mut pty_out_write, null(), 0),
                0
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
        assert_eq!(hr, 0, "CreatePseudoConsole failed: {hr:#x}");

        unsafe {
            CloseHandle(pty_in_read);
            CloseHandle(pty_out_write);
        }

        let out_handle = pty_out_read as usize;
        let reader = std::thread::spawn(move || {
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
                0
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
                0
            );
        }

        let mut si: STARTUPINFOEXW = unsafe { zeroed() };
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Keep cargo test's redirected pipes out of the ConPTY child so Windows
        // binds its standard handles to the pseudo console instead.
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.lpAttributeList = attr_ptr;

        // `cmd.exe` is a console-subsystem process attached to the ConPTY, and
        // `start /b /wait` keeps the GUI-subsystem child in that same console
        // while waiting for it to exit and returning its exit code.
        std::env::set_var("ACCSHIFT_CLI_TEST_DIR", test_dir);
        let wrapped = format!("cmd.exe /c start /b /wait \"\" {cmdline_str}");
        let mut cmdline: Vec<u16> = OsStr::new(&wrapped)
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
        assert_ne!(created, 0, "CreateProcessW failed: {create_err}");

        let mut exit_code: u32 = 1;
        unsafe {
            CloseHandle(pi.hThread);
            WaitForSingleObject(pi.hProcess, INFINITE);
            GetExitCodeProcess(pi.hProcess, &mut exit_code);
            CloseHandle(pi.hProcess);
            ClosePseudoConsole(hpc);
            CloseHandle(pty_in_write);
        }

        let output = reader.join().expect("reader thread");
        (exit_code, output)
    }

    fn test_real_cli_human_output_in_conpty() {
        let scratch = ScratchDir::new("human");
        let self_exe = std::env::current_exe().expect("current_exe");

        // Run `platforms` WITHOUT `--json`: `Format::resolve(false)` only
        // emits plain lines (not the `accshift.v1` JSON envelope) when
        // `std::io::stdout().is_terminal()` is true after `attach_parent_console`.
        let cmd = format!("\"{}\" {MARKER} platforms", self_exe.display());
        let (code, output) = run_in_conpty(&cmd, &scratch.0);
        assert_eq!(code, 0, "conpty cli exited {code}, output={output:?}");
        assert!(
            output.contains("steam"),
            "expected human platform list containing 'steam', got: {output:?}"
        );
        assert!(
            !output.contains("\"schema\""),
            "stdout was not detected as a terminal (got JSON envelope): {output:?}"
        );
    }
}
