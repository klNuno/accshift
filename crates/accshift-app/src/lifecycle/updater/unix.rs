//! The Linux and macOS installs, as `tauri-plugin-updater` 2.11.0 does
//! them. Unlike Windows, nothing exits: the
//! caller relaunches once the files are replaced.
//!
//! Only `std`, `tempfile`, `infer`, `flate2`, `tar`, `dirs` and `osakit`:
//! the file is type-checked for Linux and macOS from Windows by a stub crate
//! that includes it by path.

use super::error::{UpdaterError, UpdaterResult};
use super::Installer;
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// `run_on_main_thread` of the app; the macOS admin prompt runs there.
pub type MainThread<'a> = &'a dyn Fn(Box<dyn FnOnce() + Send>) -> Result<(), String>;

/// Linux: deb and rpm bundles go through the
/// package manager, everything else is an AppImage.
#[cfg(target_os = "linux")]
pub fn install_files(
    installer: Option<Installer>,
    extract_path: &Path,
    bytes: &[u8],
    unattended: bool,
    _main_thread: MainThread<'_>,
) -> UpdaterResult<()> {
    match installer {
        // The package manager asks for a password.
        Some(Installer::Deb | Installer::Rpm) if unattended => Err(UpdaterError::NeedsPrompt),
        Some(Installer::Deb) => install_deb(extract_path, bytes),
        Some(Installer::Rpm) => install_rpm(extract_path, bytes),
        _ => install_appimage(extract_path, bytes),
    }
}

/// Replaces the AppImage: the old one moves to a temp folder on its mount
/// point, the new one is written (or unpacked from a `.tar.gz`), and the old
/// one moves back when that fails.
#[cfg(target_os = "linux")]
fn install_appimage(extract_path: &Path, bytes: &[u8]) -> UpdaterResult<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let extract_path_metadata = extract_path.metadata()?;

    for location in tmp_dir_locations(extract_path) {
        let Some(location) = location else { continue };
        let tmp_dir = tempfile::Builder::new()
            .prefix("tauri_current_app")
            .tempdir_in(location)?;
        let tmp_dir_metadata = tmp_dir.path().metadata()?;
        if extract_path_metadata.dev() != tmp_dir_metadata.dev() {
            continue;
        }
        let mut perms = tmp_dir_metadata.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(tmp_dir.path(), perms)?;

        let tmp_app_image = tmp_dir.path().join("current_app.AppImage");
        let permissions = std::fs::metadata(extract_path)?.permissions();
        std::fs::rename(extract_path, &tmp_app_image)?;

        if infer::archive::is_gz(bytes) {
            let decoder = flate2::read::GzDecoder::new(Cursor::new(bytes));
            let mut archive = tar::Archive::new(decoder);
            for mut entry in archive.entries()?.flatten() {
                if let Ok(path) = entry.path() {
                    if path.extension() == Some(std::ffi::OsStr::new("AppImage")) {
                        if let Err(err) = entry.unpack(extract_path) {
                            std::fs::rename(&tmp_app_image, extract_path)?;
                            return Err(err.into());
                        }
                        return Ok(());
                    }
                }
            }
            std::fs::rename(&tmp_app_image, extract_path)?;
            return Err(UpdaterError::BinaryNotFoundInArchive);
        }

        return match std::fs::write(extract_path, bytes)
            .and_then(|_| std::fs::set_permissions(extract_path, permissions))
        {
            Err(err) => {
                std::fs::rename(&tmp_app_image, extract_path)?;
                Err(err.into())
            }
            Ok(()) => Ok(()),
        };
    }
    Err(UpdaterError::TempDirNotOnSameMountPoint)
}

/// The three temp locations, in order.
#[cfg(target_os = "linux")]
fn tmp_dir_locations(extract_path: &Path) -> [Option<PathBuf>; 3] {
    [
        Some(std::env::temp_dir()),
        dirs::cache_dir(),
        extract_path.parent().map(Path::to_path_buf),
    ]
}

/// Installs a `.deb` through the package manager.
#[cfg(target_os = "linux")]
fn install_deb(extract_path: &Path, bytes: &[u8]) -> UpdaterResult<()> {
    if !infer::archive::is_deb(bytes) {
        return Err(UpdaterError::InvalidUpdaterFormat);
    }
    try_tmp_locations(extract_path, bytes, "dpkg", "-i", "deb")
}

/// Installs a `.rpm` through the package manager.
#[cfg(target_os = "linux")]
fn install_rpm(extract_path: &Path, bytes: &[u8]) -> UpdaterResult<()> {
    if !infer::archive::is_rpm(bytes) {
        return Err(UpdaterError::InvalidUpdaterFormat);
    }
    try_tmp_locations(extract_path, bytes, "rpm", "-U", "rpm")
}

/// Writes the package to the first temp location that takes it, then
/// installs it from there.
#[cfg(target_os = "linux")]
fn try_tmp_locations(
    extract_path: &Path,
    bytes: &[u8],
    install_cmd: &str,
    install_arg: &str,
    package_extension: &str,
) -> UpdaterResult<()> {
    for location in tmp_dir_locations(extract_path).into_iter().flatten() {
        let prefix = format!("tauri_{package_extension}_update");
        if let Ok(tmp_dir) = tempfile::Builder::new()
            .prefix(&prefix)
            .tempdir_in(location)
        {
            let pkg_path = tmp_dir.path().join(format!("package.{package_extension}"));
            if std::fs::write(&pkg_path, bytes).is_ok() {
                return try_install_with_privileges(&pkg_path, install_cmd, install_arg);
            }
        }
    }
    Err(UpdaterError::TempDirNotFound)
}

