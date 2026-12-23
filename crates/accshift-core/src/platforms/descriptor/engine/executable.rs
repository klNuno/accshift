//! Finding the launcher's executable on disk, starting it and closing it.

#[allow(unused_imports)]
use super::*;
use crate::platforms::descriptor::packages;
use crate::platforms::descriptor::schema::{Launch, PackageCandidate};

impl DescriptorService {
    /// Finds the launcher binary: the user's override first, then the places
    /// the descriptor lists, in order. An override set for a launcher that was
    /// replaced since does not count.
    ///
    /// The binary itself is outside the sandbox by design. The roots bound
    /// where per-account session data is read and written; the launcher lives
    /// in Program Files and the user may point at it by hand.
    pub(super) fn resolve_executable(&self, app: &dyn AppContext) -> Result<PathBuf, String> {
        self.locate_executable(&config_bridge::path_override(app, &self.descriptor.id))
    }

    pub(super) fn locate_executable(&self, override_path: &str) -> Result<PathBuf, String> {
        self.locate_executable_of(self.profile()?, override_path)
    }

    fn locate_executable_of(
        &self,
        profile: &OsProfile,
        override_path: &str,
    ) -> Result<PathBuf, String> {
        let executable = profile
            .executable
            .as_ref()
            .ok_or_else(|| "Path management not supported".to_string())?;

        let by_hand = Some(override_path)
            .filter(|path| !path.is_empty())
            .and_then(|path| match package_of(executable, Path::new(path)) {
                // An update moves a package: the path stands for the package,
                // not for the version it was in that day.
                Some(package) => {
                    package_places(package).find_map(|place| locate_binary(&place, executable))
                }
                None => locate_binary(Path::new(path), executable),
            });
        let resolver = self.base_resolver();
        // `${SystemDrive}` is a legitimate anchor, which also reaches
        // `Windows\System32`: a shared descriptor must not turn a switch into a
        // run of `cmd.exe`. The user's own override is their choice and is not
        // filtered.
        let mut listed = candidate_places(executable, &resolver)
            .filter_map(|base| locate_binary(&base, executable))
            .filter(|found| !in_windows_directory(&resolver, found));

        let found = match by_hand {
            Some(by_hand) if self.is_successor(profile) => {
                // The old launcher's binary may still be there, under the same
                // name: only the places of the new one tell them apart.
                let listed: Vec<PathBuf> = listed.collect();
                if listed.iter().any(|place| same_file(place, &by_hand)) {
                    Some(by_hand)
                } else {
                    listed.into_iter().next()
                }
            }
            Some(by_hand) => Some(by_hand),
            None => listed.next(),
        };
        found.ok_or_else(|| format!("Could not locate {} executable", self.descriptor.name))
    }

    pub(super) fn is_successor(&self, profile: &OsProfile) -> bool {
        self.descriptor
            .current_profile()
            .is_some_and(|first| !std::ptr::eq(first, profile))
    }

    /// Whether the launcher's next generation is installed. Its binary decides,
    /// never the older one's, which a migration may leave behind.
    ///
    /// The registry is read once. A generation installed while the app runs is
    /// found where the descriptor's own paths say. A package moves with each
    /// update: Windows is asked for it every time.
    pub(super) fn has_successor(&self, next: &OsProfile) -> bool {
        #[cfg(test)]
        if let Some(hook) = self.probes.at_look.lock().unwrap().as_ref() {
            use std::sync::atomic::Ordering::SeqCst;
            hook(self.probes.looks.fetch_add(1, SeqCst));
        }
        next.executable.as_ref().is_some_and(|executable| {
            self.successor_places
                .get_or_init(|| fixed_places(executable, &self.base_resolver()).collect())
                .iter()
                .any(|place| locate_binary(place, executable).is_some())
                || executable
                    .packages()
                    .flat_map(package_places)
                    .any(|place| locate_binary(&place, executable).is_some())
        })
    }

    #[cfg(all(test, windows))]
    pub(super) fn locate_for_test(&self) -> Result<PathBuf, String> {
        self.locate_executable("")
    }

