//! What a restore changes in the custom platforms, and the program each one
//! starts: a descriptor is what the app runs, so its restore says so first.

use super::*;
use crate::platforms::descriptor::{picked, read_user, schema::Descriptor, user_dir};

/// What a restore does to a custom platform of this PC.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum BackupPlatformChange {
    #[default]
    New,
    /// It takes the place of a platform or a file already here.
    Replaced,
    /// Its file is overwritten, and no other declares it.
    Removed,
    /// Restored, but the app keeps to another file that declares it.
    Unused,
}

/// A custom platform a restore changes on this PC.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlatform {
    /// The descriptor's name, or its file name when it does not validate.
    pub name: String,
    pub change: BackupPlatformChange,
    /// The file overwritten, for a platform removed; the one the app keeps to,
    /// for one unused.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file: String,
    /// The program a switch starts, with its arguments; empty when it starts
    /// none on this PC.
    pub program: String,
}

/// [`preview_backup`], with what a restore into `app` changes in the custom
/// platforms.
pub fn preview_restore(app: &dyn AppContext, path: &Path) -> Result<BackupPreview, String> {
    let (backup, digest) = read_backup_digest(path)?;
    let mut preview = preview_of(&backup, path);
    preview.digest = digest;
    if !backup.descriptors.is_empty() {
        preview.platforms = platform_changes(app, &backup)?;
    }
    Ok(preview)
}

/// The descriptors `backup` restores, bar the ones here already byte for byte,
/// then the platforms that change because their file is overwritten.
fn platform_changes(
    app: &dyn AppContext,
    backup: &BackupFile,
) -> Result<Vec<BackupPlatform>, String> {
    use BackupPlatformChange::*;
    let dir = user_dir(app)?;
    let mut files = read_user(app).loaded;
    let before = picked(files.clone());
    let mut restored = Vec::new();
    for (key, value) in &backup.descriptors {
        let bytes = file_bytes(value, Loader::Descriptors)?;
        let target = dir.join(key);
        if fs::read(&target).is_ok_and(|now| now == bytes) {
            continue;
        }
        let descriptor = value
            .as_str()
            .and_then(|text| Descriptor::parse(key, text).ok());
        let overwrites = target.exists();
        files.retain(|(path, _)| !is_file(path, &target));
        files.extend(descriptor.clone().map(|found| (target.clone(), found)));
        restored.push((target, overwrites, descriptor));
    }
    files.sort_by(|(one, _), (other, _)| one.cmp(other));
    let after = picked(files);
    let (declared, declares) = (by_id(&before), by_id(&after));

    let mut changes = Vec::new();
    for (target, overwrites, descriptor) in &restored {
        let id = descriptor.as_ref().map_or("", |found| found.id.as_str());
        let winner = declares.get(id).copied();
        let used = winner == Some(target.as_path());
        let replaces = if used {
            declared.contains_key(id)
        } else {
            *overwrites
        };
        changes.push(BackupPlatform {
            name: descriptor
                .as_ref()
                .map_or_else(|| file_of(target), |found| name_of(target, found)),
            change: match winner {
                Some(_) if !used => Unused,
                _ if replaces => Replaced,
                _ => New,
            },
            file: winner.filter(|_| !used).map(file_of).unwrap_or_default(),
            program: descriptor
                .as_ref()
                .filter(|_| used)
                .map(program_of)
                .unwrap_or_default(),
        });
    }

    let written: HashSet<&Path> = restored.iter().map(|(path, ..)| path.as_path()).collect();
    for (path, descriptor) in &after {
        let was = declared.get(descriptor.id.as_str()).copied();
        if !written.contains(path.as_path()) && was != Some(path.as_path()) {
            changes.push(BackupPlatform {
                name: name_of(path, descriptor),
                change: Replaced,
                file: String::new(),
                program: program_of(descriptor),
            });
        }
    }
    for (path, descriptor) in &before {
        if !declares.contains_key(descriptor.id.as_str()) {
            changes.push(BackupPlatform {
                name: name_of(path, descriptor),
                change: Removed,
                file: file_of(path),
                program: String::new(),
            });
        }
    }
    Ok(changes)
}

/// The file that declares each platform.
fn by_id(files: &[(PathBuf, Descriptor)]) -> HashMap<&str, &Path> {
    files
        .iter()
        .map(|(path, descriptor)| (descriptor.id.as_str(), path.as_path()))
        .collect()
}

/// Whether writing `target` overwrites `path`, which may be listed under a
/// name of another case.
fn is_file(path: &Path, target: &Path) -> bool {
    let key = |path: &Path| destination_key(&file_of(path));
    path == target
        || key(path) == key(target)
            && matches!(
                (fs::canonicalize(path), fs::canonicalize(target)),
                (Ok(one), Ok(other)) if one == other
            )
}

fn file_of(path: &Path) -> String {
    one_line(&path.file_name().unwrap_or_default().to_string_lossy())
}

/// The descriptor's name, or its file name when nothing of it can be seen.
fn name_of(path: &Path, descriptor: &Descriptor) -> String {
    Some(one_line(&descriptor.name))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| file_of(path))
}

/// The program `descriptor` starts on this OS and its arguments, as a dry run
/// writes them. The binary found on disk always has the declared file name.
fn program_of(descriptor: &Descriptor) -> String {
    let Some(profile) = descriptor.current_profile() else {
        return String::new();
    };
    let (Some(executable), Some(launch)) = (&profile.executable, &profile.launch) else {
        return String::new();
    };
    let mut program = executable.file_name.clone();
    for arg in launch.args_for(Path::new(&executable.file_name)) {
        program.push(' ');
        program.push_str(arg);
    }
    one_line(&program)
}

/// `text` as one line that reads in the order it is written, without a gap or
/// a bullet: the file chose it, and either could pass for another entry.
pub(super) fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            // Draws nothing, or turns the direction around.
            '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fff8}'
            | '\u{e0000}'..='\u{e0fff}' => ' ',
            // Bullets, dots, shapes and the blank braille cell.
            '\u{b7}'
            | '\u{2022}'..='\u{2023}'
            | '\u{2027}'
            | '\u{2043}'
            | '\u{204c}'..='\u{204d}'
            | '\u{2190}'..='\u{2bff}'
            | '\u{30fb}'
            | '\u{ff65}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
