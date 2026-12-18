//! Where the macOS install unpacks the new `.app` and moves the running one
//! aside. Both moves are renames, which only work inside one volume.
//! Outside macOS only the tests use it.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::io;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// The unpacked new app and the folder holding the old one.
#[derive(Debug)]
pub(crate) struct Staging {
    pub new_app: TempDir,
    pub backup: TempDir,
}

impl Staging {
    /// Where the running app went.
    pub fn old_app(&self) -> PathBuf {
        self.backup.path().join("current_app")
    }
}

/// The shell command an admin runs to put the app unpacked at `new` in
/// place of the one at `app`. The old app moves aside first and comes back
/// when the new one cannot move in: a failure never leaves the user
/// without an app.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn admin_move_command(app: &str, new: &str) -> String {
    let old = sh_quote(&format!("{app}.accshift-old"));
    let app = sh_quote(app);
    let new = sh_quote(new);
    format!(
        "rm -rf {old} && mv -f {app} {old} && \
         if mv -f {new} {app}; then rm -rf {old} || true; \
         else rm -rf {app}; mv -f {old} {app}; exit 1; fi"
    )
}

/// `text` as one word of a POSIX shell.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The AppleScript that runs [`admin_move_command`] as an admin.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn admin_move_script(app: &str, new: &str) -> String {
    let command = admin_move_command(app, new)
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("do shell script \"{command}\" with administrator privileges")
}

/// How the running app was moved aside.
#[derive(Debug)]
pub(crate) enum Staged {
    /// It sits in [`Staging::old_app`]; the new app can move in.
    Moved(Staging),
    /// The rename was denied: the app is untouched and only an admin can
    /// replace it with [`Staging::new_app`].
    NeedsAdmin(Staging),
}

