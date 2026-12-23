//! The apply phase of a restore: steps, the undo journal and rollback.

#[allow(unused_imports)]
use super::*;

/// One change a restore makes to the live state, decided and staged before
/// any of them is applied.
pub(super) enum RestoreStep {
    File {
        staging: PathBuf,
        live: PathBuf,
        remove_live_first: bool,
    },
    RemoveFile {
        live: PathBuf,
    },
    Dir {
        staging: PathBuf,
        live: PathBuf,
    },
    RemoveDir {
        live: PathBuf,
    },
    Value {
        item: RegistryItem,
        data: reg::SavedValue,
    },
    RemoveValue {
        item: RegistryItem,
    },
    Credential {
        target: String,
        credential: Credential,
    },
    RemoveCredential {
        target: String,
    },
}

/// How to take back one step, decided before any of them runs and written to
/// the journal. It also holds for a step that never ran, or stopped halfway.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Undo {
    /// Put `backup` back at `live`, or remove `live` when nothing was there.
    File {
        live: PathBuf,
        backup: Option<PathBuf>,
    },
    Dir {
        live: PathBuf,
        backup: Option<PathBuf>,
    },
    Value {
        item: RegistryItem,
        /// Raw, so an empty or non-string value is written back rather than
        /// deleted.
        previous: Option<SealedValue>,
    },
    Credential {
        target: String,
        /// The whole entry, encrypted.
        previous: Option<Vec<u8>>,
    },
}

/// A registry value as the journal holds it: it may be a credential.
#[derive(Serialize, Deserialize)]
pub(super) struct SealedValue {
    kind: u32,
    data: Vec<u8>,
}

impl SealedValue {
    fn seal(value: &reg::RawValue) -> Result<Self, String> {
        let (kind, data) = value.to_parts();
        Ok(Self {
            kind,
            data: crate::secrets::encrypt_bytes(&data).map_err(|e| e.to_string())?,
        })
    }

    fn open(&self) -> Result<reg::RawValue, String> {
        let data = crate::secrets::decrypt_bytes(&self.data).map_err(|e| e.to_string())?;
        reg::RawValue::from_parts(self.kind, data)
            .ok_or_else(|| "Unknown registry value type".to_string())
    }
}

impl Undo {
    /// What takes `step` back, from the live state as it is now.
    pub(super) fn of(step: &RestoreStep) -> Result<Self, String> {
        Ok(match step {
            RestoreStep::File { live, .. } | RestoreStep::RemoveFile { live } => Undo::File {
                live: live.clone(),
                backup: live.exists().then(|| free_backup_path(live)),
            },
            RestoreStep::Dir { live, .. } | RestoreStep::RemoveDir { live } => Undo::Dir {
                live: live.clone(),
                backup: live.exists().then(|| free_backup_path(live)),
            },
            RestoreStep::Value { item, .. } | RestoreStep::RemoveValue { item } => Undo::Value {
                item: item.clone(),
                previous: reg::read_raw(item.root, &item.key, &item.value)
                    .map(|value| SealedValue::seal(&value))
                    .transpose()?,
            },
            RestoreStep::Credential { target, .. } | RestoreStep::RemoveCredential { target } => {
                Undo::Credential {
                    target: target.clone(),
                    previous: cred::read(target)?
                        .map(|found| {
                            crate::secrets::encrypt_bytes(&found.to_bytes()?)
                                .map_err(|e| e.to_string())
                        })
                        .transpose()?,
                }
            }
        })
    }

    /// The file or folder it writes, `None` for a value or a credential.
    pub(super) fn live(&self) -> Option<&Path> {
        match self {
            Undo::File { live, .. } | Undo::Dir { live, .. } => Some(live),
            Undo::Value { .. } | Undo::Credential { .. } => None,
        }
    }

    fn undo(&self) -> Result<(), String> {
        match self {
            // The live item was never moved, or is already back.
            Undo::File {
                backup: Some(backup),
                ..
            }
            | Undo::Dir {
                backup: Some(backup),
                ..
            } if !backup.exists() => Ok(()),
            Undo::File { live, backup } => match backup {
                Some(backup) => put_file(backup, live, true),
                None => remove(live),
            },
            Undo::Dir { live, backup } => {
                remove(live)?;
                match backup {
                    Some(backup) => fs::rename(backup, live)
                        .map_err(|e| format!("Could not put back {}: {e}", live.display())),
                    None => Ok(()),
                }
            }
            Undo::Value { item, previous } => {
                let current = reg::read_raw(item.root, &item.key, &item.value);
                match previous {
                    Some(previous) => {
                        let value = previous.open()?;
                        if current.is_some_and(|now| now.to_parts() == value.to_parts()) {
                            return Ok(());
                        }
                        reg::write_raw(item.root, &item.key, &item.value, &value)
                    }
                    None => {
                        reg::delete(item.root, &item.key, &item.value);
                        Ok(())
                    }
                }
            }
            Undo::Credential { target, previous } => match previous {
                Some(sealed) => {
                    let opened =
                        crate::secrets::decrypt_bytes(sealed).map_err(|e| e.to_string())?;
                    let previous = Credential::from_bytes(&opened)?;
                    if cred::read(target)?.is_some_and(|now| now == previous) {
                        return Ok(());
                    }
                    cred::write(target, &previous)
                }
                None => cred::delete(target),
            },
        }
    }

    /// The restore went through: the outgoing session's copy goes.
    pub(super) fn forget_backup(&self) -> Result<(), String> {
        self.backup().map_or(Ok(()), remove)
    }

