//! Every event, property and value this client can send, in the bytes it
//! sends, kept in `scripts/telemetry-contract.json`. The test there runs that
//! file through the Worker, so a name only one side knows fails CI.

use super::client::{event_to_json, ConsentPayload};
use super::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// One number per variant. A new one does not compile until it is added
/// here, and [`every_event`] then has to send it.
fn variant(event: &Event) -> usize {
    match event {
        Event::Ping { .. } => 0,
        Event::FirstRun => 1,
        Event::AppLaunched { .. } => 2,
        Event::PlatformSwitch { .. } => 3,
        Event::PersonaSwitch { .. } => 4,
        Event::AccountAddStarted { .. } => 5,
        Event::AccountAddCancelled { .. } => 6,
        Event::AccountAdded { .. } => 7,
        Event::OperationFailed { .. } => 8,
        Event::Update { stage, .. } => match stage {
            UpdateStage::Available => 9,
            UpdateStage::Downloaded => 10,
            UpdateStage::Applied => 11,
            UpdateStage::Failed => 12,
        },
        Event::CliCommand { .. } => 13,
        Event::StreamerModeActivated => 14,
        Event::DeepLinkUsed => 15,
        Event::SessionEnded { .. } => 16,
        Event::AccountsSnapshot { .. } => 17,
        Event::SettingsSnapshot { .. } => 18,
    }
}
const VARIANTS: usize = 19;

/// Each variant with every property it can carry, and each closed vocabulary
/// value by value.
fn every_event() -> Vec<Event> {
    let steam = || crate::platforms::ids::STEAM.to_string();
    let mut events = vec![
        Event::Ping { dropped_events: 0 },
        Event::Ping { dropped_events: 3 },
        Event::FirstRun,
        Event::AppLaunched { duration_ms: 420 },
        Event::PlatformSwitch {
            platform: steam(),
            duration_ms: 0,
            success: true,
            error_code: None,
        },
        Event::PersonaSwitch {
            platforms: 3,
            succeeded: 0,
        },
        Event::AccountAddStarted { platform: steam() },
        Event::AccountAddCancelled { platform: steam() },
        Event::AccountAdded { platform: steam() },
        Event::StreamerModeActivated,
        Event::DeepLinkUsed,
        Event::SessionEnded { duration_ms: 9000 },
    ];
    for platform in crate::platforms::ids::ALL.iter().copied() {
        events.push(Event::AccountsSnapshot {
            platform: platform.into(),
            count: 2,
        });
    }
    // A platform of the user's own.
    events.push(Event::AccountsSnapshot {
        platform: "acme".into(),
        count: 0,
    });
    for code in ERROR_CODES.iter().copied() {
        events.push(Event::PlatformSwitch {
            platform: steam(),
            duration_ms: 1500,
            success: false,
            error_code: Some(code.into()),
        });
    }
    for operation in OPERATIONS.iter().copied() {
        events.push(Event::OperationFailed {
            operation: operation.into(),
            platform: Some(steam()),
            error_code: "io".into(),
        });
    }
    for command in CLI_COMMANDS.iter().copied() {
        events.push(Event::CliCommand {
            command: command.into(),
            success: false,
            error_code: Some("cli_disabled".into()),
        });
    }
    for stage in [
        UpdateStage::Available,
        UpdateStage::Downloaded,
        UpdateStage::Applied,
        UpdateStage::Failed,
    ] {
        events.push(Event::Update {
            stage,
            target_version: Some("2.1.0-beta.1+build.7".into()),
            error_code: Some("check_failed".into()),
        });
    }
    let settings = |language: &str, streamer: &str, animations: &str, on: bool| {
        let platforms = crate::platforms::ids::ALL.iter().copied();
        Event::SettingsSnapshot {
            ui_language: language.into(),
            enabled_platforms: platforms.map(String::from).collect(),
            personas_enabled: on,
            pin_enabled: on,
            cli_enabled: on,
            deep_links_enabled: on,
            streamer_mode: streamer.into(),
            animations: animations.into(),
        }
    };
    for language in UI_LANGUAGES.iter().copied() {
        events.push(settings(language, "auto", "system", true));
    }
    events.push(settings("en", "off", "on", false));
    events.push(settings("en", "other", "off", false));
    events.push(settings("en", "off", "other", false));
    events
}

