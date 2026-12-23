//! Registry values of every type, captured and put back as they were.
#![cfg(windows)]

use super::*;
use winreg::enums::{REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_SZ};

const HKCU: RegistryHive = RegistryHive::CurrentUser;
/// Not UTF-8, not UTF-16 text, and a zero at each end.
const TOKEN: &[u8] = &[0, 0xFF, 0xD8, 0x01, 0x80, 0];

fn set(kind: u32, data: &[u8]) {
    reg::fake::set_raw(HKCU, TEST_KEY, "token", kind, data);
}

fn get() -> Option<(u32, Vec<u8>)> {
    reg::fake::get_raw(HKCU, TEST_KEY, "token")
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

struct Pc {
    root: PathBuf,
    live: PathBuf,
    ctx: TempCtx,
    service: DescriptorService,
    _registry: reg::fake::Installed,
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn pc(tag: &str) -> Pc {
    let root = scratch(tag);
    let live = root.join("live");
    seed_live_session(&live, b"account-one");
    Pc {
        ctx: TempCtx { root: root.clone() },
        service: registry_service(&live),
        live,
        root,
        _registry: reg::fake::install(),
    }
}

impl Pc {
    fn stored(&self) -> PathBuf {
        let dir = self.service.snapshot_root(&self.ctx, "aaaa1111").unwrap();
        dir.join("registry_token.txt")
    }

    fn capture(&self) {
        self.service.save_snapshot(&self.ctx, "aaaa1111").unwrap();
    }

    fn restore(&self) -> Result<(), String> {
        self.service.restore_snapshot(&self.ctx, "aaaa1111")
    }

    fn cut_restore(&self, step: usize) {
        *self.service.probes.power_cut_at.lock().unwrap() = Some(step);
        let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.restore()));
        assert!(cut.is_err(), "the power was not cut at step {step}");
        *self.service.probes.power_cut_at.lock().unwrap() = None;
    }
}

#[test]
fn a_value_comes_back_with_its_type_and_its_bytes() {
    let _config = config_guard();
    for (kind, data) in [
        (REG_BINARY as u32, TOKEN.to_vec()),
        (REG_DWORD as u32, vec![0, 0, 0, 0]),
        (REG_EXPAND_SZ as u32, utf16("%APPDATA%\\Acme\0")),
        (REG_MULTI_SZ as u32, utf16("one\0two\0\0")),
    ] {
        let pc = pc("registry-typed");
        set(kind, &data);
        pc.capture();
        let stored = fs::read(pc.stored()).unwrap();
        assert!(!stored.windows(data.len()).any(|part| part == data));

        set(REG_BINARY as u32, b"outgoing");
        pc.restore().unwrap();
        assert_eq!(get(), Some((kind, data)));
    }
}

/// Snapshots hold a text as they always have, so older ones keep working and
/// an older version still reads new ones.
#[test]
fn a_text_value_keeps_the_format_of_the_snapshots_already_there() {
    let _config = config_guard();
    let pc = pc("registry-text");
    set(REG_SZ as u32, &utf16("incoming \0"));
    pc.capture();
    assert_eq!(read_decrypted_bytes(&pc.stored()).unwrap(), b"incoming");

    // Written the way every version before this one did.
    crate::snapshot_crypto::write_encrypted_bytes(&pc.stored(), b"from an older version").unwrap();
    set(REG_BINARY as u32, TOKEN);
    pc.restore().unwrap();
    assert_eq!(
        reg::fake::get(HKCU, TEST_KEY, "token").as_deref(),
        Some("from an older version")
    );
}

#[test]
fn an_empty_value_is_no_value() {
    let _config = config_guard();
    for (kind, data) in [
        (REG_BINARY as u32, Vec::new()),
        (REG_SZ as u32, utf16("\0")),
        (REG_EXPAND_SZ as u32, utf16(" \0")),
        (REG_MULTI_SZ as u32, utf16("\0\0")),
    ] {
        let pc = pc("registry-empty");
        set(kind, &data);
        pc.capture();
        assert!(!pc.stored().exists(), "type {kind}");
    }
}

#[test]
fn a_snapshot_that_is_no_value_stops_the_restore_before_a_change() {
    let _config = config_guard();
    let pc = pc("registry-garbage");
    set(REG_BINARY as u32, TOKEN);
    pc.capture();
    seed_live_session(&pc.live, b"account-two");
    set(REG_BINARY as u32, b"outgoing");
    let unknown_type = [b"\xFFreg".as_slice(), &99u32.to_le_bytes(), b"x"].concat();
    for garbage in [b"\xFF\xFE".as_slice(), b"\xFFreg\x03", &unknown_type] {
        crate::snapshot_crypto::write_encrypted_bytes(&pc.stored(), garbage).unwrap();
        let error = pc.restore().unwrap_err();
        assert!(
            error.contains("HKCU\\Software\\AccshiftTest\\token"),
            "{error}"
        );
        assert_eq!(get(), Some((REG_BINARY as u32, b"outgoing".to_vec())));
        let session = fs::read(pc.live.join("session.json")).unwrap();
        assert_eq!(session, b"account-two");
    }
}

#[test]
fn a_restore_cut_at_any_step_gives_the_value_back() {
    let _config = config_guard();
    let pc = pc("registry-cut");
    set(REG_BINARY as u32, TOKEN);
    pc.capture();
    // Three steps: the session file, the value, the session folder.
    for step in 0..=3 {
        set(REG_DWORD as u32, &[7, 0, 0, 0]);
        pc.cut_restore(step);
        if step >= 2 {
            assert_eq!(get(), Some((REG_BINARY as u32, TOKEN.to_vec())));
        }
        pc.service.undo_interrupted_restore(&pc.ctx).unwrap();
        assert_eq!(get(), Some((REG_DWORD as u32, vec![7, 0, 0, 0])), "{step}");
    }
}

#[test]
fn a_value_the_launcher_wrote_after_the_cut_is_left_alone() {
    let _config = config_guard();
    let pc = pc("registry-touched");
    set(REG_BINARY as u32, TOKEN);
    pc.capture();
    set(REG_BINARY as u32, b"outgoing");
    pc.cut_restore(2);
    set(REG_BINARY as u32, b"a new sign-in");
    pc.service.undo_interrupted_restore(&pc.ctx).unwrap();
    assert_eq!(get(), Some((REG_BINARY as u32, b"a new sign-in".to_vec())));
}

#[test]
fn the_plan_sees_a_value_that_is_not_text() {
    let _config = config_guard();
    let pc = pc("registry-plan");
    let runtime = pc.service.runtime(&pc.ctx).unwrap();
    for (note, value) in [("not set", None), ("", Some(TOKEN))] {
        if let Some(data) = value {
            set(REG_BINARY as u32, data);
        }
        let mut plan = pc.service.plan_switch(&pc.ctx, "aaaa1111").unwrap();
        pc.service.plan_capture(&runtime, &mut plan, &pc.root);
        assert!(plan.steps.iter().any(|step| {
            step.action == PlanAction::Capture
                && step.target.ends_with("\\token")
                && step.note == note
        }));
    }
}
