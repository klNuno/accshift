//! A live login check for a completed launch. This never updates session
//! marks and does not keep a launcher operation lock while Steam starts.

use super::{accounts, resolve_steam_path, session};
use crate::platforms::session_marks::platform_marks;
use crate::AppCtx;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Login {
    Confirmed,
    Reconnect,
    Unverified,
}

/// Run on a background thread. Dropping the sender cancels the observation.
pub fn verify_login(app: AppCtx, steam_id: &str, username: &str, cancel: Receiver<()>) -> Login {
    if !cfg!(windows) {
        return Login::Unverified;
    }
    let Ok(path) = resolve_steam_path(&app) else {
        return Login::Unverified;
    };
    let Ok(target) = accounts::resolve_target(&path, username, Some(steam_id)) else {
        return Login::Unverified;
    };
    // Cover the existing session watch, including a slow password prompt.
    poll_login(
        target.account_id,
        || session::active_account_id(&path),
        |delay| cancel.recv_timeout(delay) == Err(RecvTimeoutError::Timeout),
        || {
            accounts::is_steam_running()
                && platform_marks(app, "steam")
                    .is_ok_and(|marks| marks.iter().any(|m| m.account_id == steam_id))
        },
    )
}

fn poll_login(
    target: u32,
    mut active: impl FnMut() -> Option<u32>,
    mut wait: impl FnMut(Duration) -> bool,
    needs_login: impl FnOnce() -> bool,
) -> Login {
    for attempt in 0..=120 {
        if attempt != 0 && !wait(Duration::from_secs(1)) {
            return Login::Unverified;
        }
        let current = active();
        if !wait(Duration::ZERO) {
            return Login::Unverified;
        }
        if current == Some(target) {
            return Login::Confirmed;
        }
    }
    if needs_login() {
        Login::Reconnect
    } else {
        Login::Unverified
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_fast_path_and_slow_login_both_need_the_exact_live_user() {
        for delay in [0, 100] {
            let mut reads = 0;
            let mut elapsed = Duration::ZERO;
            assert_eq!(
                poll_login(
                    42,
                    || {
                        reads += 1;
                        (reads > delay).then_some(42)
                    },
                    |time| {
                        elapsed += time;
                        true
                    },
                    || panic!()
                ),
                Login::Confirmed
            );
            assert_eq!(elapsed, Duration::from_secs(delay));
        }
    }

    #[test]
    fn deck_client_closed_another_login_or_superseded_never_confirms() {
        for user in [None, Some(7)] {
            assert_eq!(
                poll_login(42, || user, |_| true, || false),
                Login::Unverified
            );
        }
        assert_eq!(
            poll_login(42, || Some(42), |_| false, || panic!()),
            Login::Unverified
        );
        assert_eq!(poll_login(42, || None, |_| true, || true), Login::Reconnect);
    }
}