    /// Whether [`Self::launch`] would find its binary.
    pub(super) fn require_launcher(
        &self,
        app: &dyn AppContext,
        profile: &OsProfile,
    ) -> Result<(), String> {
        if profile.launch.is_some() {
            let by_hand = config_bridge::path_override(app, &self.descriptor.id);
            self.locate_executable_of(profile, &by_hand)?;
        }
        Ok(())
    }

    /// Starts the launcher the operation began on, never the other one.
    pub(super) fn launch(&self, app: &dyn AppContext, profile: &OsProfile) -> Result<(), String> {
        #[cfg(test)]
        probe(&self.probes.launches);
        let Some(launch) = profile.launch.as_ref() else {
            return Ok(());
        };
        let by_hand = config_bridge::path_override(app, &self.descriptor.id);
        let executable = self.locate_executable_of(profile, &by_hand)?;
        let mut command = launch_command(profile, launch, &executable);
        crate::os::start_launcher(&mut command).map_err(|e| {
            format!(
                "Could not launch {} {}: {e}",
                self.descriptor.name,
                executable.display()
            )
        })
    }

    pub(super) fn is_running(&self, app: &dyn AppContext) -> bool {
        let Ok(profile) = self.profile() else {
            return false;
        };
        let names = &profile.close.processes;
        !names.is_empty() && self.any_running(names, self.launcher_folders(app, profile).as_ref())
    }

    /// Where the processes of `profile` run from, `None` when their names are
    /// enough to tell them.
    pub(super) fn launcher_folders(
        &self,
        app: &dyn AppContext,
        profile: &OsProfile,
    ) -> Option<LauncherFolders> {
        let names = &profile.close.inside_install_dir;
        let executable = profile.executable.as_ref().filter(|_| !names.is_empty())?;
        let by_hand = config_bridge::path_override(app, &self.descriptor.id);
        let resolver = self.base_resolver();
        // Each place it is found at: any of them may be the one that runs.
        let binaries = fixed_places(executable, &resolver)
            .filter_map(|place| locate_binary(&place, executable))
            .filter(|found| !in_windows_directory(&resolver, found))
            .chain(self.locate_executable_of(profile, &by_hand))
            .filter(|binary| package_of(executable, binary).is_none());
        let mut folders: Vec<PathBuf> = binaries
            .filter_map(|binary| folder_of(&binary))
            .chain(executable.packages().flat_map(packages::folders))
            // Everything is inside a drive.
            .filter(|folder| folder.parent().is_some())
            .collect();
        folders.sort();
        folders.dedup();
        Some(LauncherFolders {
            real: folders
                .iter()
                .filter_map(|folder| fs::canonicalize(folder).ok())
                .collect(),
            folders,
            names: names.clone(),
            packages: executable.packages().cloned().collect(),
        })
    }

