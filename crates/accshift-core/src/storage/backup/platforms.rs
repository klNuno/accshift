//! The custom platforms a restore adds or replaces, and the program each one
//! starts: a descriptor is what the app runs, so its restore says so first.

use super::*;
use crate::platforms::descriptor::{read_user, schema::Descriptor, user_dir};

/// A custom platform a restore adds or replaces on this PC.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlatform {
    /// The descriptor's name, or its file name when it does not validate.
    pub name: String,
    /// It takes the place of a platform or a file already here.
    pub replaces: bool,
    /// The program a switch starts, with its arguments; empty when it starts
    /// none on this PC.
    pub program: String,
}

/// [`preview_backup`], with the custom platforms a restore into `app` adds or
/// replaces. One whose file is here already, byte for byte, is left out.
pub fn preview_restore(app: &dyn AppContext, path: &Path) -> Result<BackupPreview, String> {
    let (backup, digest) = read_backup_digest(path)?;
    let mut preview = preview_of(&backup, path);
    preview.digest = digest;
    if backup.descriptors.is_empty() {
        return Ok(preview);
    }
    let dir = user_dir(app)?;
    let here = read_user(app).loaded;
    for (key, value) in &backup.descriptors {
        let bytes = file_bytes(value, Loader::Descriptors)?;
        let target = dir.join(key);
        if fs::read(&target).is_ok_and(|now| now == bytes) {
            continue;
        }
        let descriptor = value
            .as_str()
            .and_then(|text| Descriptor::parse(key, text).ok());
        let id = descriptor.as_ref().map(|d| d.id.as_str());
        preview.platforms.push(BackupPlatform {
            name: one_line(descriptor.as_ref().map_or(key, |d| &d.name)),
            replaces: target.exists() || here.iter().any(|(_, d)| Some(d.id.as_str()) == id),
            program: one_line(&descriptor.as_ref().map(program_of).unwrap_or_default()),
        });
    }
    Ok(preview)
}

/// The program `descriptor` starts on this OS and its arguments, as a dry run
/// writes them. The binary found on disk always has the declared file name.
fn program_of(descriptor: &Descriptor) -> String {
    // The loader skips a descriptor whose id this build ships.
    if crate::platforms::is_shipped(&descriptor.id) {
        return String::new();
    }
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
    program
}

/// `text` as one line that reads in the order it is written: the file chose
/// it, and a line break or a direction override would forge another entry.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect()
}
