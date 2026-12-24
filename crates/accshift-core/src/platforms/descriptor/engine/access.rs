//! Write access to the folder that holds the session, for a launcher installed
//! where a user only reads.

#[allow(unused_imports)]
use super::*;

impl DescriptorService {
    /// Makes sure the session can be replaced, before anything is: asks Windows
    /// for the right to write in the folder the descriptor names when accshift
    /// has none. On an error nothing was changed, and `closed` is taken back:
    /// starting the game would show a prompt right after the one that was
    /// refused.
    pub(super) fn require_write_access(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        closed: &mut bool,
    ) -> Result<(), String> {
        let Some(folder) = &runtime.profile.state.write_access else {
            return Ok(());
        };
        match self.open_folder_for_writing(app, runtime, folder) {
            // The prompt can stay open for long, and the game be started in
            // the meantime.
            Ok(true) => self.quit_and_wait(app, closed),
            Ok(false) => Ok(()),
            Err(error) => {
                *closed = false;
                Err(error)
            }
        }
    }

    /// Whether the folder the descriptor asks for is there.
    pub(super) fn has_write_access_folder(&self, runtime: &Runtime<'_>) -> bool {
        let folder = runtime.profile.state.write_access.as_ref();
        folder.is_some_and(|folder| runtime.path(folder).is_ok_and(|folder| folder.is_dir()))
    }

    /// Whether Windows had to be asked.
    fn open_folder_for_writing(
        &self,
        app: &dyn AppContext,
        runtime: &Runtime<'_>,
        folder: &PathTemplate,
    ) -> Result<bool, String> {
        let folder = runtime.path(folder)?;
        let game = PathTemplate::new(format!("${{{INSTALL_DIR}}}"));
        let game = runtime.resolver.resolve(&game)?;
        let name = &self.descriptor.name;
        let up_to_game = || {
            folder
                .ancestors()
                .take_while(|place| path_starts_with(place, &game))
        };
        if !folder.exists() {
            // The restore makes the folder, where it may.
            let above = up_to_game().find(|place| place.is_dir());
            return match above {
                Some(above) if can_write_in(above) => Ok(false),
                _ => Err(format!("{name}{NEVER_STARTED}")),
            };
        }
        if can_write_in(&folder) {
            return Ok(false);
        }
        // The right would be given where the link leads.
        if let Some(link) = up_to_game().find(|place| place.is_symlink()) {
            return Err(format!(
                "{name}: {} is a link, and accshift asks for write access to real folders only. Nothing was changed.",
                link.display()
            ));
        }
        // The loader refuses the field anywhere else. This is the last look
        // before Windows is asked.
        if self.origin == DescriptorOrigin::Embedded {
            if let Err(error) = self.ask_for_write_access(&folder) {
                log_platform_error(
                    app,
                    &format!("{}.write_access", self.descriptor.id),
                    "Write access not granted",
                    error,
                );
            }
        }
        if can_write_in(&folder) {
            Ok(true)
        } else {
            Err(format!("{name}{WRITE_REFUSED}"))
        }
    }

    #[cfg(not(test))]
    fn ask_for_write_access(&self, folder: &Path) -> Result<(), String> {
        crate::os::grant_write_access(folder).map_err(|e| e.to_string())
    }

    #[cfg(test)]
    fn ask_for_write_access(&self, folder: &Path) -> Result<(), String> {
        self.probes.asked.lock().unwrap().push(folder.to_path_buf());
        match self.probes.grant.lock().unwrap().as_ref() {
            Some(grant) => {
                grant(folder);
                Ok(())
            }
            None => Err("refused".into()),
        }
    }
}

/// Whether accshift can do in `folder` what replacing a session takes. Tried
/// for real: what the permissions say is not what Windows allows in the end.
fn can_write_in(folder: &Path) -> bool {
    let made = folder.join(".accshift-write-probe");
    let moved = folder.join(".accshift-write-probe-moved");
    let sweep = || {
        // Left by a try that was cut, or by this one.
        for place in [&made, &moved] {
            let _ = fs::remove_dir_all(place);
        }
    };
    sweep();
    let tried = fs::create_dir(&made)
        .and_then(|()| fs::write(made.join("file"), b"accshift"))
        .and_then(|()| fs::rename(&made, &moved))
        .and_then(|()| fs::remove_dir_all(&moved));
    if tried.is_err() {
        sweep();
    }
    tried.is_ok()
}
