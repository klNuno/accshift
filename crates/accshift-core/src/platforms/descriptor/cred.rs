//! Credential Manager access for descriptors, in a shape that compiles
//! everywhere. Only Windows has one: elsewhere no entry exists, and the schema
//! refuses a descriptor that names any.
//!
//! As for the registry, an entry is named by a literal string, so the check
//! against the roots at load time covers every entry that can be touched.

use serde::{Deserialize, Serialize};

/// A generic entry, all of it but its name. No `Debug`: the blob is a secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    pub user: Option<String>,
    pub comment: Option<String>,
    pub alias: Option<String>,
    pub persist: u32,
    pub blob: Vec<u8>,
}

impl Credential {
    /// The bytes a snapshot holds, once encrypted.
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| format!("Could not store a credential: {e}"))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        // The parser's own message may quote the secret.
        serde_json::from_slice(bytes).map_err(|_| "A stored credential is not readable".to_string())
    }
}

/// Renders an entry's full location for messages and dry-run output.
pub fn display(target: &str) -> String {
    format!("Credential Manager\\{target}")
}

#[cfg(windows)]
mod imp {
    use super::Credential;
    use crate::os::credentials::{self, Entry};

    pub fn read(target: &str) -> Result<Option<Credential>, String> {
        Ok(credentials::read(target)?.map(|entry| Credential {
            user: entry.user,
            comment: entry.comment,
            alias: entry.alias,
            persist: entry.persist,
            blob: entry.blob,
        }))
    }

    pub fn write(target: &str, credential: &Credential) -> Result<(), String> {
        let credential = credential.clone();
        let entry = Entry {
            user: credential.user,
            comment: credential.comment,
            alias: credential.alias,
            persist: credential.persist,
            blob: credential.blob,
        };
        credentials::write(target, &entry)
    }

    pub fn delete(target: &str) -> Result<(), String> {
        credentials::delete(target)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Credential;

    pub fn read(_target: &str) -> Result<Option<Credential>, String> {
        Ok(None)
    }

    pub fn write(target: &str, _credential: &Credential) -> Result<(), String> {
        Err(format!(
            "Could not write credential {target}: this system has no Credential Manager"
        ))
    }

    pub fn delete(_target: &str) -> Result<(), String> {
        Ok(())
    }
}

/// `None` when there is no such entry. A failed read is an error, never `None`.
pub fn read(target: &str) -> Result<Option<Credential>, String> {
    #[cfg(test)]
    if let Some(found) = fake::read(target) {
        return found;
    }
    imp::read(target)
}

/// Creates the entry or replaces the one there is.
pub fn write(target: &str, credential: &Credential) -> Result<(), String> {
    #[cfg(test)]
    if let Some(result) = fake::write(target, credential) {
        return result;
    }
    imp::write(target, credential)
}

/// Removes the entry. One that is not there is a success.
pub fn delete(target: &str) -> Result<(), String> {
    #[cfg(test)]
    if let Some(result) = fake::delete(target) {
        return result;
    }
    imp::delete(target)
}

/// An in-memory Credential Manager for the current test thread.
#[cfg(test)]
pub(crate) mod fake {
    use super::Credential;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Store {
        entries: HashMap<String, Credential>,
        fail_reads: bool,
        fail_writes: bool,
    }

    thread_local! {
        static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
    }

    // The tests that drive it run on Windows only, as for the registry.

    /// Routes this thread's credential calls to memory until dropped.
    #[cfg(windows)]
    pub struct Installed;

    #[cfg(windows)]
    impl Drop for Installed {
        fn drop(&mut self) {
            STORE.with(|store| *store.borrow_mut() = None);
        }
    }

    #[cfg(windows)]
    pub fn install() -> Installed {
        STORE.with(|store| *store.borrow_mut() = Some(Store::default()));
        Installed
    }

    #[cfg(windows)]
    pub fn fail_reads(fail: bool) {
        let _ = with(|store| store.fail_reads = fail);
    }

    /// Fails the removals too.
    #[cfg(windows)]
    pub fn fail_writes(fail: bool) {
        let _ = with(|store| store.fail_writes = fail);
    }

    /// Runs `call` on the store, `None` when no fake is installed.
    fn with<T>(call: impl FnOnce(&mut Store) -> T) -> Option<T> {
        STORE.with(|store| store.borrow_mut().as_mut().map(call))
    }

    fn unless<T>(failing: bool, value: impl FnOnce() -> T) -> Result<T, String> {
        if failing {
            return Err("The Credential Manager is not available".to_string());
        }
        Ok(value())
    }

    pub(super) fn read(target: &str) -> Option<Result<Option<Credential>, String>> {
        with(|store| unless(store.fail_reads, || store.entries.get(target).cloned()))
    }

    pub(super) fn write(target: &str, credential: &Credential) -> Option<Result<(), String>> {
        with(|store| {
            unless(store.fail_writes, || {
                store.entries.insert(target.to_string(), credential.clone());
            })
        })
    }

    pub(super) fn delete(target: &str) -> Option<Result<(), String>> {
        with(|store| {
            unless(store.fail_writes, || {
                store.entries.remove(target);
            })
        })
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// The one test on the real Credential Manager: an entry of its own, gone
    /// with the logon session at the latest.
    #[test]
    fn an_entry_comes_back_as_it_was_written() {
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = imp::delete(&self.0);
            }
        }
        const SESSION: u32 = 1;
        let target = format!("accshift-test-{}", std::process::id());
        let _cleanup = Cleanup(target.clone());
        assert!(imp::read(&target).unwrap().is_none());
        assert!(imp::delete(&target).is_ok());

        let mut credential = Credential {
            user: Some("someone é".to_string()),
            comment: None,
            alias: None,
            persist: SESSION,
            blob: vec![0, 1, 0, 255, 10],
        };
        imp::write(&target, &credential).unwrap();
        assert!(imp::read(&target).unwrap().as_ref() == Some(&credential));
        credential.blob = Vec::new();
        credential.comment = Some("changed".to_string());
        imp::write(&target, &credential).unwrap();
        assert!(imp::read(&target).unwrap().as_ref() == Some(&credential));

        imp::delete(&target).unwrap();
        assert!(imp::read(&target).unwrap().is_none());
    }
}
