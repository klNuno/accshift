//! A switch link can carry a one-shot Stream Deck reply token. The first
//! half identifies a local pipe; the other half authenticates the reply.

use crate::platforms::PlatformAccount;

#[derive(Clone, PartialEq, Eq)]
pub struct DeckRequest(String);

impl std::fmt::Debug for DeckRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeckRequest")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeckAction {
    Reply(DeckRequest, DeckResult),
    VerifySteam(DeckRequest, PlatformAccount),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeckResult {
    Refused,
    Failed,
    Unverified,
    /// Switched, and the app has said that the launcher did not start.
    NotStarted,
    Reconnect,
    Confirmed,
}

impl DeckRequest {
    pub(super) fn from_url(url: &str) -> Option<Self> {
        let (path, token) = url.split_once("?deck=")?;
        if path.contains(['?', '#'])
            || token.len() != 64
            || !token
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        Some(Self(token.into()))
    }

    /// Called off the UI thread. No creation, retry, flush or wait for a
    /// listener. The client cannot grant impersonation to the pipe server.
    #[cfg(windows)]
    pub fn send(self, result: DeckResult) {
        use std::io::Write;
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use std::ptr::null;
        use windows_sys::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT};

        let (name, proof) = self.0.split_at(32);
        let Ok(mut pipe) = std::fs::OpenOptions::new()
            .write(true)
            // SECURITY_ANONYMOUS. The std setter adds SECURITY_SQOS_PRESENT.
            .security_qos_flags(0)
            .open(format!(r"\\.\pipe\accshift-deck-{name}"))
        else {
            return;
        };
        // SAFETY: the live file owns this handle; the two optional arguments
        // are null and the mode is borrowed for the duration of this call.
        if unsafe { SetNamedPipeHandleState(pipe.as_raw_handle(), &PIPE_NOWAIT, null(), null()) }
            == 0
        {
            return;
        }
        let status = match result {
            DeckResult::Refused => "refused",
            DeckResult::Failed => "failed",
            DeckResult::Unverified | DeckResult::NotStarted => "unverified",
            DeckResult::Reconnect => "reconnect",
            DeckResult::Confirmed => "confirmed",
        };
        let _ = pipe.write_all(format!("{proof}:{status}").as_bytes());
    }

    #[cfg(not(windows))]
    pub fn send(self, _: DeckResult) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Node 22+ and the Stream Deck sources"]
    fn deck_windows_pipe_round_trip() {
        use std::io::{BufRead, BufReader};
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let mut node = Command::new("node")
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .current_dir("../../integrations/streamdeck")
            .args([
                "--input-type=module",
                "-e",
                r#"
                import { listenForResult } from './src/result.js';
                const channel = await listenForResult(5000);
                console.log(channel.token);
                if (await channel.result !== 'confirmed') process.exitCode = 1;
            "#,
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut token = String::new();
        BufReader::new(node.stdout.take().unwrap())
            .read_line(&mut token)
            .unwrap();
        let url = format!("accshift://switch/steam/1?deck={}", token.trim());
        DeckRequest::from_url(&url)
            .unwrap()
            .send(DeckResult::Confirmed);
        assert!(node.wait().unwrap().success());
    }

    #[test]
    fn deck_only_accepts_a_single_fixed_width_lowercase_hex_token() {
        let token = "ab".repeat(32);
        let url = format!("accshift://switch/steam/1?deck={token}");
        let request = DeckRequest::from_url(&url).unwrap();
        assert!(!format!("{request:?}").contains(&token));
        for invalid in [
            format!("{url}/other"),
            format!("{url}&deck={token}"),
            format!("{url}#x"),
            format!("{url}?deck={token}"),
            url.replace('?', "#?"),
            url.replace(&token, &token.to_uppercase()),
            url.replace(&token, &".".repeat(64)),
            url[..url.len() - 1].to_owned(),
        ] {
            assert!(DeckRequest::from_url(&invalid).is_none());
        }
    }
}
