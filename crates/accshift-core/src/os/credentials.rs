//! Windows Credential Manager: one generic entry read, written and removed.

use std::ptr::{null_mut, NonNull};

use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
use windows_sys::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_TYPE_GENERIC,
};

/// A generic entry, all of it but its name. No `Debug`: the blob is a secret.
pub struct Entry {
    pub user: Option<String>,
    pub comment: Option<String>,
    pub alias: Option<String>,
    pub persist: u32,
    pub blob: Vec<u8>,
}

/// `None` when Windows holds no such entry. Any other failure is an error: the
/// caller would take a missing entry for a signed-out session.
pub fn read(target: &str) -> Result<Option<Entry>, String> {
    let name = wide(target);
    let mut found: *mut CREDENTIALW = null_mut();
    // SAFETY: `name` ends on a null and outlives the call, `found` is writable.
    let done = unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) };
    if done == 0 {
        return match last_error() {
            ERROR_NOT_FOUND => Ok(None),
            code => Err(failure("read", target, code)),
        };
    }
    let Some(found) = NonNull::new(found) else {
        return Err(failure("read", target, 0));
    };
    // SAFETY: Windows filled the entry in, and it stays valid until `CredFree`.
    let entry = unsafe { copy(found.as_ref()) };
    // SAFETY: `CredReadW` allocated it, and nothing borrows from it any more.
    unsafe { CredFree(found.as_ptr().cast()) };
    entry
        .map(Some)
        .ok_or_else(|| format!("Credential {target} carries attributes that cannot be copied"))
}

/// Creates the entry or replaces the one there is.
pub fn write(target: &str, entry: &Entry) -> Result<(), String> {
    let mut name = wide(target);
    let mut user = entry.user.as_deref().map(wide);
    let mut comment = entry.comment.as_deref().map(wide);
    let mut alias = entry.alias.as_deref().map(wide);
    let mut blob = entry.blob.clone();
    let text = |value: &mut Option<Vec<u16>>| value.as_mut().map_or(null_mut(), Vec::as_mut_ptr);
    let raw = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        Comment: text(&mut comment),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: entry.persist,
        TargetAlias: text(&mut alias),
        UserName: text(&mut user),
        ..Default::default()
    };
    // SAFETY: every pointer in `raw` is null or a buffer that outlives the call.
    if unsafe { CredWriteW(&raw, 0) } == 0 {
        return Err(failure("write", target, last_error()));
    }
    Ok(())
}

/// Removes the entry. One that is not there is a success.
pub fn delete(target: &str) -> Result<(), String> {
    let name = wide(target);
    // SAFETY: `name` ends on a null and outlives the call.
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        return match last_error() {
            ERROR_NOT_FOUND => Ok(()),
            code => Err(failure("remove", target, code)),
        };
    }
    Ok(())
}

/// `None` for an entry with attributes: writing it back would drop them.
///
/// # Safety
/// `raw` must come from `CredReadW` and not have been freed.
unsafe fn copy(raw: &CREDENTIALW) -> Option<Entry> {
    if raw.AttributeCount > 0 {
        return None;
    }
    let blob = if raw.CredentialBlob.is_null() {
        Vec::new()
    } else {
        std::slice::from_raw_parts(raw.CredentialBlob, raw.CredentialBlobSize as usize).to_vec()
    };
    Some(Entry {
        user: text(raw.UserName),
        comment: text(raw.Comment),
        alias: text(raw.TargetAlias),
        persist: raw.Persist,
        blob,
    })
}

/// # Safety
/// `raw` must be null or point at a null-terminated string.
unsafe fn text(raw: *const u16) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
    Some(String::from_utf16_lossy(std::slice::from_raw_parts(
        raw, len,
    )))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_error() -> u32 {
    // SAFETY: reads this thread's error code, no pointer involved.
    unsafe { GetLastError() }
}

fn failure(action: &str, target: &str, code: u32) -> String {
    format!("Could not {action} credential {target}: Windows error {code}")
}
