//! Account warning presentation.

use crate::text::Text;

/// The colour of a warning chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningTone {
    Red,
    Orange,
    /// A session to renew (expired, or a password to type again): not a
    /// ban, so never the ban colours.
    Blue,
}

/// One warning chip.
#[derive(Debug, Clone, PartialEq)]
pub struct WarningChip {
    pub tone: WarningTone,
    pub text: Text,
}

/// What a card, a list row and a tooltip show for an account with a warning.
#[derive(Debug, Clone, PartialEq)]
pub struct WarningPresentation {
    pub tooltip: Text,
    pub card_outline_tone: Option<WarningTone>,
    pub list_has_red: bool,
    pub list_has_orange: bool,
    pub list_has_blue: bool,
    pub chips: Vec<WarningChip>,
}

impl WarningPresentation {
    /// Keep a session visible even when a ban takes the outline and tooltip.
    pub fn session_label(&self) -> Option<&'static str> {
        self.chips
            .iter()
            .find_map(|chip| match chip.text.key_str()? {
                "session.expired" | "roblox.sessionExpired" => Some("session.reconnectLabel"),
                "session.passwordNeeded" => Some("session.passwordLabel"),
                _ => None,
            })
    }
}

/// What a warning load hands back: the map to show, how the load ended
/// (`None` when it does not report an end) and the toasts to show.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WarningLoad {
    pub warnings: std::collections::BTreeMap<String, WarningPresentation>,
    pub outcome: Option<super::WarningRefreshOutcome>,
    pub toasts: Vec<super::ToastRequest>,
}
