//! Roblox: account mapping, profile info, menu entries and session warnings.

use super::session_marks::{SessionMarks, SessionState};
use super::warnings::{WarningChip, WarningLoad, WarningPresentation, WarningTone};
use super::{PlatformAccount, PlatformProfileInfo, StartupSnapshot};
use crate::backend::Backend;
use crate::error::BackendError;
use crate::menu::platform::{build_platform_context_menu, CopyItemConfig, ForgetConfig};
use crate::menu::MenuAction;
use crate::settings::AppSettings;
use crate::text::Text;
use crate::time::unix_ms_to_seconds;
use crate::types::RobloxProfileInfo;
use serde_json::Value;

/// `SESSION_EXPIRED_PATTERN`: the backend's wording when the stored
/// `.ROBLOSECURITY` cookie is refused, matched case-insensitively.
pub const SESSION_EXPIRED_PATTERN: &str = "auth ticket request failed (http 401";

/// `SESSION_EXPIRED_PATTERN.test(message)`.
pub fn is_session_expired_error(message: &str) -> bool {
    message.to_lowercase().contains(SESSION_EXPIRED_PATTERN)
}

/// The camelCase `RobloxAccount` payload as a platform account.
/// `lastLoginAt` is milliseconds despite its name.
pub fn to_roblox_account(raw: &Value) -> PlatformAccount {
    let text = |name: &str| raw.get(name).and_then(Value::as_str).unwrap_or_default();
    let username = text("username");
    let display_name = text("displayName");
    PlatformAccount {
        id: text("userId").to_string(),
        display_name: if display_name.is_empty() {
            username
        } else {
            display_name
        }
        .to_string(),
        username: username.to_string(),
        last_login_at_sec: unix_ms_to_seconds(raw.get("lastLoginAt").and_then(Value::as_f64)),
        previous_session: false,
    }
}

pub fn to_roblox_accounts(raw: &Value) -> Vec<PlatformAccount> {
    raw.as_array()
        .map(|rows| rows.iter().map(to_roblox_account).collect())
        .unwrap_or_default()
}

