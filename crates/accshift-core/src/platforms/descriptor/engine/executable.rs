//! Finding the launcher's executable on disk, starting it and closing it.

use super::state_item::StateItem;
#[allow(unused_imports)]
use super::*;

impl DescriptorService {
    /// Finds the launcher binary: the user's override first, then the places
    /// the descriptor lists, in order.
    ///
    /// The binary itself is outside the sandbox by design. The roots bound
    /// where per-account session data is read and written; the launcher lives
    /// in Program Files and the user may point at it by hand.
    pub(super) fn resolve_executable(&self, app: &dyn AppContext) -> Result<PathBuf, String> {
        self.locate_executable(&config_bridge::path_override(app, &self.descriptor.id))
    }

    pub(super) fn locate_executable(&self, override_path: &str) -> Result<PathBuf, String> {
        let profile = self.profile()?;
        let executable = profile
            .executable
            .as_ref()
            .ok_or_else(|| "Path management not supported".to_string())?;

        if !override_path.is_empty() {
            if let Some(found) = locate_binary(Path::new(override_path), executable) {
                return Ok(found);
            }
        }

        let resolver = self.base_resolver();
        for candidate in &executable.candidates {
            let base = match candidate {
                ExecutableCandidate::Path { template } => match resolver.resolve(template) {
                    Ok(path) => path,
                    // A candidate naming a variable this machine does not have
                    // is not an error, it is a candidate that does not apply.
                    Err(_) => continue,
                },
                ExecutableCandidate::Registry { root, key, value } => {
                    let Some(raw) = reg::read(*root, key, value) else {
                        continue;
                    };
                    PathBuf::from(raw.trim().trim_end_matches(['\\', '/']))
                }
                ExecutableCandidate::UninstallEntry {
                    display_name,
                    value,
                } => {
                    let Some(raw) = reg::uninstall_entry(display_name, value) else {
                        continue;
                    };
                    PathBuf::from(raw.trim().trim_end_matches(['\\', '/']))
                }
            };
            if let Some(found) = locate_binary(&base, executable) {
                // `${SystemDrive}` is a legitimate anchor, which also reaches
                // `Windows\System32`: a shared descriptor must not turn a
                // switch into a run of `cmd.exe`. The user's own override
                // above is their choice and is not filtered.
                if in_windows_directory(&resolver, &found) {
                    continue;
                }
                return Ok(found);
            }
        }

        Err(format!(
            "Could not locate {} executable",
            self.descriptor.name
        ))
    }

    #[cfg(all(test, windows))]
    pub(super) fn locate_for_test(&self) -> Result<PathBuf, String> {
        self.locate_executable("")
    }

    pub(super) fn launch(&self, app: &dyn AppContext) -> Result<(), String> {
        #[cfg(test)]
        probe(&self.probes.launches);
        let profile = self.profile()?;
        let Some(launch) = profile.launch.as_ref() else {
            return Ok(());
        };
        let executable = self.resolve_executable(app)?;
        let mut command = Command::new(&executable);
        if launch.working_directory_is_install_dir {
            if let Some(install_dir) = executable.parent() {
                command.current_dir(install_dir);
            }
        }
        command.args(launch.args_for(&executable));
        crate::os::detach_stdio(&mut command).spawn().map_err(|e| {
            format!(
                "Could not launch {} {}: {e}",
                self.descriptor.name,
                executable.display()
            )
        })?;
        Ok(())
    }

    pub(super) fn process_names(&self) -> Vec<String> {
        self.profile()
            .map(|profile| profile.close.processes.clone())
            .unwrap_or_default()
    }

    pub(super) fn is_running(&self) -> bool {
        let names = self.process_names();
        if names.is_empty() {
            return false;
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        crate::os::any_process_running(&refs)
    }

    /// Closes the launcher and waits for it to actually exit, so nothing races
    /// its exit-time flush of the session files to disk.
    ///
    /// `Err` when it is still there: it would go on with the session it holds
    /// in memory and may write it over whatever comes next. `closed` is set
    /// when something did close, so the caller knows to start it again.
    ///
    /// A Windows service among the declared processes cannot be ended by an
    /// ordinary user, so it only counts while it holds a session file.
    pub(super) fn quit_and_wait(
        &self,
        app: &dyn AppContext,
        closed: &mut bool,
    ) -> Result<(), String> {
        let close = &self.profile()?.close;
        if close.processes.is_empty() {
            return Ok(());
        }
        let refs: Vec<&str> = close.processes.iter().map(String::as_str).collect();
        #[allow(unused_mut)]
        let mut stuck = crate::os::quit_processes_and_wait(
            &refs,
            close.timeout_ms,
            Duration::from_millis(close.settle_ms),
        );
        #[cfg(test)]
        stuck.extend(self.probes.stuck.lock().unwrap().iter().cloned());
        if stuck.iter().all(|process| process.service) {
            if stuck.is_empty() || !self.session_files_held(app)? {
                *closed = true;
                return Ok(());
            }
        } else {
            stuck.retain(|process| !process.service);
        }
        // The launcher itself comes first in the list. While it runs there is
        // nothing to start again.
        *closed = !stuck
            .iter()
            .any(|process| process.name.eq_ignore_ascii_case(refs[0]));
        let mut names: Vec<String> = stuck.into_iter().map(|process| process.name).collect();
        names.sort();
        names.dedup();
        Err(format!(
            "{}{STILL_RUNNING}{}{STILL_RUNNING_END}",
            self.descriptor.name,
            names.join(", ")
        ))
    }

    /// Whether another process holds one of the session files.
    fn session_files_held(&self, app: &dyn AppContext) -> Result<bool, String> {
        let runtime = self.runtime(app)?;
        for item in StateItem::all(&runtime.profile.state) {
            let live = match item {
                StateItem::File(file) => runtime.spec_path(&file.live)?,
                StateItem::Dir(dir) => runtime.spec_path(&dir.live)?,
                StateItem::Value(_) => continue,
            };
            if is_held(&live) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// True when `path` sits under the Windows directory (`System32`, `SysWOW64`
/// and the rest), wherever this machine keeps it. No launcher installs there.
fn in_windows_directory(resolver: &PathResolver, path: &Path) -> bool {
    let candidate = lexically_normalise(path);
    ["SystemRoot", "windir"].iter().any(|name| {
        resolver
            .resolve(&PathTemplate::new(format!("${{{name}}}")))
            .is_ok_and(|root| path_starts_with(&candidate, &lexically_normalise(&root)))
    })
}