/// The machines a launch reports: the shapes `platform_info` answers.
fn every_context() -> Vec<TelemetryContext> {
    let posix = |value: &str| platform_info::posix_locale_from(|_| Some(value.to_string()));
    let (fedora, debian) = (posix("fr_FR.UTF-8"), posix("de_DE@euro"));
    [
        ("windows", "x86_64", "Windows 11 Pro 26200", Some("fr-FR")),
        ("windows", "aarch64", "Windows 10 Home 19045", None),
        ("windows", "x86_64", "windows", Some("zh-Hans-CN")),
        ("macos", "aarch64", "macOS 15.1", Some("pt_BR")),
        (
            "linux",
            "x86_64",
            "Fedora Linux 41 (Workstation Edition)",
            fedora.as_deref(),
        ),
        (
            "linux",
            "aarch64",
            "Debian GNU/Linux 12 (bookworm)",
            debian.as_deref(),
        ),
    ]
    .into_iter()
    .flat_map(|(os, arch, os_version, locale)| {
        ["gui", "cli"].map(|surface| TelemetryContext {
            app_version: "2.1.0".into(),
            os: os.into(),
            arch: arch.into(),
            os_version: os_version.into(),
            locale: locale.map(String::from),
            surface: surface.into(),
        })
    })
    .collect()
}

fn contract() -> String {
    let events = every_event();
    let sent: BTreeSet<usize> = events.iter().map(variant).collect();
    assert_eq!(sent, (0..VARIANTS).collect(), "an event is never sent");

    let contexts = every_context();
    let launch = Event::AppLaunched { duration_ms: 1 };
    let all = events.iter().map(|event| (event, &contexts[0]));
    let rows = all.chain(contexts.iter().map(|ctx| (&launch, ctx)));
    let rows = rows.map(|(event, ctx)| {
        let modes: &[&str] = if event.is_mode_b_only() {
            &["B"]
        } else {
            &["A", "B"]
        };
        let sent = event_to_json(event, ctx, UNIX_EPOCH);
        json!({ "modes": modes, "event": sent })
    });
    let consent = [
        ConsentChoice::Refused,
        ConsentChoice::Basic,
        ConsentChoice::Enhanced,
    ]
    .map(|choice| match choice {
        // No wildcard: a new choice has to join the list.
        ConsentChoice::Refused | ConsentChoice::Basic | ConsentChoice::Enhanced => {
            json!(ConsentPayload {
                choice: choice.as_str(),
                app_version: "2.1.0",
            })
        }
    });
    // One row a line: a diff shows the values that moved.
    let list = |rows: Vec<Value>| {
        let rows: Vec<String> = rows.iter().map(|row| format!("    {row}")).collect();
        rows.join(",\n")
    };
    format!(
        "{{\n  \"userAgent\": {},\n  \"consent\": [\n{}\n  ],\n  \"events\": [\n{}\n  ]\n}}\n",
        Value::from(user_agent("2.1.0")),
        list(consent.to_vec()),
        list(rows.collect()),
    )
}

#[test]
fn the_contract_the_worker_is_tested_with_is_what_this_client_sends() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/telemetry-contract.json");
    let sent = contract();
    if std::env::var_os("UPDATE_TELEMETRY_CONTRACT").is_some() {
        std::fs::write(&path, &sent).unwrap();
    }
    let kept = std::fs::read_to_string(&path).unwrap_or_default();
    let kept: BTreeSet<&str> = kept.lines().collect();
    let moved: Vec<&str> = sent.lines().filter(|line| !kept.contains(line)).collect();
    assert!(
        moved.is_empty() && kept.len() == sent.lines().collect::<BTreeSet<_>>().len(),
        "the client sends something else than scripts/telemetry-contract.json: run this test with \
         UPDATE_TELEMETRY_CONTRACT=1, then `node --test scripts/telemetry-contract.test.mjs`.\n{}",
        moved.join("\n")
    );
}
