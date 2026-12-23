//! Registry access for descriptors, in a shape that compiles everywhere.
//!
//! Descriptors name a hive as data, so the engine cannot use the `winreg`
//! constants directly, and the engine itself is not Windows-only: a descriptor
//! may describe a Linux profile with no registry at all. On a non-Windows
//! build these become the honest answer, "there is no registry here".
//!
//! No sandbox check happens here: registry keys are literal strings in the
//! descriptor, never derived from the environment, so the roots check at load
//! time covers them. Those of a restore journal are checked when it is read.

use super::schema::RegistryHive;

/// Renders a value's full location for messages and dry-run output.
pub fn display(hive: RegistryHive, key: &str, value: &str) -> String {
    format!("{}\\{key}\\{value}", hive.as_str())
}

/// Where Windows records installed programs, for one user or for all of them.
const UNINSTALL_HIVES: &[RegistryHive] = &[RegistryHive::CurrentUser, RegistryHive::LocalMachine];

/// Both are scanned because a 32-bit launcher on a 64-bit system registers
/// under the redirected view.
const UNINSTALL_ROOTS: &[&str] = &[
    "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
    "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall",
];

/// The install paths recorded by the uninstall entries carrying the name the
/// launcher displays in "Apps and features".
///
/// Some launchers register no path of their own anywhere else, so this is the
/// only place their install directory can be read from. All of them, since an
/// uninstalled version may leave its entry behind.
pub fn uninstall_entries(display_name: &str, value: &str) -> Vec<String> {
    let mut found = Vec::new();
    for hive in UNINSTALL_HIVES {
        for root in UNINSTALL_ROOTS {
            for name in subkeys(*hive, root) {
                let key = format!("{root}\\{name}");
                if read(*hive, &key, "DisplayName").as_deref() == Some(display_name) {
                    found.extend(read(*hive, &key, value));
                }
            }
        }
    }
    found
}