    fn any_running(&self, names: &[String], folders: Option<&LauncherFolders>) -> bool {
        #[cfg(test)]
        if let Some(open) = self.probes.open.lock().unwrap().as_ref() {
            return names.contains(open);
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        with_picks(folders, |picks| {
            crate::os::own_process_running(&refs, picks)
        })
    }

    /// When the launcher started, or what starts it while it is not there yet.
    fn started(&self, names: &[String], folders: Option<&LauncherFolders>) -> Option<u64> {
        #[cfg(test)]
        if let Some(started) = *self.probes.started.lock().unwrap() {
            return self.any_running(names, folders).then_some(started);
        }
        let look = |names: &[String]| {
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            with_picks(folders, |picks| {
                crate::os::own_process_started(&refs, picks)
            })
        };
        look(names.get(..1)?).or_else(|| look(&names[1..]))
    }

    /// Leaves a launcher that is opening its session the time to get the next
    /// one: see [`NativeHook::opening_since`](hooks::NativeHook).
    fn let_it_open(
        &self,
        app: &dyn AppContext,
        profile: &OsProfile,
        folders: Option<&LauncherFolders>,
    ) {
        let IdentitySource::NativeHook { name, paths } = &profile.identity.source else {
            return;
        };
        let Some(hook) = hooks::hook(name).filter(|hook| hook.late_session().is_some()) else {
            return;
        };
        let Ok(runtime) = self.runtime(app) else {
            return;
        };
        let ctx = runtime.hook_context(paths);
        let opening = || {
            self.started(&profile.close.processes, folders)
                .and_then(|started| hook.opening_since(&ctx, started))
                .is_some_and(|since| {
                    now_unix_ms().saturating_sub(since) < OPENING_LIMIT.as_millis() as u64
                })
        };
        // The clock may have been set back since.
        let asked = Instant::now();
        while asked.elapsed() < OPENING_LIMIT && opening() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Closes the launcher and waits for it to actually exit, so nothing races
    /// its exit-time flush of the session files to disk.
    ///
    /// `Err` when it is still there: it would go on with the session it holds
    /// in memory and may write it over whatever comes next. `closed` is set
    /// when the caller has to start the launcher again if it goes no further.
    pub(super) fn quit_and_wait(
        &self,
        app: &dyn AppContext,
        closed: &mut bool,
    ) -> Result<(), String> {
        let profile = self.profile()?;
        let close = &profile.close;
        let Some(launcher) = close.processes.first() else {
            return Ok(());
        };
        let folders = self.launcher_folders(app, profile);
        self.let_it_open(app, profile, folders.as_ref());
        // The launcher itself comes first in the list.
        let was_open = self.any_running(std::slice::from_ref(launcher), folders.as_ref());
        let refs: Vec<&str> = close.processes.iter().map(String::as_str).collect();
        #[allow(unused_mut)]
        let mut stuck = with_picks(folders.as_ref(), |picks| {
            let settle = Duration::from_millis(close.settle_ms);
            crate::os::quit_processes_and_wait(&refs, picks, close.timeout_ms, settle)
        });
        #[cfg(test)]
        stuck.extend(self.probes.stuck.lock().unwrap().iter().cloned());
        if stuck.is_empty() {
            *closed = true;
            return Ok(());
        }
        // While it runs there is nothing to start again.
        let still_open = stuck.iter().any(|name| name.eq_ignore_ascii_case(launcher));
        *closed = !still_open && (*closed || was_open);
        stuck.sort();
        stuck.dedup();
        Err(format!(
            "{}{STILL_RUNNING}{}{STILL_RUNNING_END}",
            self.descriptor.name,
            stuck.join(", ")
        ))
    }
}

/// Runs `look` with what tells the launcher's processes from others.
fn with_picks<R>(
    folders: Option<&LauncherFolders>,
    look: impl FnOnce(Option<crate::os::Picks<'_>>) -> R,
) -> R {
    let Some(folders) = folders else {
        return look(None);
    };
    let names: Vec<&str> = folders.names.iter().map(String::as_str).collect();
    look(Some(crate::os::Picks {
        names: &names,
        is_launcher: &|exe| folders.hold(exe),
    }))
}

/// The folder a binary runs from. That of a link is often one that any program
/// may be in, and the system names what the link points to.
fn folder_of(binary: &Path) -> Option<PathBuf> {
    let is_link = fs::symlink_metadata(binary).is_ok_and(|meta| meta.is_symlink());
    let target = is_link.then(|| fs::canonicalize(binary).ok()).flatten();
    let binary = target.as_deref().unwrap_or(binary);
    install_folder(binary, cfg!(target_os = "macos")).map(PathBuf::from)
}

/// The folder `binary` is in. With `bundles`, the whole macOS app around it:
/// its helpers are not beside its binary.
pub(super) fn install_folder(binary: &Path, bundles: bool) -> Option<&Path> {
    let is_bundle = |folder: &&Path| folder.extension().is_some_and(|end| end == "app");
    let parent = binary.parent()?;
    let bundle = parent.ancestors().filter(is_bundle).last();
    Some(bundle.filter(|_| bundles).unwrap_or(parent))
}

/// The folders the launcher's processes run from.
pub(super) struct LauncherFolders {
    /// The processes this is about.
    pub(super) names: Vec<String>,
    pub(super) folders: Vec<PathBuf>,
    /// The same ones, past any link.
    real: Vec<PathBuf>,
    packages: Vec<PackageCandidate>,
}

impl LauncherFolders {
    /// Whether the program `exe` is the launcher's. Nobody can say when the
    /// launcher itself is not found.
    fn hold(&self, exe: &Path) -> Option<bool> {
        let under = |exe: &Path, folders: &[PathBuf]| {
            folders.iter().any(|folder| path_starts_with(exe, folder))
        };
        // An update may have left a package running from its former folder.
        let ours = self.packages.iter().any(|package| package.names(exe))
            || under(exe, &self.folders)
            || fs::canonicalize(exe).is_ok_and(|exe| under(&exe, &self.real));
        if ours {
            return Some(true);
        }
        (!self.folders.is_empty()).then_some(false)
    }
}

/// What starts the binary that was found. An app from a package goes through
/// Windows, or it would run without its package.
pub(super) fn launch_command(profile: &OsProfile, launch: &Launch, binary: &Path) -> Command {
    let package = profile
        .executable
        .as_ref()
        .and_then(|executable| package_of(executable, binary));
    if let Some(package) = package {
        return crate::os::package_command(&package.app_user_model_id());
    }
    let mut command = Command::new(binary);
    if launch.working_directory_is_install_dir {
        if let Some(install_dir) = binary.parent() {
            command.current_dir(install_dir);
        }
    }
    command.args(launch.args_for(binary));
    command
}

/// The package `path` is in, among those the descriptor names.
pub(super) fn package_of<'a>(
    executable: &'a Executable,
    path: &Path,
) -> Option<&'a PackageCandidate> {
    executable.packages().find(|package| {
        package.names(path)
            || packages::folders(package)
                .iter()
                .any(|folder| path_starts_with(path, folder))
    })
}

/// Where the binary of a package is, for each of its installed versions.
fn package_places(package: &PackageCandidate) -> impl Iterator<Item = PathBuf> + use<> {
    let binary: PathBuf = package.binary.split(['/', '\\']).collect();
    packages::folders(package)
        .into_iter()
        .map(move |folder| folder.join(&binary))
}

/// Where the candidates point on this machine, in their order: the binary or a
/// folder around it, there or not. One that names nothing here is left out.
fn candidate_places<'a>(
    executable: &'a Executable,
    resolver: &'a PathResolver,
) -> impl Iterator<Item = PathBuf> + 'a {
    executable
        .candidates
        .iter()
        .flat_map(|candidate| places_of(candidate, resolver))
}

