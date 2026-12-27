//! UI-free logic of the accshift egui app.
//!
//! - [`backend::Backend`]: one blocking method per backend command, with its
//!   payloads ([`types`]) and error strings ([`error`]).
//! - `mock::MockBackend` (feature `mock` / tests): canned scenario data, for
//!   the parity bench and the tests.
//! - [`real::RealBackend`]: the real backend on `accshift-core`.
//! - [`jobs`]: runs calls off the UI thread and wakes the UI on each result.
//! - [`storage`]: the raw client stores, their saves and refreshes.
//! - [`stores::ClientStores`]: every client store, typed ([`settings`],
//!   [`folders`], [`personas`] and the small ones), over the storage.
//! - [`i18n`]: the seven dictionaries and the translate calls.
//! - [`accounts`]: account loading per tab, profile caches, avatars, priming
//!   and the settings refresh actions, driven through [`jobs`].
//! - [`display`]: folder navigation, search and the flat list of cards a grid
//!   draws.
//! - [`actions`]: dialogs, card actions, navigation, personas, the command
//!   palette, the keyboard model and toasts, as state plus effects.
//! - [`secure`]: the PIN, the inactivity blur, the window activity and the
//!   secure screen; [`streamer`]: streamer mode.
//! - [`bulk_edit`], [`platform_add_flow`], [`platform_shell`] and
//!   [`cs2_bridge`]: the Steam bulk edit, the add-account flow, the platform
//!   shell state and the CS2 bridge queue.
//! - [`lifecycle`]: boot and shutdown order, the updater, single instance,
//!   deep links, autostart and process control.
//! - [`shortcuts`]: the global shortcuts, their settings field, binding
//!   table, conflicts and registration service.

pub mod accounts;
pub mod actions;
pub mod backend;
pub mod bulk_edit;
pub mod cs2_bridge;
pub mod display;
pub mod drag;
pub mod error;
pub mod folders;
pub mod i18n;
pub mod jobs;
pub mod js;
pub mod legacy_web_storage;
pub mod lifecycle;
pub mod menu;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
pub mod personas;
pub mod platform_add_flow;
pub mod platform_shell;
pub mod platforms;
pub mod real;
pub mod secure;
pub mod settings;
pub mod shortcuts;
pub mod storage;
pub mod stores;
pub mod streamer;
pub mod text;
pub mod time;
pub mod types;
#[cfg(windows)]
pub mod wic;

pub use backend::Backend;
pub use error::{BackendError, BackendResult};
