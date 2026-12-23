//! Starting other programs on Linux and macOS.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::mpsc::{channel, Receiver};

/// Starts `command` apart from accshift: outside the AppImage, and in its own
/// process group so a Ctrl+C in the terminal of the CLI does not reach it. A
/// thread waits for it, or it would stay a zombie; the receiver gets its exit.
pub(super) fn start_apart(command: &mut Command) -> io::Result<Receiver<io::Result<ExitStatus>>> {
    leave_app_image(command);
    let mut child = super::detach_stdio(command).process_group(0).spawn()?;
    let (exited, exit) = channel();
    let _ = std::thread::Builder::new()
        .name("launcher-exit".into())
        .spawn(move || exited.send(child.wait()));
    Ok(exit)
}

fn leave_app_image(command: &mut Command) {
    let env: Vec<_> = std::env::vars_os()
        .map(|(name, value)| (name.into_vec(), value.into_vec()))
        .collect();
    let changes = super::appimage::changes_outside_image(&env);
    if changes.is_empty() {
        return;
    }
    for (name, value) in changes {
        let name = OsString::from_vec(name);
        match value {
            Some(value) => command.env(name, OsString::from_vec(value)),
            None => command.env_remove(name),
        };
    }
    // AppRun starts us inside the image. A launcher left there would hold the
    // mount after we exit.
    if command.get_current_dir().is_none() {
        if let Some(home) = std::env::var_os("HOME").filter(|home| Path::new(home).is_dir()) {
            command.current_dir(home);
        }
    }
}

/// `open::that_detached` for a run from the AppImage: the same openers in the
/// same order, without the image's environment. An opener that fails at once
/// leaves its turn to the next one.
#[cfg(target_os = "linux")]
pub(super) fn open_outside_image(target: &std::ffi::OsStr) -> io::Result<()> {
    let mut failure = io::Error::from(io::ErrorKind::NotFound);
    for mut command in open::commands(target) {
        let exit = match start_apart(&mut command) {
            Ok(exit) => exit,
            Err(error) => {
                failure = error;
                continue;
            }
        };
        match exit.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(Ok(status)) if !status.success() => {
                failure = io::Error::other(format!("{:?}: {status}", command.get_program()));
            }
            _ => return Ok(()),
        }
    }
    Err(failure)
}

#[cfg(test)]
mod tests {
    use super::start_apart;
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn a_started_program_is_reaped_and_leads_its_own_group() {
        let check = r#"test "$(ps -o pgid= -p $$ | tr -d ' ')" = "$$""#;
        let exit = start_apart(Command::new("sh").args(["-c", check])).unwrap();
        let status = exit.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        assert!(status.success(), "{status}");
    }

    #[test]
    fn a_missing_program_is_an_error() {
        assert!(start_apart(&mut Command::new("/nonexistent/accshift-launcher")).is_err());
    }
}