#[cfg(windows)]
mod imp {
    use super::RegistryHive;
    use crate::os::registry::{self, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::{RegKey, HKEY};

    fn hive(hive: RegistryHive) -> HKEY {
        match hive {
            RegistryHive::CurrentUser => HKEY_CURRENT_USER,
            RegistryHive::LocalMachine => HKEY_LOCAL_MACHINE,
        }
    }

    pub fn subkeys(root: RegistryHive, key: &str) -> Vec<String> {
        RegKey::predef(hive(root))
            .open_subkey(key)
            .map(|key| key.enum_keys().flatten().collect())
            .unwrap_or_default()
    }

    pub fn read(root: RegistryHive, key: &str, value: &str) -> Option<String> {
        registry::read_string(hive(root), key, value)
    }

    pub fn write(root: RegistryHive, key: &str, value: &str, data: &str) -> Result<(), String> {
        registry::write_string(hive(root), key, value, data)
    }

    pub fn delete(root: RegistryHive, key: &str, value: &str) {
        registry::delete_value(hive(root), key, value);
    }

    pub fn read_raw(root: RegistryHive, key: &str, value: &str) -> Option<super::RawValue> {
        registry::read_raw(hive(root), key, value).map(super::RawValue::Native)
    }

    pub fn write_raw(
        root: RegistryHive,
        key: &str,
        value: &str,
        data: &winreg::RegValue,
    ) -> Result<(), String> {
        registry::write_raw(hive(root), key, value, data)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::RegistryHive;

    pub fn read(_root: RegistryHive, _key: &str, _value: &str) -> Option<String> {
        None
    }

    pub fn write(_root: RegistryHive, key: &str, value: &str, _data: &str) -> Result<(), String> {
        Err(format!(
            "Could not write registry value {key}\\{value}: this system has no registry"
        ))
    }

    pub fn delete(_root: RegistryHive, _key: &str, _value: &str) {}

    pub fn read_raw(_root: RegistryHive, _key: &str, _value: &str) -> Option<super::RawValue> {
        None
    }

    pub fn subkeys(_root: RegistryHive, _key: &str) -> Vec<String> {
        Vec::new()
    }
}

fn subkeys(root: RegistryHive, key: &str) -> Vec<String> {
    #[cfg(test)]
    if let Some(found) = fake::subkeys(root, key) {
        return found;
    }
    imp::subkeys(root, key)
}

pub fn read(root: RegistryHive, key: &str, value: &str) -> Option<String> {
    #[cfg(test)]
    if let Some(found) = fake::read(root, key, value) {
        return found;
    }
    imp::read(root, key, value)
}

pub fn write(root: RegistryHive, key: &str, value: &str, data: &str) -> Result<(), String> {
    #[cfg(test)]
    if let Some(result) = fake::write(root, key, value, data) {
        return result;
    }
    imp::write(root, key, value, data)
}

pub fn delete(root: RegistryHive, key: &str, value: &str) {
    #[cfg(test)]
    if fake::delete(root, key, value) {
        return;
    }
    imp::delete(root, key, value)
}

/// A value exactly as stored, so a rollback can put back what [`read`]
/// hides: an empty string or a value that is not a string.
pub enum RawValue {
    #[cfg(windows)]
    Native(winreg::RegValue<'static>),
    #[cfg(test)]
    Fake(String),
}

/// The type a [`RawValue::Fake`] is stored under. Windows has none that high.
#[cfg(test)]
const FAKE_KIND: u32 = u32::MAX;

impl RawValue {
    /// The Windows type number and the bytes, for a caller that stores it.
    pub fn to_parts(&self) -> (u32, Vec<u8>) {
        match *self {
            #[cfg(windows)]
            RawValue::Native(ref value) => (value.vtype.clone() as u32, value.bytes.to_vec()),
            #[cfg(test)]
            RawValue::Fake(ref data) => (FAKE_KIND, data.clone().into_bytes()),
        }
    }

    /// `None` for a type this system does not know.
    pub fn from_parts(kind: u32, data: Vec<u8>) -> Option<Self> {
        #[cfg(test)]
        if kind == FAKE_KIND {
            return String::from_utf8(data).ok().map(RawValue::Fake);
        }
        #[cfg(windows)]
        {
            use winreg::enums::*;
            const KINDS: [RegType; 12] = [
                REG_NONE,
                REG_SZ,
                REG_EXPAND_SZ,
                REG_BINARY,
                REG_DWORD,
                REG_DWORD_BIG_ENDIAN,
                REG_LINK,
                REG_MULTI_SZ,
                REG_RESOURCE_LIST,
                REG_FULL_RESOURCE_DESCRIPTOR,
                REG_RESOURCE_REQUIREMENTS_LIST,
                REG_QWORD,
            ];
            let vtype = KINDS.get(kind as usize)?.clone();
            Some(RawValue::Native(winreg::RegValue {
                bytes: data.into(),
                vtype,
            }))
        }
        #[cfg(not(windows))]
        {
            let _ = (kind, data);
            None
        }
    }
}

/// `None` when the value does not exist at all.
pub fn read_raw(root: RegistryHive, key: &str, value: &str) -> Option<RawValue> {
    #[cfg(test)]
    if let Some(found) = fake::read_raw(root, key, value) {
        return found.map(RawValue::Fake);
    }
    imp::read_raw(root, key, value)
}

/// Writes back a value [`read_raw`] returned, with its type.
pub fn write_raw(
    root: RegistryHive,
    key: &str,
    value: &str,
    data: &RawValue,
) -> Result<(), String> {
    #[cfg(not(any(windows, test)))]
    let _ = (root, key, value);
    match *data {
        #[cfg(windows)]
        RawValue::Native(ref data) => imp::write_raw(root, key, value, data),
        #[cfg(test)]
        RawValue::Fake(ref data) => write(root, key, value, data),
    }
}

/// An in-memory registry for the current test thread, so engine tests can
/// exercise registry steps without writing the real hive.
#[cfg(test)]
pub(crate) mod fake {
    use super::RegistryHive;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Hive {
        values: HashMap<String, String>,
        fail_writes: bool,
        fail_writes_to: Option<String>,
    }

    thread_local! {
        static HIVE: RefCell<Option<Hive>> = const { RefCell::new(None) };
    }

    // The tests that drive it run on Windows only, where registry roots apply.

    /// Routes this thread's registry calls to memory until dropped.
    #[cfg(windows)]
    pub struct Installed;

    #[cfg(windows)]
    impl Drop for Installed {
        fn drop(&mut self) {
            HIVE.with(|hive| *hive.borrow_mut() = None);
        }
    }

    #[cfg(windows)]
    pub fn install() -> Installed {
        HIVE.with(|hive| *hive.borrow_mut() = Some(Hive::default()));
        Installed
    }

    #[cfg(windows)]
    pub fn fail_writes(fail: bool) {
        HIVE.with(|hive| {
            if let Some(hive) = hive.borrow_mut().as_mut() {
                hive.fail_writes = fail;
            }
        });
    }

    /// Fails the writes to one value name only, so a later restore step can
    /// fail after an earlier one went through.
    #[cfg(windows)]
    pub fn fail_writes_to(value: &str) {
        HIVE.with(|hive| {
            if let Some(hive) = hive.borrow_mut().as_mut() {
                hive.fail_writes_to = Some(value.to_string());
            }
        });
    }

    /// The value as stored, untrimmed.
    #[cfg(windows)]
    pub fn get(root: RegistryHive, key: &str, value: &str) -> Option<String> {
        read_raw(root, key, value).flatten()
    }

    fn name(root: RegistryHive, key: &str, value: &str) -> String {
        super::display(root, key, value)
    }

    #[cfg(windows)]
    pub fn set(root: RegistryHive, key: &str, value: &str, data: &str) {
        HIVE.with(|hive| {
            if let Some(hive) = hive.borrow_mut().as_mut() {
                hive.values.insert(name(root, key, value), data.to_string());
            }
        });
    }

    /// Same answer as the real `read`: trimmed, and an empty value reads as
    /// missing.
    pub(super) fn read(root: RegistryHive, key: &str, value: &str) -> Option<Option<String>> {
        read_raw(root, key, value).map(|found| {
            found
                .map(|data| data.trim().to_string())
                .filter(|data| !data.is_empty())
        })
    }

    pub(super) fn read_raw(root: RegistryHive, key: &str, value: &str) -> Option<Option<String>> {
        HIVE.with(|hive| {
            hive.borrow()
                .as_ref()
                .map(|hive| hive.values.get(&name(root, key, value)).cloned())
        })
    }

    pub(super) fn subkeys(root: RegistryHive, key: &str) -> Option<Vec<String>> {
        let under = format!("{}\\{key}\\", root.as_str());
        HIVE.with(|hive| {
            hive.borrow().as_ref().map(|hive| {
                let names: std::collections::BTreeSet<&str> = hive
                    .values
                    .keys()
                    .filter_map(|name| name.strip_prefix(&under)?.split_once('\\'))
                    .map(|(subkey, _)| subkey)
                    .collect();
                names.into_iter().map(str::to_string).collect()
            })
        })
    }

    pub(super) fn write(
        root: RegistryHive,
        key: &str,
        value: &str,
        data: &str,
    ) -> Option<Result<(), String>> {
        HIVE.with(|hive| {
            hive.borrow_mut().as_mut().map(|hive| {
                if hive.fail_writes || hive.fail_writes_to.as_deref() == Some(value) {
                    return Err(format!("Could not write registry value {key}\\{value}"));
                }
                hive.values.insert(name(root, key, value), data.to_string());
                Ok(())
            })
        })
    }

    pub(super) fn delete(root: RegistryHive, key: &str, value: &str) -> bool {
        HIVE.with(|hive| {
            hive.borrow_mut()
                .as_mut()
                .map(|hive| hive.values.remove(&name(root, key, value)))
                .is_some()
        })
    }
}
