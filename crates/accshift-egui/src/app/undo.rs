//! The "Undo" of a deletion. The toast that announces it carries the button,
//! and the toast leaving the screen is the end of the offer: one clock, which
//! the pointer over the toast stops.

use std::time::Instant;

use accshift_app::actions::toasts::{AddToastOptions, DurationRequest, ToastAction};
use accshift_app::folders::DeletedFolder;
use accshift_app::text::Text;

use super::AppModel;

/// How long a deletion can be undone.
const UNDO_MS: u64 = 10_000;

/// The deletion the user can still undo, one at a time.
#[derive(Default)]
pub(super) struct Undo {
    offered: Option<Offer>,
}

struct Offer {
    toast: u64,
    deletion: Deletion,
}

enum Deletion {
    /// Gone from the stores already: what puts it back.
    Folder(DeletedFolder),
}

impl AppModel {
    /// A folder was deleted, and saved without waiting.
    pub(super) fn offer_folder_undo(&mut self, deleted: DeletedFolder) {
        let text = Text::with("toast.folderDeleted", [("name", deleted.name())]);
        self.offer_undo(text, Deletion::Folder(deleted));
    }

    fn offer_undo(&mut self, text: Text, deletion: Deletion) {
        self.end_undo_offer();
        let action = ToastAction {
            label: Text::key("common.undo"),
            id: "undo".into(),
        };
        let options = AddToastOptions {
            duration: DurationRequest::Ms(UNDO_MS),
            action: Some(action),
            ..AddToastOptions::default()
        };
        let toast = self.toasts.add(text, options, Instant::now());
        self.undo.offered = Some(Offer { toast, deletion });
    }

    /// Settles the deletion as done, its toast gone with the button.
    fn end_undo_offer(&mut self) {
        if let Some(offer) = self.undo.offered.take() {
            self.toasts.remove(offer.toast);
        }
    }

    /// The offer ends with its toast, whatever took it off the screen.
    pub(super) fn tick_undo(&mut self) {
        let offer = self.undo.offered.as_ref();
        if offer.is_some_and(|offer| self.toasts.get(offer.toast).is_none()) {
            self.end_undo_offer();
        }
    }

    /// The click on a toast's button, when it is the "Undo" one.
    pub(super) fn undo_clicked(&mut self, toast: u64) -> bool {
        let Some(offer) = self.undo.offered.take_if(|offer| offer.toast == toast) else {
            return false;
        };
        // The stores belong to the backup until it is over.
        if self.backup.holds_writes() || self.backup.restart_needed() {
            self.undo.offered = Some(offer);
            return true;
        }
        self.toasts.remove(toast);
        match offer.deletion {
            Deletion::Folder(deleted) => {
                if let Some(b) = self.booted.as_mut() {
                    b.stores.restore_folder(&deleted);
                }
                self.refresh_current_items();
            }
        }
        true
    }
}
