//! Platforms driven entirely by the shared `platform_*` commands:
//! `battle-net`, `ubisoft`, `epic`, `gog`, `jagex`, `discord`, `ea`,
//! `rockstar`, `chatgpt`, `claude`, `antigravity`, the HoYoverse games, and any
//! platform from a user descriptor.
//!
//! What differs between them (account mapping, copy entries, the masked
//! switch log id, the forget toast parameters) is a closed set,
//! [`GenericFlavor`].

use super::PlatformAccount;
use crate::i18n::TranslationValue;
use crate::menu::platform::CopyItemConfig;
use crate::text::Text;
use crate::time::unix_ms_to_seconds;
use serde_json::Value;

/// The per-platform behaviour of a generic platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenericFlavor {
    /// `accountId`, `label`, `lastUsedAt` payloads; one account-id copy
    /// entry.
    Default,
    /// Email id, battle tag label, masked switch log, username and email
    /// copy entries, `{ email }` forget toast, no labels.
    BattleNet,
    /// Uuid id, shortened uuid label, uuid copy entry.
    Ubisoft,
}

/// How a generic platform maps accounts and words its toasts.
#[derive(Debug, Clone, PartialEq)]
pub struct GenericConfig {
    /// i18n key prefix (Battle.net keys use `battlenet`).
    pub i18n_prefix: String,
    pub reload_after_add: bool,
    pub no_accounts_toast_key: String,
    pub no_accounts_hint_key: Option<String>,
    /// Params for the no-accounts toast and hint (a user platform's name).
    pub message_params: Option<Vec<(String, TranslationValue)>>,
    pub flavor: GenericFlavor,
}

impl GenericConfig {
    fn simple(id: &str, toast: &str, hint: Option<&str>, reload_after_add: bool) -> Self {
        Self {
            i18n_prefix: id.to_string(),
            reload_after_add,
            no_accounts_toast_key: toast.to_string(),
            no_accounts_hint_key: hint.map(str::to_string),
            message_params: None,
            flavor: GenericFlavor::Default,
        }
    }

    /// The config of a shipped generic platform, `None` for any other id.
    pub fn shipped(id: &str) -> Option<Self> {
        Some(match id {
            "battle-net" => Self {
                i18n_prefix: "battlenet".to_string(),
                flavor: GenericFlavor::BattleNet,
                ..Self::simple(id, "toast.noBattleNetAccountsFound", None, false)
            },
            "ubisoft" => Self {
                flavor: GenericFlavor::Ubisoft,
                ..Self::simple(id, "toast.noUbisoftAccountsFound", None, false)
            },
            "epic" => Self::simple(
                id,
                "toast.noEpicAccountsFound",
                Some("epic.noAccountsHint"),
                true,
            ),
            "gog" => Self::simple(
                id,
                "toast.noGogAccountsFound",
                Some("gog.noAccountsHint"),
                true,
            ),
            "jagex" => Self::simple(
                id,
                "toast.noJagexAccountsFound",
                Some("jagex.noAccountsHint"),
                true,
            ),
            "discord" => Self::simple(
                id,
                "toast.noDiscordAccountsFound",
                Some("discord.noAccountsHint"),
                true,
            ),
            "ea" => Self::user("EA app"),
            "rockstar" => Self::user("Rockstar Games Launcher"),
            "chatgpt" => Self::user("ChatGPT"),
            "claude" => Self::user("Claude"),
            "antigravity" => Self::user("Antigravity"),
            "genshin" => Self::user("Genshin Impact"),
            "starrail" => Self::user("Honkai: Star Rail"),
            "zenless" => Self::user("Zenless Zone Zero"),
            "petitplanet" => Self::user("Petit Planet"),
            _ => return None,
        })
    }

    /// Whether a shipped platform is worded like a user one.
    pub fn uses_shared_texts(id: &str) -> bool {
        Self::shipped(id).is_some_and(|config| config.i18n_prefix == "platform")
    }

    /// A user platform, or a shipped one with nothing of its own to say: the
    /// shared `platform.*` wording with the descriptor's name filled in.
    pub fn user(name: &str) -> Self {
        Self {
            i18n_prefix: "platform".to_string(),
            reload_after_add: true,
            no_accounts_toast_key: "app.noAccountsFound".to_string(),
            no_accounts_hint_key: Some("app.noAccountsHint".to_string()),
            message_params: Some(vec![("platform".to_string(), name.into())]),
            flavor: GenericFlavor::Default,
        }
    }

    /// `` `${prefix}.${suffix}` ``.
    pub fn key(&self, suffix: &str) -> String {
        format!("{}.{suffix}", self.i18n_prefix)
    }

    /// Whether accounts can be renamed: all but Battle.net.
    pub fn supports_account_labels(&self) -> bool {
        self.flavor != GenericFlavor::BattleNet
    }

