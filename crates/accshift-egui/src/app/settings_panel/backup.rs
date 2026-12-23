//! The Privacy tab's backup card: what it draws, and the confirm a picked
//! backup asks. The jobs and the restore live in the app
//! (`app::backup_flow`), so closing the panel never drops them.

use accshift_app::actions::dialogs::ConfirmConfig;
use accshift_app::i18n::{translate, translate_with, Locale, TranslationValue};
use accshift_app::text::Text;
use accshift_app::types::{BackupPlatform, BackupPlatformChange, BackupPreview};

/// What the backup card draws, copied from the app each frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupState {
    /// A job or a restore is under way: the buttons are disabled.
    pub busy: bool,
    /// The last outcome, shown under the buttons.
    pub notice: String,
    /// The notice is an error.
    pub error: bool,
    pub checking: bool,
    pub checks: Option<Vec<super::super::restore_check::CheckRow>>,
}

/// The confirm a picked backup asks, with what it holds.
pub fn restore_confirm(preview: &BackupPreview, locale: Locale) -> ConfirmConfig {
    let date = accshift_app::time::format_absolute_date_time(
        Some(preview.created_at as f64),
        locale,
        &accshift_app::time::system_zone(),
    );
    let settings = translate(
        locale,
        if preview.has_settings {
            "settings.backupSettingsIncluded"
        } else {
            "settings.backupSettingsMissing"
        },
    );
    let n = |count: usize| TranslationValue::Str(count.to_string());
    let mut message = Text::with(
        "settings.backupRestoreMessage",
        [
            ("date", TranslationValue::Str(date)),
            (
                "version",
                TranslationValue::Str(cut(&preview.app_version, VERSION_CHARS, locale)),
            ),
            ("folders", n(preview.folders)),
            ("notes", n(preview.notes)),
            ("colors", n(preview.colors)),
            ("personas", n(preview.personas)),
            ("themes", n(preview.themes)),
            ("platforms", n(preview.descriptors)),
            ("settings", TranslationValue::Str(settings)),
        ],
    );
    if !preview.platforms.is_empty() {
        message = Text::raw(format!(
            "{}\n\n{}",
            message.resolve(locale),
            platform_list(&preview.platforms, locale)
        ));
    }
    ConfirmConfig {
        title: Text::key("settings.backupRestoreTitle"),
        message,
        confirm_label: Some(Text::key("settings.backupRestoreConfirm")),
        confirm_color: None,
    }
}

/// How much of a text the file chose is shown, in characters.
const VERSION_CHARS: usize = 20;
const NAME_CHARS: usize = 60;
const PROGRAM_CHARS: usize = 400;

/// `text` up to `limit` characters, saying so in words when that cuts it.
fn cut(text: &str, limit: usize, locale: Locale) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    let start: String = text.chars().take(limit).collect();
    translate_with(
        locale,
        "settings.backupCut",
        &[
            ("text", TranslationValue::Str(start.trim_end().to_string())),
            ("count", count.into()),
        ],
    )
}