/// The Roblox startup snapshot (`{ accounts, currentAccount }`).
pub fn to_roblox_snapshot(raw: &Value) -> StartupSnapshot {
    StartupSnapshot {
        accounts: raw
            .get("accounts")
            .map(to_roblox_accounts)
            .unwrap_or_default(),
        current_account: raw
            .get("currentAccount")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

/// A fetched profile: `None` is a failed fetch; a profile with no picture or
/// an unsafe URL still resolves, avatar-less.
pub fn to_roblox_profile_info(info: Option<&RobloxProfileInfo>) -> Option<PlatformProfileInfo> {
    let info = info?;
    let avatar = info
        .avatar_url
        .as_deref()
        .filter(|url| !url.is_empty() && super::steam::is_safe_http_url(url));
    Some(PlatformProfileInfo {
        avatar_url: avatar.map(str::to_string),
        display_name: None,
        avatar_loading: false,
    })
}

/// The toast for a Roblox tab with no accounts.
pub const NO_ACCOUNTS_TOAST_KEY: &str = "toast.noRobloxAccountsFound";
/// The hint for a Roblox tab with no accounts.
pub const NO_ACCOUNTS_HINT_KEY: &str = "roblox.noAccountsHint";

/// The dedicated toast for a failed switch, `None` for the generic one.
pub fn switch_error_toast(message: &str) -> Option<Text> {
    if message == accshift_core::platforms::ROBLOX_LIVE_SESSION_UNCHECKED {
        return Some(Text::key("roblox.liveSessionUnchecked"));
    }
    is_session_expired_error(message).then(|| Text::key("roblox.sessionExpiredSwitchError"))
}

/// Username and user id copies, then forget.
pub fn roblox_context_menu_actions(account: &PlatformAccount) -> Vec<MenuAction> {
    let username = if account.username.is_empty() {
        account.id.clone()
    } else {
        account.username.clone()
    };
    let copy_items = [
        CopyItemConfig::new("username", username, "roblox.copyLabelUsername"),
        CopyItemConfig::new("userId", account.id.clone(), "roblox.copyLabelUserId"),
    ];
    let forget = ForgetConfig::keys(
        "roblox.forgetConfirmTitle",
        "roblox.forgetConfirmMessage",
        "roblox.forget",
        "roblox.forgotAccount",
    );
    let base = if account.display_name.is_empty() {
        &account.id
    } else {
        &account.display_name
    };
    let trimmed = crate::js::trim(base);
    let display = if trimmed.is_empty() {
        account.id.clone()
    } else {
        trimmed.to_string()
    };
    build_platform_context_menu("roblox", account, &copy_items, &forget, Some(display))
}

/// The dead sessions this session knows of. Roblox cookies carry no readable
/// expiry, so the backend probes them over the network, once per session
/// unless forced. The marks are the shared [`SessionMarks`], shown with
/// Roblox's own wording; they are not stored, the probe recomputes them.
#[derive(Debug, Clone, Default)]
pub struct RobloxSessions {
    dead: SessionMarks,
    checked_this_session: bool,
}

/// The warning of an expired session.
pub fn expired_presentation() -> WarningPresentation {
    WarningPresentation {
        tooltip: Text::key("roblox.sessionExpiredTooltip"),
        card_outline_tone: Some(WarningTone::Blue),
        list_has_red: false,
        list_has_orange: false,
        list_has_blue: true,
        chips: vec![WarningChip {
            tone: WarningTone::Blue,
            text: Text::key("roblox.sessionExpired"),
        }],
    }
}

impl RobloxSessions {
    pub fn is_expired(&self, user_id: &str) -> bool {
        self.dead.state(user_id) == Some(SessionState::Expired)
    }

    /// A switch refused with HTTP 401 proves the cookie dead, whatever the
    /// health-check setting.
    pub fn mark_expired(&mut self, user_id: &str) {
        self.dead.mark(user_id, SessionState::Expired);
    }

    /// A fresh cookie or a successful switch.
    pub fn clear_expired(&mut self, user_id: &str) {
        self.dead.clear(user_id);
    }

    /// The known dead sessions as a warning map.
    pub fn warning_map(&self) -> WarningLoad {
        WarningLoad {
            warnings: self.dead.warning_map_with(|_| expired_presentation()),
            outcome: None,
            toasts: Vec::new(),
        }
    }

    /// Whether a warning load runs the probe. The setting gates the probe
    /// only; marks from failed switches still show.
    pub fn needs_probe(
        &self,
        settings: &AppSettings,
        accounts: &[PlatformAccount],
        force_refresh: bool,
    ) -> bool {
        let enabled = settings
            .health_check_per_platform
            .get("roblox")
            .copied()
            .unwrap_or(true);
        enabled && !accounts.is_empty() && (force_refresh || !self.checked_this_session)
    }

    /// The probe, on the job pool.
    pub fn probe(backend: &dyn Backend) -> Result<Vec<String>, BackendError> {
        backend.roblox_check_sessions()
    }

    /// Stores the probe's answer. A failure keeps what was known.
    pub fn finish_probe(&mut self, result: Result<Vec<String>, BackendError>) -> WarningLoad {
        if let Ok(dead) = result {
            self.dead
                .replace(dead.into_iter().map(|id| (id, SessionState::Expired)));
            self.checked_this_session = true;
        }
        self.warning_map()
    }

    /// The whole load, for callers that may block.
    pub fn load_blocking(
        &mut self,
        backend: &dyn Backend,
        settings: &AppSettings,
        accounts: &[PlatformAccount],
        force_refresh: bool,
    ) -> WarningLoad {
        if !self.needs_probe(settings, accounts, force_refresh) {
            return self.warning_map();
        }
        let result = Self::probe(backend);
        self.finish_probe(result)
    }
}
