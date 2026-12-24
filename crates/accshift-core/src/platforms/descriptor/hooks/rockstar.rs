//! Reading the signed-in Rockstar account out of the auto sign-in file.
//!
//! The launcher keeps one folder per account, named with eight hexadecimal
//! digits, and `autosignin.dat` says which one it opens by itself: two numbers
//! of four bytes, most significant byte first, `1` then the one that names the
//! folder. The sign-in is `profile.dat` in that folder.
//!
//! The file outlives a sign-out, so an id read here never proves that the
//! session is still good.

use super::{HookContext, HookIdentity, NativeHook};

/// The folder of the profiles, which the session is made of.
const PROFILES_PATH: &str = "profiles";

pub struct AutoSignInHook;

pub static AUTO_SIGN_IN: AutoSignInHook = AutoSignInHook;

impl NativeHook for AutoSignInHook {
    fn name(&self) -> &'static str {
        "rockstar-auto-sign-in"
    }

    fn required_paths(&self) -> &'static [&'static str] {
        &[PROFILES_PATH]
    }

    fn identity(&self, ctx: &HookContext) -> Option<HookIdentity> {
        let profiles = ctx.path(PROFILES_PATH)?;
        let folder = folder_name(&std::fs::read(profiles.join("autosignin.dat")).ok()?)?;
        // Named before its sign-in is written, or after it was removed.
        let sign_in = profiles.join(&folder).join("profile.dat");
        let held = sign_in.metadata().is_ok_and(|meta| meta.len() > 0);
        held.then_some(HookIdentity {
            id: folder,
            display_name: None,
        })
    }

    fn sign_out_ends_copies(&self) -> bool {
        true
    }
}

fn folder_name(auto_sign_in: &[u8]) -> Option<String> {
    let number = auto_sign_in.strip_prefix(&1_u32.to_be_bytes())?;
    let number = u32::from_be_bytes(number.try_into().ok()?);
    Some(format!("{number:08X}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_the_second_number() {
        assert_eq!(
            folder_name(&[0, 0, 0, 1, 0x0A, 0x1B, 0x2C, 0x3D]).as_deref(),
            Some("0A1B2C3D")
        );
        for other in [
            &[][..],
            &[0, 0, 0, 1],
            &[1, 0, 0, 0, 0x0A, 0x1B, 0x2C, 0x3D],
            &[0, 0, 0, 1, 0x0A, 0x1B, 0x2C, 0x3D, 0],
        ] {
            assert_eq!(folder_name(other), None);
        }
    }
}