    /// The account mapping of the flavor.
    pub fn to_account(&self, raw: &Value) -> PlatformAccount {
        match self.flavor {
            GenericFlavor::Default => default_to_account(raw),
            GenericFlavor::BattleNet => to_battle_net_account(raw),
            GenericFlavor::Ubisoft => to_ubisoft_account(raw),
        }
    }

    /// The copy menu entries of an account, or the default account-id entry.
    pub fn copy_items(&self, account: &PlatformAccount) -> Vec<CopyItemConfig> {
        match self.flavor {
            GenericFlavor::Default => vec![CopyItemConfig::new(
                "accountId",
                account.id.clone(),
                &self.key("copyLabelAccountId"),
            )],
            GenericFlavor::BattleNet => {
                let username =
                    first_non_empty(&[&account.display_name, &account.username, &account.id]);
                let trimmed = crate::js::trim(username);
                let username = if trimmed.is_empty() {
                    account.id.as_str()
                } else {
                    trimmed
                };
                vec![
                    CopyItemConfig::new("username", username, "battlenet.copyLabelUsername"),
                    CopyItemConfig::new("email", account.id.clone(), "battlenet.copyLabelEmail"),
                ]
            }
            GenericFlavor::Ubisoft => vec![CopyItemConfig::new(
                "uuid",
                account.id.clone(),
                "ubisoft.copyLabelUuid",
            )],
        }
    }

    /// The parameters of the toast after forgetting an account.
    pub fn forget_toast_params(&self, display: &str) -> Vec<(String, TranslationValue)> {
        match self.flavor {
            GenericFlavor::BattleNet => vec![("email".to_string(), display.into())],
            _ => Vec::new(),
        }
    }

    /// The account id as the switch log shows it, `None` when the flavor logs
    /// the id as is.
    pub fn mask_switch_log_id(&self, account_id: &str) -> Option<String> {
        (self.flavor == GenericFlavor::BattleNet).then(|| mask_email(account_id))
    }
}

fn first_non_empty<'a>(values: &[&'a String]) -> &'a str {
    values
        .iter()
        .find(|value| !value.is_empty())
        .map_or("", |value| value.as_str())
}

fn str_field<'a>(raw: &'a Value, name: &str) -> &'a str {
    raw.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn number_field(raw: &Value, name: &str) -> Option<f64> {
    raw.get(name).and_then(Value::as_f64)
}

/// An `accountId`, `label`, `lastUsedAt` payload as a platform account.
pub fn default_to_account(raw: &Value) -> PlatformAccount {
    let id = str_field(raw, "accountId");
    let label = str_field(raw, "label");
    PlatformAccount {
        id: id.to_string(),
        display_name: if label.is_empty() { id } else { label }.to_string(),
        username: id.to_string(),
        last_login_at_sec: unix_ms_to_seconds(number_field(raw, "lastUsedAt")),
        previous_session: raw.get("previousSession").and_then(Value::as_bool) == Some(true),
    }
}

/// The email's local part.
fn battle_net_display_name(email: &str) -> String {
    let trimmed = crate::js::trim(email);
    let candidate = crate::js::trim(trimmed.split('@').next().unwrap_or_default());
    if candidate.is_empty() {
        trimmed
    } else {
        candidate
    }
    .to_string()
}

/// The battle tag name, else the email's local part.
pub fn to_battle_net_account(raw: &Value) -> PlatformAccount {
    let email = str_field(raw, "email");
    let battle_tag = crate::js::trim(str_field(raw, "battleTag"));
    let display_name = if battle_tag.is_empty() {
        battle_net_display_name(email)
    } else {
        let name = crate::js::trim(battle_tag.split('#').next().unwrap_or_default());
        if name.is_empty() { battle_tag } else { name }.to_string()
    };
    PlatformAccount {
        id: email.to_string(),
        display_name,
        username: String::new(),
        last_login_at_sec: unix_ms_to_seconds(number_field(raw, "lastLoginAt")),
        previous_session: false,
    }
}

/// The first three UTF-16 units of the local part, then an ellipsis, so raw
/// emails stay out of log files.
pub fn mask_email(email: &str) -> String {
    let local: Vec<u16> = email
        .split('@')
        .next()
        .unwrap_or_default()
        .encode_utf16()
        .collect();
    let kept = String::from_utf16_lossy(&local[..local.len().min(3)]);
    format!("{kept}\u{2026}")
}

/// The label, else the uuid's first group.
pub fn to_ubisoft_account(raw: &Value) -> PlatformAccount {
    let uuid = str_field(raw, "uuid");
    let label = crate::js::trim(str_field(raw, "label"));
    let display_name = if label.is_empty() {
        uuid.split('-').next().unwrap_or(uuid).to_string()
    } else {
        label.to_string()
    };
    PlatformAccount {
        id: uuid.to_string(),
        display_name,
        username: String::new(),
        last_login_at_sec: unix_ms_to_seconds(number_field(raw, "lastUsedAt")),
        previous_session: false,
    }
}

