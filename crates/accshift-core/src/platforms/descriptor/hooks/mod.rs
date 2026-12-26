//! The escape hatch: compiled steps a descriptor may delegate to.
//!
//! Some launchers keep the signed-in account somewhere no template can point
//! at: Discord buries it in raw leveldb bytes, Riot answers a local HTTPS API,
//! Epic seals it with its token, the EA app has one file per account, Rockstar
//! writes it as a number, and Claude's page keeps the address of an account in
//! a compressed database. Everything else about them is still data, so rather
//! than keep more hand-written platforms, a descriptor names one of the hooks
//! below and the engine calls it where its own steps cannot reach.
//!
//! A hook is deliberately narrow. It receives the paths its descriptor
//! declared for it, already resolved and checked against the sandbox, and
//! nothing else: no descriptor, no config, no way to reach the filesystem
//! outside the roots. Adding one means adding it to [`HOOKS`] or
//! [`NAME_HOOKS`], which is what keeps the allowlist in the schema honest.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) mod claude;
pub(super) mod discord;
pub(super) mod ea;
pub(super) mod epic;
pub(super) mod rockstar;

/// What a hook is allowed to know about this machine.
///
/// The names are the keys of the descriptor's `paths` object, so the hook and
/// the descriptor agree on what each path is for without the hook ever
/// building one itself.
#[derive(Debug, Clone, Default)]
pub struct HookContext {
    paths: BTreeMap<String, PathBuf>,
    since: Option<u64>,
}

impl HookContext {
    pub fn new(paths: BTreeMap<String, PathBuf>) -> Self {
        Self { paths, since: None }
    }

    /// The same, for a session put in place at `since`, in Unix milliseconds:
    /// what the launcher wrote until then names the account that left.
    pub fn since(self, since: u64) -> Self {
        Self {
            since: Some(since),
            ..self
        }
    }

    /// Whether something written at `written` can name the live account.
    pub fn is_current(&self, written: u64) -> bool {
        self.since.is_none_or(|since| written > since)
    }

    /// The path the descriptor declared under `name`, absent when it named
    /// none or when it did not resolve on this machine.
    pub fn path(&self, name: &str) -> Option<&Path> {
        self.paths.get(name).map(PathBuf::as_path)
    }
}

/// The account a hook found signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookIdentity {
    pub id: String,
    /// Shown instead of the raw id when the platform exposes a name.
    pub display_name: Option<String>,
}

/// One compiled step, named by the descriptors entitled to it.
pub trait NativeHook: Sync {
    /// The name a descriptor writes to reach this hook.
    fn name(&self) -> &'static str;

    /// Paths the descriptor must declare for this hook. A descriptor missing
    /// one is refused at load, so the hook never has to guess.
    fn required_paths(&self) -> &'static [&'static str];

    /// The account signed in right now.
    ///
    /// `None` means "could not tell", never "signed out": callers must not
    /// treat it as an empty session.
    fn identity(&self, ctx: &HookContext) -> Option<HookIdentity>;

    /// The declared path of the session, for a launcher that writes the id
    /// outside it and only once it has started on the account. Until then the
    /// id on disk is the one of the account that left, and the engine answers
    /// with the account it put in place.
    fn late_session(&self) -> Option<&'static str> {
        None
    }

    /// Since when, in Unix milliseconds, a launcher that runs since `started` has
    /// been opening its session, for one that gets another in exchange. `None`
    /// once the next one is written and named. Closed before that, the launcher
    /// may leave a session that nothing opens any more.
    fn opening_since(&self, _ctx: &HookContext, _started: u64) -> Option<u64> {
        None
    }

    /// Whether a sign-out in the launcher ends the sessions accshift keeps, and
    /// only a sign-in with "Auto Sign In" ticked says who is there. The user is
    /// then never told to sign out.
    fn sign_out_ends_copies(&self) -> bool {
        false
    }
}

/// A step that only finds what to call an account the engine already knows.
pub trait NameHook: Sync {
    /// The name a descriptor writes to reach this hook.
    fn name(&self) -> &'static str;

    /// As for [`NativeHook::required_paths`].
    fn required_paths(&self) -> &'static [&'static str];

    /// What the launcher calls the account `id`, signed in or not. `None` when
    /// it does not say, or only names somebody else.
    fn account_name(&self, ctx: &HookContext, id: &str) -> Option<String>;
}

/// Every hook a descriptor may name. The schema validates against this list,
/// so a typo is a load error naming the field, not a step that silently does
/// nothing at run time.
static HOOKS: &[&(dyn NativeHook + 'static)] = &[
    &discord::LEVELDB,
    &ea::USER_FILES,
    &epic::ACCESS_TOKEN,
    &rockstar::AUTO_SIGN_IN,
];

pub fn hook(name: &str) -> Option<&'static dyn NativeHook> {
    HOOKS.iter().copied().find(|hook| hook.name() == name)
}

/// The known hook names, for the error message a bad descriptor gets.
pub fn names() -> Vec<&'static str> {
    HOOKS.iter().map(|hook| hook.name()).collect()
}

/// The same for [`NameHook`].
static NAME_HOOKS: &[&(dyn NameHook + 'static)] = &[&claude::WEB_CACHE];

pub fn name_hook(name: &str) -> Option<&'static dyn NameHook> {
    NAME_HOOKS.iter().copied().find(|hook| hook.name() == name)
}

pub fn name_hook_names() -> Vec<&'static str> {
    NAME_HOOKS.iter().map(|hook| hook.name()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_are_reachable_by_the_name_they_declare() {
        for name in names() {
            assert_eq!(hook(name).map(|h| h.name()), Some(name));
        }
        for name in name_hook_names() {
            assert_eq!(name_hook(name).map(|h| h.name()), Some(name));
        }
    }

    #[test]
    fn an_unknown_hook_is_not_invented() {
        assert!(hook("no-such-hook").is_none());
    }

    #[test]
    fn hook_names_are_unique() {
        let mut seen = [names(), name_hook_names()].concat();
        seen.sort_unstable();
        let count = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), count, "two hooks share a name");
    }
}
