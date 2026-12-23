//! The key receives the result even while the app is minimized. Keep at
//! most one Steam observation and never tie up a job worker waiting for it.

use super::*;
use accshift_app::lifecycle::deep_link::{DeckAction, DeckRequest, DeckResult};
use accshift_core::platforms::steam::verification::{verify_login, Login};
use std::sync::mpsc;

#[cfg(test)]
mod tests;

pub(super) struct Verification {
    toast: u64,
    label: String,
    result: Pending<Login>,
    // Dropping this sender wakes and cancels the thread.
    _cancel: mpsc::Sender<()>,
}

impl AppModel {
    pub(super) fn deck_action(&mut self, ctx: &Context, action: DeckAction) {
        match action {
            DeckAction::Reply(request, result) => {
                if result == DeckResult::Unverified {
                    self.toasts.push_sticky(
                        Toast::new(Text::key("toast.deckUnverified"), ToastKind::Info),
                        Instant::now(),
                    );
                }
                self.reply_to_deck(request, result);
            }
            DeckAction::VerifySteam(request, account) => {
                self.start_deck_verification(ctx, request, account);
            }
        }
    }

    fn reply_to_deck(&mut self, request: DeckRequest, result: DeckResult) {
        #[cfg(test)]
        self.deep_links.replies.push(result);
        if self.real_backend.is_some() {
            self.jobs.run(move |_| request.send(result));
        }
    }

    fn start_deck_verification(
        &mut self,
        ctx: &Context,
        request: DeckRequest,
        account: PlatformAccount,
    ) {
        self.cancel_deck_verification();
        let label = account_label(&account);
        let Some(real) = self.real_backend.as_ref() else {
            self.show_deck_result(label, Login::Unverified);
            return;
        };
        let app = real.context().clone();
        let (cancel, stop) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let reply = request.clone();
        let thread = std::thread::Builder::new()
            .name("steam-login".into())
            .spawn(move || {
                let login = verify_login(app, &account.id, &account.username, stop);
                reply.send(match login {
                    Login::Confirmed => DeckResult::Confirmed,
                    Login::Reconnect => DeckResult::Reconnect,
                    Login::Unverified => DeckResult::Unverified,
                });
                if tx.send(login).is_ok() {
                    ctx.request_repaint();
                }
            });
        if thread.is_err() {
            self.reply_to_deck(request, DeckResult::Unverified);
            self.show_deck_result(label, Login::Unverified);
            return;
        }
        let toast = self.toasts.push_sticky(
            Toast::new(
                Text::with("toast.deckSteamStarted", [("account", label.clone())]),
                ToastKind::Info,
            ),
            Instant::now(),
        );
        self.deep_links.verification = Some(Verification {
            toast,
            label,
            result: Pending::from_receiver(rx),
            _cancel: cancel,
        });
    }

    pub(super) fn cancel_deck_verification(&mut self) {
        if let Some(check) = self.deep_links.verification.take() {
            self.toasts.remove(check.toast);
        }
    }

    pub(super) fn tick_deck_verification(&mut self) {
        for request in self.deep_links.controller.take_displaced_deck_requests() {
            self.reply_to_deck(request, DeckResult::Refused);
        }
        let Some(check) = self.deep_links.verification.as_mut() else {
            return;
        };
        if self.booted.as_ref().is_some_and(|b| {
            let loader = &b.accounts.loading.loader;
            loader.adapter_id() == Some("steam") && loader.switching()
        }) {
            self.cancel_deck_verification();
            return;
        }
        let login = match check.result.poll() {
            Poll::Waiting => return,
            Poll::Ready(login) => login,
            Poll::Gone => Login::Unverified,
        };
        let label = std::mem::take(&mut check.label);
        self.cancel_deck_verification();
        self.show_deck_result(label, login);
    }

    fn show_deck_result(&mut self, label: String, login: Login) {
        let (key, kind) = match login {
            Login::Confirmed => ("toast.deckSteamConfirmed", ToastKind::Success),
            Login::Reconnect => ("toast.deckSteamReconnect", ToastKind::Info),
            Login::Unverified => ("toast.deckSteamUnverified", ToastKind::Info),
        };
        self.toasts.push_sticky(
            Toast::new(Text::with(key, [("account", label)]), kind),
            Instant::now(),
        );
    }
}
