//! What an account is called, read where the launcher keeps it.

use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};

#[allow(unused_imports)]
use super::*;

/// The longest an email address may be.
const NAME_MAX_CHARS: usize = 254;

impl DescriptorService {
    /// Whether `label` says more than the account's own id. Some rows hold the
    /// id for want of a name.
    pub(super) fn is_named(&self, account_id: &str, label: &str) -> bool {
        let label = self.normalise_id(label);
        !label.is_empty() && label != account_id
    }

    /// What the launcher calls an account: read in its capture, or in the live
    /// session when `live` says it is the one signed in.
    pub(super) fn launcher_name(
        &self,
        runtime: &Runtime<'_>,
        snapshots: Option<&Path>,
        account_id: &str,
        live: bool,
    ) -> Option<String> {
        let captured = |snapshot: &str| {
            let copy = snapshots?.join(account_id).join(snapshot);
            copy.is_file().then(|| read_decrypted_bytes(&copy).ok())?
        };
        let state = &runtime.profile.state;
        let mut sources = runtime.profile.identity.name.iter();
        sources.find_map(|source| {
            let (held, key, claim) = match source {
                NameSource::JsonFile { path, key, claim } => {
                    let item = state.files.iter().find(|item| item.live == *path)?;
                    let there = || fs::read(runtime.spec_path(path).ok()?).ok();
                    let held = live.then(there).flatten();
                    (
                        held.or_else(|| captured(&item.snapshot))?,
                        key,
                        claim.trim(),
                    )
                }
                NameSource::Credential { target, key } => {
                    let mut items = state.credentials.iter();
                    let item = items.find(|item| item.target == *target)?;
                    let there = || cred::read(target).ok()?;
                    let copy = || Credential::from_bytes(&captured(&item.snapshot)?).ok();
                    let held = live.then(there).flatten().or_else(copy)?;
                    (held.blob.to_vec(), key, "")
                }
                NameSource::NativeHook { name, paths } => {
                    let ctx = runtime.hook_context(paths);
                    let name = hooks::name_hook(name)?.account_name(&ctx, account_id)?;
                    return shown_name(&name);
                }
            };
            let value = json_value(std::str::from_utf8(&held).ok()?, key)?;
            let text = value.as_str()?;
            if claim.is_empty() {
                return shown_name(text);
            }
            shown_name(token_claims(text)?.get(claim)?.as_str()?)
        })
    }
}

/// A name that fits on one line.
fn shown_name(name: &str) -> Option<String> {
    let name = name.trim();
    let fits = !name.is_empty()
        && name.chars().count() <= NAME_MAX_CHARS
        && !name.chars().any(char::is_control);
    fits.then(|| name.to_string())
}

/// What a signed token says, its signature left unchecked: the file is the
/// user's own, and the answer is only shown. The token must never reach a log.
fn token_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?.trim_end_matches('=');
    serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(payload).ok()?).ok()
}