/// Unpacks the new app with `unpack` and moves `bundle` aside with
/// `rename` (`std::fs::rename` outside tests), in hidden temp folders beside
/// the app first, so both renames stay on its volume, then in
/// `system_temp`. A folder that takes nothing or a rename across volumes
/// moves on to the next one; a denied rename is left to an admin. On
/// failure the app is untouched and the temp folders are gone.
pub(crate) fn stage(
    bundle: &Path,
    system_temp: &Path,
    unpack: &dyn Fn(&Path) -> io::Result<()>,
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<Staged> {
    let mut roots = vec![system_temp];
    if let Some(parent) = bundle.parent().filter(|parent| *parent != system_temp) {
        roots.insert(0, parent);
    }
    let mut last_error = io::Error::from(io::ErrorKind::NotFound);
    for root in roots {
        let staging = match unpack_in(root, unpack) {
            Ok(staging) => staging,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        match rename(bundle, &staging.old_app()) {
            Ok(()) => return Ok(Staged::Moved(staging)),
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Ok(Staged::NeedsAdmin(staging));
            }
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => last_error = error,
            Err(error) => return Err(error),
        }
    }
    Err(last_error)
}

/// The two temp folders in `root`, the new app unpacked in one.
fn unpack_in(root: &Path, unpack: &dyn Fn(&Path) -> io::Result<()>) -> io::Result<Staging> {
    let backup = tempfile::Builder::new()
        .prefix(".tauri_current_app")
        .tempdir_in(root)?;
    let new_app = tempfile::Builder::new()
        .prefix(".tauri_updated_app")
        .tempdir_in(root)?;
    unpack(new_app.path())?;
    Ok(Staging { new_app, backup })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Disk {
        _root: TempDir,
        bundle: PathBuf,
        apps: PathBuf,
        temp: PathBuf,
    }

    /// `apps/Accshift.app` holding the old version, and an empty `temp`.
    fn disk() -> Disk {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("apps");
        let bundle = apps.join("Accshift.app");
        let temp = root.path().join("temp");
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::create_dir(&temp).unwrap();
        std::fs::write(bundle.join("version"), b"1.0.5").unwrap();
        Disk {
            bundle,
            apps,
            temp,
            _root: root,
        }
    }

    fn unpack(dir: &Path) -> io::Result<()> {
        std::fs::write(dir.join("version"), b"1.2.0")
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    /// A rename that fails as `kind` when its target is inside `folder`.
    fn failing_into(
        folder: PathBuf,
        kind: io::ErrorKind,
    ) -> impl Fn(&Path, &Path) -> io::Result<()> {
        move |source: &Path, target: &Path| {
            if target.starts_with(&folder) {
                Err(io::Error::from(kind))
            } else {
                std::fs::rename(source, target)
            }
        }
    }

    #[test]
    fn the_new_app_is_staged_beside_the_old_one() {
        let disk = disk();
        let Staged::Moved(staging) = stage(&disk.bundle, &disk.temp, &unpack, &|a, b| {
            std::fs::rename(a, b)
        })
        .unwrap() else {
            panic!("moved");
        };
        assert_eq!(staging.new_app.path().parent(), Some(disk.apps.as_path()));
        assert_eq!(staging.backup.path().parent(), Some(disk.apps.as_path()));
        assert_eq!(
            std::fs::read(staging.old_app().join("version")).unwrap(),
            b"1.0.5"
        );
        assert_eq!(
            std::fs::read(staging.new_app.path().join("version")).unwrap(),
            b"1.2.0"
        );
        assert!(!disk.bundle.exists());
        assert_eq!(entries(&disk.temp), 0);
    }

    /// A folder beside the app that takes nothing (read-only volume, full
    /// disk, no rights) sends the staging to the system temp folder.
    #[test]
    fn a_folder_that_takes_nothing_sends_the_staging_to_the_system_temp() {
        let disk = disk();
        let apps = disk.apps.clone();
        let unpack_outside_apps = move |dir: &Path| {
            if dir.starts_with(&apps) {
                Err(io::Error::from(io::ErrorKind::ReadOnlyFilesystem))
            } else {
                unpack(dir)
            }
        };
        let Staged::Moved(staging) =
            stage(&disk.bundle, &disk.temp, &unpack_outside_apps, &|a, b| {
                std::fs::rename(a, b)
            })
            .unwrap()
        else {
            panic!("moved");
        };
        assert_eq!(staging.new_app.path().parent(), Some(disk.temp.as_path()));
        assert_eq!(
            std::fs::read(staging.old_app().join("version")).unwrap(),
            b"1.0.5"
        );
        drop(staging);
        assert_eq!(
            entries(&disk.apps),
            0,
            "a staging folder was left beside the app"
        );
    }

    /// A rename that crosses volumes (os error 18) is no rights problem:
    /// it never asks for admin rights, it tries the next folder, and when
    /// none is left it fails with the app untouched and nothing left behind.
    #[test]
    fn a_rename_across_volumes_tries_the_next_folder_then_fails_cleanly() {
        // The app on another disk than the system temp folder.
        let other_disk = disk();
        let crosses_into_temp =
            failing_into(other_disk.temp.clone(), io::ErrorKind::CrossesDevices);
        let Staged::Moved(staging) = stage(
            &other_disk.bundle,
            &other_disk.temp,
            &unpack,
            &crosses_into_temp,
        )
        .unwrap() else {
            panic!("moved");
        };
        assert_eq!(
            staging.backup.path().parent(),
            Some(other_disk.apps.as_path())
        );
        drop(staging);

        // The app is a volume of its own: its folder is on another one.
        let disk_a = disk();
        let crosses_into_apps = failing_into(disk_a.apps.clone(), io::ErrorKind::CrossesDevices);
        let Staged::Moved(staging) =
            stage(&disk_a.bundle, &disk_a.temp, &unpack, &crosses_into_apps).unwrap()
        else {
            panic!("moved");
        };
        assert_eq!(staging.backup.path().parent(), Some(disk_a.temp.as_path()));
        drop(staging);

        let disk = disk();
        let crosses_everywhere =
            |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let error = stage(&disk.bundle, &disk.temp, &unpack, &crosses_everywhere).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
        assert_eq!(
            std::fs::read(disk.bundle.join("version")).unwrap(),
            b"1.0.5"
        );
        assert_eq!(
            entries(&disk.apps),
            1,
            "a staging folder was left beside the app"
        );
        assert_eq!(
            entries(&disk.temp),
            0,
            "a staging folder was left in the temp"
        );
    }

    /// An app on a read-only volume (a mounted disk image): nothing beside
    /// it takes a folder, its rename fails, the install stops cleanly.
    #[test]
    fn an_app_on_a_read_only_volume_stays_untouched() {
        let disk = disk();
        let apps = disk.apps.clone();
        let unpack_outside_apps = move |dir: &Path| {
            if dir.starts_with(&apps) {
                Err(io::Error::from(io::ErrorKind::ReadOnlyFilesystem))
            } else {
                unpack(dir)
            }
        };
        let read_only =
            |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::ReadOnlyFilesystem));
        let error = stage(&disk.bundle, &disk.temp, &unpack_outside_apps, &read_only).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ReadOnlyFilesystem);
        assert_eq!(
            std::fs::read(disk.bundle.join("version")).unwrap(),
            b"1.0.5"
        );
        assert_eq!(entries(&disk.apps), 1);
        assert_eq!(entries(&disk.temp), 0);
    }

    /// A denied rename keeps the admin prompt of the plugin, the app still
    /// in place.
    #[test]
    fn a_denied_rename_asks_for_admin_rights() {
        let disk = disk();
        let denied = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let Staged::NeedsAdmin(staging) =
            stage(&disk.bundle, &disk.temp, &unpack, &denied).unwrap()
        else {
            panic!("needs admin");
        };
        assert_eq!(
            std::fs::read(staging.new_app.path().join("version")).unwrap(),
            b"1.2.0"
        );
        assert_eq!(
            std::fs::read(disk.bundle.join("version")).unwrap(),
            b"1.0.5"
        );
    }

    /// A broken archive stops the install before the app moves.
    #[cfg(unix)]
    fn run_admin_move(app: &Path, new: &Path) -> bool {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(admin_move_command(
                &app.display().to_string(),
                &new.display().to_string(),
            ))
            .status()
            .unwrap()
            .success()
    }

    #[test]
    #[cfg(unix)]
    fn the_admin_move_replaces_the_app() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("Accshift.app");
        let new = root.path().join("staged");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("old"), b"old").unwrap();
        std::fs::create_dir(&new).unwrap();
        std::fs::write(new.join("new"), b"new").unwrap();

        assert!(run_admin_move(&app, &new));
        assert!(app.join("new").exists());
        assert!(!app.join("old").exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn a_failed_admin_move_puts_the_old_app_back() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("Accshift.app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("old"), b"old").unwrap();

        assert!(!run_admin_move(&app, &root.path().join("missing")));
        assert!(app.join("old").exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    /// A quote in the install path stays inside its word, in the shell and
    /// in the AppleScript string around it.
    #[test]
    #[cfg(unix)]
    fn the_admin_move_takes_a_path_with_quotes() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("It's \"mine\"; touch pwned.app");
        let new = root.path().join("staged");
        std::fs::create_dir(&app).unwrap();
        std::fs::create_dir(&new).unwrap();
        std::fs::write(new.join("new"), b"new").unwrap();

        assert!(run_admin_move(&app, &new));
        assert!(app.join("new").exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_admin_script_escapes_its_command() {
        let script = admin_move_script("/Apps/a\"b\\c.app", "/tmp/new");
        assert!(script.starts_with("do shell script \"rm -rf '/Apps/a\\\"b\\\\c.app.accshift-old'"));
        assert!(script.ends_with("\" with administrator privileges"));
    }

    #[test]
    fn a_broken_archive_leaves_the_app_in_place() {
        let disk = disk();
        let broken = |_: &Path| Err(io::Error::from(io::ErrorKind::InvalidData));
        let error = stage(&disk.bundle, &disk.temp, &broken, &|a, b| {
            std::fs::rename(a, b)
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            std::fs::read(disk.bundle.join("version")).unwrap(),
            b"1.0.5"
        );
        assert_eq!(entries(&disk.apps), 1);
        assert_eq!(entries(&disk.temp), 0);
    }
}