/// The toast for an operation that stopped before it changed anything: the
/// launcher stayed open or was replaced, nobody can say whose session it holds,
/// or its folder is not one accshift may write in.
pub fn stopped_toast(message: &str) -> Option<Text> {
    use accshift_core::platforms::descriptor::{
        launcher_replaced, never_started, unnamed_auto_sign_in, unnamed_session, unnamed_sign_in,
        unnamed_yet, write_refused,
    };
    still_running_text("toast.launcherStillRunning", message).or_else(|| {
        let (key, launcher) = unnamed_session(message)
            .map(|launcher| ("toast.unnamedSession", launcher))
            .or_else(|| Some(("toast.unnamedAutoSignIn", unnamed_auto_sign_in(message)?)))
            .or_else(|| Some(("toast.unnamedSignIn", unnamed_sign_in(message)?)))
            .or_else(|| Some(("toast.unnamedYet", unnamed_yet(message)?)))
            .or_else(|| Some(("toast.launcherReplaced", launcher_replaced(message)?)))
            .or_else(|| Some(("toast.writeRefused", write_refused(message)?)))
            .or_else(|| Some(("toast.neverStarted", never_started(message)?)))?;
        Some(Text::with(key, [("launcher", launcher.to_string())]))
    })
}

/// `key` with the launcher and the processes the error names, `None` for any
/// other error.
pub fn still_running_text(key: &'static str, message: &str) -> Option<Text> {
    let (launcher, process) =
        accshift_core::platforms::descriptor::launcher_still_running(message)?;
    Some(Text::with(
        key,
        [
            ("launcher", launcher.to_string()),
            ("process", process.to_string()),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launcher_that_stayed_open_is_named_in_the_toast() {
        let toast = stopped_toast(
            "GOG Galaxy is still running and could not be closed (GalaxyClient.exe). Close it, then try again.",
        )
        .unwrap();
        assert_eq!(
            toast,
            Text::with(
                "toast.launcherStillRunning",
                [("launcher", "GOG Galaxy"), ("process", "GalaxyClient.exe")],
            )
        );
        assert!(stopped_toast("Could not locate GOG Galaxy executable").is_none());
    }

    #[test]
    fn a_session_nobody_can_name_has_its_own_toast() {
        let toast = stopped_toast(
            "Epic Games: could not tell which account is signed in, so its session cannot be kept. Sign out there, or sign back in if you already did, then try again.",
        )
        .unwrap();
        assert_eq!(
            toast,
            Text::with("toast.unnamedSession", [("launcher", "Epic Games")])
        );
    }

    #[test]
    fn a_launcher_whose_sign_out_ends_the_copies_asks_for_a_sign_in() {
        let toast = stopped_toast(
            "Rockstar Games Launcher: could not tell which account is signed in, so its session cannot be kept. Sign in there again with \"Auto Sign In\" ticked, then try again.",
        )
        .unwrap();
        assert_eq!(
            toast,
            Text::with(
                "toast.unnamedAutoSignIn",
                [("launcher", "Rockstar Games Launcher")]
            )
        );
    }

    #[test]
    fn a_launcher_named_by_a_file_never_asks_for_a_sign_out() {
        let toast = stopped_toast(
            "Claude: could not find all of the session that is signed in, so it cannot be kept. If the launcher asks you to sign in, do so, then try again. Do not sign out there.",
        )
        .unwrap();
        assert_eq!(
            toast,
            Text::with("toast.unnamedSignIn", [("launcher", "Claude")])
        );
    }

    #[test]
    fn a_launcher_that_is_still_opening_asks_to_wait() {
        let toast = stopped_toast(
            "EA app: could not tell yet which account is signed in, so its session cannot be kept. Wait until it has opened, then try again.",
        )
        .unwrap();
        assert_eq!(
            toast,
            Text::with("toast.unnamedYet", [("launcher", "EA app")])
        );
    }

    #[test]
    fn a_folder_that_stays_read_only_has_its_own_toasts() {
        for (message, key) in [
            (
                "Petit Planet: Windows must allow accshift once to write in the folder where this game keeps its session. The account was not changed. Try again, and accept when Windows asks.",
                "toast.writeRefused",
            ),
            (
                "Petit Planet: the folder of its session is not there yet. Nothing was changed. Start the game once, then try again.",
                "toast.neverStarted",
            ),
        ] {
            assert_eq!(
                stopped_toast(message),
                Some(Text::with(key, [("launcher", "Petit Planet")]))
            );
        }
    }

    #[test]
    fn a_launcher_that_updates_itself_has_its_own_toast() {
        let toast = stopped_toast(
            "Epic Games is being updated, so its session was left as it was. Wait until it is done, then try again.",
        )
        .unwrap();
        assert_eq!(
            toast,
            Text::with("toast.launcherReplaced", [("launcher", "Epic Games")])
        );
    }
}
