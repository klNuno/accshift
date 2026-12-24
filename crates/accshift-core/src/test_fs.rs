//! Real filesystem failures for tests, without an injection seam: an entry
//! a folder lists but whose metadata cannot be read, and a file the system
//! refuses to read until it is released.

use std::fs;
use std::path::{Path, PathBuf};

/// Makes `path` a symbolic link to itself: its folder lists it, while its
/// metadata and its bytes fail with a loop error, not `NotFound`. `false`
/// when this system does not let the test make a link (Windows without the
/// symbolic link privilege), and the caller skips the case.
pub fn link_to_itself(path: &Path) -> bool {
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(path, path);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(path, path);
    match made {
        Ok(()) => true,
        Err(error) => {
            eprintln!("no symbolic link here ({error}): the case is skipped");
            false
        }
    }
}

/// Makes `link` point to the folder `target`: a junction on Windows, which
/// needs no privilege, a symbolic link elsewhere.
pub fn link_folder(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // `mklink` reads a forward slash as an option.
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([plain(link), plain(target)])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(made.success(), "no junction at {}", link.display());
    }
}

/// Gives a file or an empty folder a reparse point that leads nowhere, as a
/// cloud drive gives the ones it manages: the system lists it, says it is no
/// link, and cannot read it without the program that owns the tag. A real cloud
/// tag needs a drive registered with the system.
#[cfg(windows)]
pub fn tag_like_a_cloud_drive(path: &Path) {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            device: *mut std::ffi::c_void,
            code: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const OPEN_REPARSE_POINT_AND_BACKUP: u32 = 0x0220_0000;
    // The tag, the length of its data (none), then the id of its owner: neither
    // the bit of the system's own tags nor the one of a link.
    let mut point = 0x0000_ACC5_u32.to_le_bytes().to_vec();
    point.extend([0; 4]);
    point.extend([0xAC; 16]);
    let file = fs::OpenOptions::new()
        .write(true)
        .custom_flags(OPEN_REPARSE_POINT_AND_BACKUP)
        .open(path)
        .unwrap();
    let mut returned = 0;
    // SAFETY: the handle and the buffers outlive the call.
    let set = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            point.as_ptr(),
            point.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert!(set != 0, "{}", std::io::Error::last_os_error());
}

/// A file holding its bytes, which no read gets while this lives: Windows
/// keeps it open with no sharing, Unix takes every permission away (and,
/// for root, whom permissions do not stop, makes it a link to itself).
/// Dropped, the file reads again with the same bytes.
pub struct Unreadable {
    path: PathBuf,
    body: Vec<u8>,
    #[cfg(windows)]
    held: Option<fs::File>,
}

impl Unreadable {
    pub fn new(path: &Path, body: &[u8]) -> Self {
        fs::write(path, body).unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            Some(
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(path)
                    .unwrap(),
            )
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::read(path).is_ok() {
                fs::remove_file(path).unwrap();
                assert!(link_to_itself(path));
            }
        }
        assert!(fs::read(path).is_err(), "{} still reads", path.display());
        Self {
            path: path.to_path_buf(),
            body: body.to_vec(),
            #[cfg(windows)]
            held,
        }
    }
}

impl Drop for Unreadable {
    fn drop(&mut self) {
        #[cfg(windows)]
        drop(self.held.take());
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&self.path);
            let _ = fs::write(&self.path, &self.body);
        }
        debug_assert!(fs::read(&self.path).is_ok_and(|bytes| bytes == self.body));
    }
}

/// A new empty folder under the temp directory, removed when dropped, also
/// by a test that panics.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: impl std::fmt::Display) -> Self {
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl std::ops::Deref for TempDir {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_temp_dir_goes_with_a_test_that_panics() {
    let made = std::sync::Mutex::new(None);
    let test = std::panic::AssertUnwindSafe(|| {
        let dir = TempDir::new("accshift-temp-dir");
        fs::write(dir.join("file"), b"left").unwrap();
        *made.lock().unwrap() = Some(dir.to_path_buf());
        std::panic::resume_unwind(Box::new(()));
    });
    assert!(std::panic::catch_unwind(test).is_err());
    let path = made.into_inner().unwrap().unwrap();
    assert!(!path.exists(), "{} was left", path.display());
}
