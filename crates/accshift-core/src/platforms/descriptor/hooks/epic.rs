//! Reading the signed-in Epic account out of the launcher's sealed token.
//!
//! The launcher keeps its access token in a file only this Windows user can
//! open. The account id sits beside the token, and nowhere else in clear.
//!
//! PRIVACY CONSTRAINT: the opened file stays in memory, and only the account
//! id leaves this module. Never log, return or store anything else of it.

use serde::Deserialize;

use super::{HookContext, HookIdentity, NativeHook};

/// The file the descriptor must point this hook at.
const TOKEN_PATH: &str = "token";

pub struct AccessTokenHook;

pub static ACCESS_TOKEN: AccessTokenHook = AccessTokenHook;

impl NativeHook for AccessTokenHook {
    fn name(&self) -> &'static str {
        "epic-access-token"
    }

    fn required_paths(&self) -> &'static [&'static str] {
        &[TOKEN_PATH]
    }

    fn identity(&self, ctx: &HookContext) -> Option<HookIdentity> {
        let sealed = std::fs::read(ctx.path(TOKEN_PATH)?).ok()?;
        // The system's own call, as the launcher sealed it: not a secret of ours.
        let opened = crate::os::decrypt_bytes(&sealed).ok()?;
        Some(HookIdentity {
            id: account_id(&opened)?,
            display_name: None,
        })
    }
}

fn account_id(opened: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Token {
        account_id: String,
    }
    serde_json::from_slice::<Token>(opened)
        .ok()
        .map(|token| token.account_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_account_id_is_read() {
        let opened = br#"{"access_token":"secret","account_id":"0a1b","expires_at":1}"#;
        assert_eq!(account_id(opened).as_deref(), Some("0a1b"));
        for other in [
            &br#"{"access_token":"secret"}"#[..],
            br#"{"account_id":7}"#,
            b"\x01\x00\x00\x00",
            b"",
        ] {
            assert_eq!(account_id(other), None);
        }
    }
}