/// [`candidate_places`] without the packages, which an update moves.
fn fixed_places<'a>(
    executable: &'a Executable,
    resolver: &'a PathResolver,
) -> impl Iterator<Item = PathBuf> + 'a {
    executable
        .candidates
        .iter()
        .filter(|candidate| !matches!(candidate, ExecutableCandidate::Package(_)))
        .flat_map(|candidate| places_of(candidate, resolver))
}

fn places_of(candidate: &ExecutableCandidate, resolver: &PathResolver) -> Vec<PathBuf> {
    let installed = |raw: String| PathBuf::from(raw.trim().trim_end_matches(['\\', '/']));
    match candidate {
        // A candidate naming a variable this machine does not have is not
        // an error, it is a candidate that does not apply.
        ExecutableCandidate::Path { template } => resolver.resolve(template).into_iter().collect(),
        ExecutableCandidate::Registry { root, key, value } => reg::read(*root, key, value)
            .map(installed)
            .into_iter()
            .collect(),
        ExecutableCandidate::UninstallEntry {
            display_name,
            value,
        } => reg::uninstall_entries(display_name, value)
            .into_iter()
            .map(installed)
            .collect(),
        ExecutableCandidate::Package(package) => package_places(package).collect(),
    }
}

/// Whether two paths, both there, lead to one file.
fn same_file(one: &Path, other: &Path) -> bool {
    match (fs::canonicalize(one), fs::canonicalize(other)) {
        (Ok(one), Ok(other)) => one == other,
        _ => false,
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
