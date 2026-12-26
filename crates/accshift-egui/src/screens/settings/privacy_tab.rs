//! The cards of the Privacy tab: privacy, security (the PIN lock), backup
//! and telemetry.

use accshift_app::i18n::Locale;
use accshift_app::settings::StreamerMode;

use super::{tr, CardSpec, Control, InputField, Item, Span};
use crate::app::settings_panel::{NumericField, SettingFlag, SettingsAction, SettingsPanel};
use crate::ui::components::controls::text_input::InputKind;

pub(super) fn cards(panel: &SettingsPanel, l: Locale) -> Vec<CardSpec> {
    let d = &panel.draft;
    let t = |k: &str| tr(l, k);
    let mut cards = vec![
        CardSpec {
            span: Span::One,
            items: vec![
                Item::Title(t("settings.privacy")),
                Item::Field {
                    label: t("settings.inactivityTimeout"),
                    hint: Some(format!(
                        "({}, {})",
                        t("settings.unitSeconds"),
                        t("settings.zeroDisabled")
                    )),
                    control: Control::Input {
                        kind: InputKind::Number,
                        field: InputField::Numeric(NumericField::InactivityBlur),
                        placeholder: String::new(),
                        enabled: true,
                    },
                },
                Item::Toggle {
                    label: t("settings.streamerMode"),
                    description: t("settings.streamerModeHint"),
                    enabled: d.streamer_mode == StreamerMode::Auto,
                    disabled: false,
                    action: SettingsAction::Toggle(SettingFlag::StreamerMode),
                },
                Item::Button {
                    label: t("settings.replayOnboarding"),
                    enabled: true,
                    action: SettingsAction::ReplayOnboarding,
                },
                Item::Hint(t("settings.replayOnboardingHint"), false),
            ],
        },
        CardSpec {
            span: Span::One,
            items: security(panel, l),
        },
        backup(panel, l),
    ];
    cards.extend(telemetry(panel, l));
    cards
}

/// The PIN toggle, then the field the PIN's state asks for: the current
/// PIN when the panel is PIN-guarded, else a new PIN while one is enabled
/// or being set up.
fn security(panel: &SettingsPanel, l: Locale) -> Vec<Item> {
    let t = |k: &str| tr(l, k);
    let pin_field = |label: &str, field: InputField, enabled: bool| Item::Field {
        label: t(label),
        hint: None,
        control: Control::Input {
            kind: InputKind::Password,
            field,
            placeholder: t("settings.pinPlaceholder"),
            enabled,
        },
    };
    let mut items = vec![
        Item::Title(t("settings.security")),
        Item::Toggle {
            label: t("settings.pinLockOnAfk"),
            description: String::new(),
            enabled: panel.pin_toggle_on(),
            disabled: false,
            action: SettingsAction::TogglePin,
        },
        Item::Hint(t("settings.pinScreenLockOnly"), false),
    ];
    if panel.pin_guarded() {
        items.push(pin_field(
            "settings.pinCurrentCode",
            InputField::CurrentPin,
            !panel.current_pin_busy(),
        ));
        items.push(if panel.current_pin_error.is_empty() {
            Item::FieldHint(t("settings.pinCurrentHint"), false)
        } else {
            Item::FieldHint(panel.current_pin_error.clone(), true)
        });
    } else if panel.draft.pin_enabled || panel.pin_setup_pending {
        items.push(pin_field("settings.pinCode", InputField::Pin, true));
        items.push(Item::FieldHint(
            t("settings.pinRequiredAfterInactivity"),
            false,
        ));
    }
    items
}

/// The backup card: what the file holds and leaves out, export, restore,
/// then the last outcome.
fn backup(panel: &SettingsPanel, l: Locale) -> CardSpec {
    let t = |k: &str| tr(l, k);
    let busy = panel.backup.busy;
    let mut items = vec![
        Item::Title(t("settings.backup")),
        Item::Hint(t("settings.backupHint"), false),
        Item::Button {
            label: t("settings.backupExport"),
            enabled: !busy,
            action: SettingsAction::ExportBackup,
        },
        Item::Button {
            label: t("settings.backupImport"),
            enabled: !busy,
            action: SettingsAction::ImportBackup,
        },
    ];
    if !panel.backup.notice.is_empty() {
        items.push(Item::Hint(panel.backup.notice.clone(), panel.backup.error));
    }
    if panel.backup.checking {
        items.push(Item::Hint(t("app.loading"), false));
    } else if let Some(rows) = &panel.backup.checks {
        items.push(Item::Title(t("settings.restoreCheck")));
        if rows.is_empty() {
            items.push(Item::Hint(t("settings.restoreNoRefs"), false));
        }
        for row in rows {
            items.push(Item::Hint(format!("{} · {}", row.title, row.detail), false));
            if row.configure {
                items.push(Item::Button {
                    label: t("settings.platforms"),
                    enabled: !busy,
                    action: SettingsAction::ConfigureRestoredPlatform(row.title.clone()),
                });
            } else if let Some(id) = &row.open {
                let label = accshift_app::text::Text::with(
                    "settings.restoreOpen",
                    [("platform", row.title.clone())],
                )
                .resolve(l);
                items.push(Item::Button {
                    label,
                    enabled: !busy,
                    action: SettingsAction::OpenRestoredPlatform(id.clone()),
                });
            }
        }
        items.push(Item::Button {
            label: t("settings.restoreRefresh"),
            enabled: !busy,
            action: SettingsAction::CheckRestoredAccounts,
        });
    }
    CardSpec {
        span: Span::One,
        items,
    }
}

/// The telemetry card, two columns wide: its modes once loaded, a retry
/// after a failed load, no card otherwise.
fn telemetry(panel: &SettingsPanel, l: Locale) -> Option<CardSpec> {
    let t = |k: &str| tr(l, k);
    let Some(tel) = &panel.telemetry else {
        return panel.telemetry_error.then(|| CardSpec {
            span: Span::TwoIfRoomy,
            items: vec![
                Item::Title(t("settings.telemetry")),
                Item::Hint(t("settings.telemetryLoadFailed"), false),
                Item::Button {
                    label: t("common.retry"),
                    enabled: true,
                    action: SettingsAction::RetryTelemetryLoad,
                },
            ],
        });
    };
    let mut items = vec![
        Item::Title(t("settings.telemetry")),
        Item::Link(
            t("settings.telemetryLearnMore"),
            SettingsAction::OpenTelemetryDoc,
        ),
        Item::Toggle {
            label: t("settings.telemetryModeA"),
            description: t("settings.telemetryModeAHint"),
            enabled: tel.mode_a_enabled,
            disabled: false,
            action: SettingsAction::ToggleTelemetryA,
        },
        Item::Toggle {
            label: t("settings.telemetryModeB"),
            description: t("settings.telemetryModeBHint"),
            enabled: tel.mode_b_enabled,
            disabled: panel.mode_b_busy,
            action: SettingsAction::ToggleTelemetryB,
        },
    ];
    if tel.forget_pending {
        items.push(Item::Hint(t("settings.telemetryDeletePendingHint"), false));
        items.push(Item::Button {
            label: t("settings.telemetryRetryDelete"),
            enabled: !panel.mode_b_busy,
            action: SettingsAction::RetryTelemetryDeletion,
        });
    }
    if tel.install_id_set {
        items.push(Item::Button {
            label: t("settings.telemetryExport"),
            enabled: !panel.export_busy,
            action: SettingsAction::ExportTelemetry,
        });
    }
    Some(CardSpec {
        span: Span::TwoIfRoomy,
        items,
    })
}
