//! The order of a Steam stop, without a Steam client.

use super::{client_gone, stop_client, stop_running_steam, StopIo, StopOutcome};
use crate::error::AppError;
use crate::os::ShutdownRequest;
use std::cell::{Cell, RefCell};

const SENT: ShutdownRequest = ShutdownRequest {
    delivered: true,
    through_uac: false,
};
const SENT_THROUGH_UAC: ShutdownRequest = ShutdownRequest {
    delivered: true,
    through_uac: true,
};
const DECLINED: ShutdownRequest = ShutdownRequest {
    delivered: false,
    through_uac: true,
};

/// A client that runs as administrator: a kill is refused, and only the
/// request `exits_on` names makes it exit.
struct ElevatedClient {
    running: Cell<bool>,
    plain: ShutdownRequest,
    elevated: ShutdownRequest,
    exits_on_elevated: bool,
    calls: RefCell<Vec<&'static str>>,
}

impl ElevatedClient {
    fn new(plain: ShutdownRequest, elevated: ShutdownRequest, exits_on_elevated: bool) -> Self {
        Self {
            running: Cell::new(true),
            plain,
            elevated,
            exits_on_elevated,
            calls: RefCell::new(Vec::new()),
        }
    }

    fn stop(&self, force_kill: bool) -> StopOutcome {
        let io = StopIo {
            settle_game: &|| Ok(()),
            client_running: &|| self.running.get(),
            request_shutdown: &|elevated| {
                self.calls
                    .borrow_mut()
                    .push(if elevated { "ask elevated" } else { "ask" });
                if elevated && self.exits_on_elevated {
                    self.running.set(false);
                }
                if elevated {
                    self.elevated
                } else {
                    self.plain
                }
            },
            wait_for_exit: &|| {
                self.calls.borrow_mut().push("wait");
                !self.running.get()
            },
            kill: &|_| {
                self.calls.borrow_mut().push("kill");
                Err(AppError::SteamElevated)
            },
        };
        stop_running_steam(&io, true, force_kill).unwrap()
    }
}

// Regression: the switch wrote the autologin and started a second elevated
// Steam, which a running elevated client ignores, then reported a success.
#[test]
fn an_elevated_client_is_asked_to_exit_through_uac() {
    let client = ElevatedClient::new(SENT, SENT_THROUGH_UAC, true);
    assert_eq!(client.stop(false), StopOutcome::Stopped);
    assert_eq!(
        *client.calls.borrow(),
        ["ask", "wait", "kill", "ask elevated", "wait"]
    );
}

#[test]
fn a_forced_stop_asks_an_elevated_client_through_uac_too() {
    let client = ElevatedClient::new(SENT, SENT_THROUGH_UAC, true);
    assert_eq!(client.stop(true), StopOutcome::Stopped);
    assert_eq!(*client.calls.borrow(), ["kill", "ask elevated", "wait"]);
}

#[test]
fn an_elevated_client_that_stays_needs_elevation() {
    let client = ElevatedClient::new(SENT, SENT_THROUGH_UAC, false);
    assert_eq!(client.stop(false), StopOutcome::NeedsElevation);
}

#[test]
fn a_declined_prompt_is_not_asked_again() {
    let client = ElevatedClient::new(DECLINED, SENT_THROUGH_UAC, true);
    assert_eq!(client.stop(false), StopOutcome::NeedsElevation);
    assert_eq!(*client.calls.borrow(), ["ask", "kill"]);
}

#[test]
fn an_orphaned_elevated_helper_never_starts_a_client() {
    let io = StopIo {
        settle_game: &|| Ok(()),
        client_running: &|| false,
        request_shutdown: &|_| panic!("a request would open a client"),
        wait_for_exit: &|| panic!("nothing was asked"),
        kill: &|client_running| {
            assert!(!client_running);
            Err(AppError::SteamElevated)
        },
    };
    let outcome = stop_running_steam(&io, false, false).unwrap();
    assert_eq!(outcome, StopOutcome::NeedsElevation);
}

#[test]
fn a_switch_goes_on_only_once_the_client_is_gone() {
    let elevated = client_gone(StopOutcome::NeedsElevation, || true);
    assert!(matches!(elevated, Err(AppError::SteamElevated)));
    assert!(client_gone(StopOutcome::NeedsElevation, || false).is_ok());
    assert!(client_gone(StopOutcome::Stopped, || panic!("already stopped")).is_ok());
}

// Regression: a bulk edit, a forget and a cache clear failed with Steam
// already closed when only a web helper outlived it.
#[test]
fn a_helper_that_outlives_the_client_blocks_no_caller() {
    let client = ElevatedClient::new(SENT, SENT, false);
    let stop = |exits: bool| {
        let io = StopIo {
            settle_game: &|| Ok(()),
            client_running: &|| client.running.get(),
            request_shutdown: &|_| {
                client.running.set(!exits);
                SENT
            },
            // The helper is still up.
            wait_for_exit: &|| false,
            kill: &|_| Err(AppError::SteamElevated),
        };
        client.running.set(true);
        stop_client(&io, true, false)
    };
    stop(true).unwrap();
    assert!(matches!(stop(false), Err(AppError::SteamElevated)));
}

#[test]
fn the_game_is_settled_before_anything_of_steam_is_touched() {
    let calls = RefCell::new(Vec::new());
    let stop = |force_kill: bool, settled: fn() -> Result<(), AppError>| {
        calls.borrow_mut().clear();
        let io = StopIo {
            settle_game: &|| {
                calls.borrow_mut().push("game");
                settled()
            },
            client_running: &|| false,
            request_shutdown: &|_| {
                calls.borrow_mut().push("ask");
                SENT
            },
            wait_for_exit: &|| true,
            kill: &|_| {
                calls.borrow_mut().push("kill");
                Ok(())
            },
        };
        stop_client(&io, true, force_kill)
    };
    for (force_kill, touched) in [(false, "ask"), (true, "kill")] {
        let refused = stop(force_kill, || {
            Err(AppError::SteamGameRunning("Portal 2".into()))
        });
        assert!(matches!(refused, Err(AppError::SteamGameRunning(_))));
        assert_eq!(*calls.borrow(), ["game"]);
        stop(force_kill, || Ok(())).unwrap();
        assert_eq!(*calls.borrow(), ["game", touched]);
    }
}