    pub(super) fn backup(&self) -> Option<&Path> {
        match self {
            Undo::File { backup, .. } | Undo::Dir { backup, .. } => backup.as_deref(),
            Undo::Value { .. } | Undo::Credential { .. } => None,
        }
    }

    /// Whether the copy it names is one a restore makes, beside its item.
    pub(super) fn backup_is_ours(&self) -> bool {
        let (Some(live), Some(backup)) = (self.live(), self.backup()) else {
            return true;
        };
        let name = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        };
        let ours = name(&first_backup_path(live));
        backup.parent() == live.parent()
            && name(backup)
                .zip(ours)
                .is_some_and(|(name, ours)| name.starts_with(&ours))
    }
}

pub(super) fn apply_restore_step(step: &RestoreStep, undo: &Undo) -> Result<(), String> {
    match step {
        RestoreStep::File {
            staging,
            live,
            remove_live_first,
        } => {
            move_aside(live, undo.backup())?;
            put_file(staging, live, *remove_live_first)
        }
        RestoreStep::RemoveFile { live } | RestoreStep::RemoveDir { live } => {
            move_aside(live, undo.backup())
        }
        RestoreStep::Dir { staging, live } => {
            move_aside(live, undo.backup())?;
            if let Some(parent) = live.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create directory {}: {e}", parent.display()))?;
            }
            if fs::rename(staging, live).is_err() {
                // Cross-volume rename or a lingering lock: copy the already
                // decrypted staging tree instead, then drop the staging dir.
                crate::fs_utils::copy_dir_recursive(staging, live, &[])?;
                let _ = fs::remove_dir_all(staging);
            }
            Ok(())
        }
        RestoreStep::Value { item, data } => data.write(item.root, &item.key, &item.value),
        RestoreStep::RemoveValue { item } => {
            reg::delete(item.root, &item.key, &item.value);
            match reg::read_raw(item.root, &item.key, &item.value) {
                Some(_) => Err(format!(
                    "Could not remove {}",
                    reg::display(item.root, &item.key, &item.value)
                )),
                None => Ok(()),
            }
        }
        RestoreStep::Credential { target, credential } => cred::write(target, credential),
        RestoreStep::RemoveCredential { target } => cred::delete(target),
    }
}

/// Undoes the steps, last first, and keeps in `steps` the ones that could not
/// be. Returns why. A step undone by a copy may leave its backup: they all go
/// to `copies`, to be deleted.
pub(super) fn roll_back(steps: &mut Vec<Undo>, copies: &mut Vec<PathBuf>) -> Vec<String> {
    let mut failures = Vec::new();
    let mut left: Vec<Undo> = std::mem::take(steps)
        .into_iter()
        .rev()
        .filter(|step| match step.undo() {
            Ok(()) => {
                copies.extend(step.backup().map(PathBuf::from));
                false
            }
            Err(error) => {
                failures.push(error);
                true
            }
        })
        .collect();
    left.reverse();
    *steps = left;
    failures
}

/// Deletes a file or a folder. One that is not there is a success.
pub(super) fn remove(path: &Path) -> Result<(), String> {
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Could not remove {}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Where the outgoing session's copy of a live path waits until the restore
/// either goes through or is undone. A copy no journal accounts for may be the
/// last one of a session, so its name is not reused.
fn free_backup_path(live: &Path) -> PathBuf {
    let first = first_backup_path(live);
    if !first.exists() {
        return first;
    }
    (2u32..)
        .map(|n| {
            let mut numbered = first.file_name().unwrap_or_default().to_os_string();
            numbered.push(format!("-{n}"));
            live.with_file_name(numbered)
        })
        .find(|path| !path.exists())
        .unwrap_or(first)
}

fn first_backup_path(live: &Path) -> PathBuf {
    let mut name = live.file_name().unwrap_or_default().to_os_string();
    name.push(".accshift-restore-old");
    live.with_file_name(name)
}

/// Moves a live file or directory to `backup`. Nothing to do without one:
/// there was nothing there.
fn move_aside(live: &Path, backup: Option<&Path>) -> Result<(), String> {
    let Some(backup) = backup else {
        return Ok(());
    };
    match fs::rename(live, backup) {
        // It went with the folder around it, another item of the session.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) if live.is_dir() => {
            return Err(format!("Could not remove {}: {e}", live.display()));
        }
        Err(_) => {}
        Ok(()) => return Ok(()),
    }
    // A file that refuses a rename may still be copied and removed. The copy
    // appears whole or not at all: an undo trusts any copy it finds.
    let data = fs::read(live).map_err(|e| format!("Could not back up {}: {e}", live.display()))?;
    crate::storage::write_bytes_atomic(backup, &data)?;
    remove(live).inspect_err(|_| {
        let _ = fs::remove_file(backup);
    })
}

/// Moves `source` to `dest`, falling back to a copy.
pub(super) fn put_file(source: &Path, dest: &Path, remove_dest_first: bool) -> Result<(), String> {
    if remove_dest_first {
        // Files the OS marks hidden or system cannot be replaced in place on
        // Windows, so the live copy goes first.
        let _ = fs::remove_file(dest);
    }
    if fs::rename(source, dest).is_err() {
        // Cross-volume rename or a lingering lock: copy instead.
        fs::copy(source, dest)
            .map_err(|e| format!("Could not finalize {}: {e}", dest.display()))?;
        let _ = fs::remove_file(source);
    }
    Ok(())
}