/// One line per custom platform: its name, what the restore does to it, and
/// the program it starts with its arguments, or the file it depends on.
fn platform_list(platforms: &[BackupPlatform], locale: Locale) -> String {
    let mut lines = vec![translate(locale, "settings.backupPlatforms")];
    for platform in platforms {
        let program = if platform.program.is_empty() {
            translate(locale, "settings.backupPlatformNoProgram")
        } else {
            translate_with(
                locale,
                "settings.backupPlatformProgram",
                &[(
                    "program",
                    TranslationValue::Str(cut(&platform.program, PROGRAM_CHARS, locale)),
                )],
            )
        };
        lines.push(translate_with(
            locale,
            match platform.change {
                BackupPlatformChange::New => "settings.backupPlatformNew",
                BackupPlatformChange::Replaced => "settings.backupPlatformReplaced",
                BackupPlatformChange::Removed => "settings.backupPlatformRemoved",
                BackupPlatformChange::Unused => "settings.backupPlatformUnused",
            },
            &[
                (
                    "name",
                    TranslationValue::Str(cut(&platform.name, NAME_CHARS, locale)),
                ),
                (
                    "file",
                    TranslationValue::Str(cut(&platform.file, NAME_CHARS, locale)),
                ),
                ("program", TranslationValue::Str(program)),
            ],
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview() -> BackupPreview {
        BackupPreview {
            path: "C:/backups/accshift-backup-2026-11-15.json".into(),
            format: 1,
            created_at: 1_791_000_000,
            app_version: "2.0.0".into(),
            folders: 3,
            notes: 5,
            colors: 2,
            personas: 1,
            themes: 4,
            descriptors: 0,
            has_settings: true,
            digest: String::new(),
            platforms: Vec::new(),
        }
    }

    #[test]
    fn the_restore_confirm_lists_what_the_file_holds_and_that_sessions_stay_out() {
        for locale in accshift_app::i18n::LOCALES {
            let config = restore_confirm(&preview(), locale);
            let message = config.message.resolve(locale);
            for part in ["2.0.0", "3", "5", "4", "user/backups"] {
                assert!(message.contains(part), "{locale:?}: {part} in {message}");
            }
            assert!(!message.contains('{'), "{locale:?}: {message}");
        }
        let en = restore_confirm(&preview(), Locale::En)
            .message
            .resolve(Locale::En);
        assert!(en.contains("Saved sessions are not included"), "{en}");
        assert!(en.contains("Settings: included"), "{en}");
        assert!(!en.contains("custom platforms:"), "{en}");
    }

    fn platform(
        name: &str,
        change: BackupPlatformChange,
        file: &str,
        program: &str,
    ) -> BackupPlatform {
        BackupPlatform {
            name: name.into(),
            change,
            file: file.into(),
            program: program.into(),
        }
    }

    #[test]
    fn the_restore_confirm_names_each_platform_and_what_it_starts() {
        use BackupPlatformChange::*;
        let mut preview = preview();
        preview.platforms = vec![
            // A name that looks like a placeholder is shown as it is.
            platform("Acme {program}", Replaced, "", "python.exe -c import x"),
            platform("Other", New, "", ""),
            platform("Kept", Unused, "kept.json", ""),
            platform("Gone", Removed, "gone.json", ""),
        ];
        for locale in accshift_app::i18n::LOCALES {
            let message = restore_confirm(&preview, locale).message.resolve(locale);
            let lines: Vec<&str> = message.lines().rev().take(4).collect();
            for (line, parts) in lines.iter().rev().zip([
                ["Acme {program}", "python.exe -c import x"],
                ["Other", ""],
                ["Kept", "kept.json"],
                ["Gone", "gone.json"],
            ]) {
                assert!(line.starts_with("\u{2022} "), "{locale:?}: {message}");
                for part in parts {
                    assert!(line.contains(part), "{locale:?}: {part} in {message}");
                }
            }
            for key in [
                "Platforms",
                "PlatformProgram",
                "PlatformNoProgram",
                "PlatformNew",
                "PlatformReplaced",
                "PlatformRemoved",
                "PlatformUnused",
                "Cut",
            ] {
                let key = format!("settings.backup{key}");
                assert_ne!(translate(locale, &key), key, "{locale:?}");
            }
        }
        let en = restore_confirm(&preview, Locale::En)
            .message
            .resolve(Locale::En);
        assert!(
            en.ends_with(
                "What this backup does to custom platforms:\n\
                 \u{2022} Acme {program} (replaced): launches python.exe -c import x\n\
                 \u{2022} Other (new): launches nothing on this PC\n\
                 \u{2022} Kept (not used): the app uses kept.json instead\n\
                 \u{2022} Gone (removed): gone.json is overwritten"
            ),
            "{en}"
        );
    }

    #[test]
    fn a_text_of_the_file_too_long_for_the_restore_confirm_is_cut_in_words() {
        let mut preview = preview();
        preview.app_version = "9".repeat(5000);
        let long = "x".repeat(5000);
        preview.platforms = vec![
            platform(&long, BackupPlatformChange::New, "", &long),
            platform("Kept", BackupPlatformChange::Unused, &long, ""),
        ];
        for locale in accshift_app::i18n::LOCALES {
            let message = restore_confirm(&preview, locale).message.resolve(locale);
            assert!(message.chars().count() < 2000, "{locale:?}: {message}");
            assert_eq!(message.matches("5000").count(), 4, "{locale:?}: {message}");
        }
        let en = restore_confirm(&preview, Locale::En)
            .message
            .resolve(Locale::En);
        let name = format!("{} [cut here, 5000 characters in all]", "x".repeat(60));
        assert!(
            en.contains(&format!("\u{2022} {name} (new): launches x")),
            "{en}"
        );
    }
}