/// Runs the package install as root: pkexec, then a zenity or kdialog password
/// fed to `sudo -S`, then terminal sudo.
#[cfg(target_os = "linux")]
fn try_install_with_privileges(
    pkg_path: &Path,
    install_cmd: &str,
    install_arg: &str,
) -> UpdaterResult<()> {
    use std::process::Command;
    if let Ok(status) = Command::new("pkexec")
        .arg(install_cmd)
        .arg(install_arg)
        .arg(pkg_path)
        .status()
    {
        if status.success() {
            return Ok(());
        }
    }
    if let Ok(password) = get_password_graphically() {
        if install_with_sudo(pkg_path, &password, install_cmd, install_arg)? {
            return Ok(());
        }
    }
    let status = Command::new("sudo")
        .arg(install_cmd)
        .arg(install_arg)
        .arg(pkg_path)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(UpdaterError::PackageInstallFailed)
    }
}

/// Asks for the password through zenity, then kdialog.
#[cfg(target_os = "linux")]
fn get_password_graphically() -> UpdaterResult<String> {
    use std::process::Command;
    if let Ok(output) = Command::new("zenity")
        .args([
            "--password",
            "--title=Authentication Required",
            "--text=Enter your password to install the update:",
        ])
        .output()
    {
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
        }
    }
    if let Ok(output) = Command::new("kdialog")
        .args(["--password", "Enter your password to install the update:"])
        .output()
    {
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
        }
    }
    Err(UpdaterError::AuthenticationFailed)
}

/// Runs the install through `sudo -S`, the password on its stdin.
#[cfg(target_os = "linux")]
fn install_with_sudo(
    pkg_path: &Path,
    password: &str,
    install_cmd: &str,
    install_arg: &str,
) -> UpdaterResult<bool> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("sudo")
        .arg("-S")
        .arg(install_cmd)
        .arg(install_arg)
        .arg(pkg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        writeln!(stdin, "{password}")?;
    }
    Ok(child.wait()?.success())
}

/// macOS: unpack the `.app.tar.gz` without
/// its first path component, move the current app aside, move the new one
/// in, asking for admin rights through AppleScript when the move is denied.
/// The staging sits beside the app when it can (`staging.rs`): a
/// rename across volumes fails (os error 18).
#[cfg(target_os = "macos")]
pub fn install_files(
    _installer: Option<Installer>,
    extract_path: &Path,
    bytes: &[u8],
    unattended: bool,
    main_thread: MainThread<'_>,
) -> UpdaterResult<()> {
    use super::staging::{stage, Staged};
    use flate2::read::GzDecoder;

    let unpack = |dir: &Path| -> std::io::Result<()> {
        let mut archive = tar::Archive::new(GzDecoder::new(Cursor::new(bytes)));
        for entry in archive.entries()? {
            let mut entry = entry?;
            let collected_path: PathBuf = entry.path()?.iter().skip(1).collect();
            let extraction_path = dir.join(&collected_path);
            if let Some(parent) = extraction_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            entry.unpack(&extraction_path)?;
        }
        Ok(())
    };
    let rename = |from: &Path, to: &Path| std::fs::rename(from, to);
    let (staging, need_authorization) =
        match stage(extract_path, &std::env::temp_dir(), &unpack, &rename)? {
            Staged::Moved(staging) => (staging, false),
            Staged::NeedsAdmin(staging) => (staging, true),
        };
    let tmp_extract_dir = &staging.new_app;

    if need_authorization && unattended {
        // Dropping the staging deletes the unpacked app.
        return Err(UpdaterError::NeedsPrompt);
    }
    if need_authorization {
        let apple_script = format!(
            "do shell script \"{}\" with administrator privileges",
            super::staging::admin_move_command(
                &extract_path.display().to_string(),
                &tmp_extract_dir.path().display().to_string(),
            )
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let res = main_thread(Box::new(move || {
            let mut script =
                osakit::Script::new_from_source(osakit::Language::AppleScript, &apple_script);
            let result = script
                .compile()
                .map_err(|e| e.to_string())
                .and_then(|()| script.execute().map(|_| ()).map_err(|e| e.to_string()));
            let _ = tx.send(result);
        }));
        let result = rx.recv().unwrap_or_else(|_| Err("no answer".into()));
        if res.is_err() || result.is_err() {
            std::fs::remove_dir_all(tmp_extract_dir.path()).ok();
            return Err(UpdaterError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Failed to move the new app into place",
            )));
        }
    } else {
        let backup = staging.old_app();
        if let Err(error) =
            super::move_new_app_into_place(tmp_extract_dir.path(), extract_path, &backup)
        {
            // The backup could not go back either: keep its folder rather
            // than let the drop delete the only copy of the app.
            if backup.exists() {
                let _ = staging.backup.keep();
            }
            return Err(error.into());
        }
    }

    let _ = std::process::Command::new("touch")
        .arg(extract_path)
        .status();
    Ok(())
}
