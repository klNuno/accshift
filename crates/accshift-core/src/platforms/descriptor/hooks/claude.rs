//! The email address of a Claude account, out of the page's own storage.
//!
//! The Claude app shows a web page, and nothing it writes next to its session
//! says more than an id. The page keeps what the server answered about the
//! account in IndexedDB, under `react-query-cache`: a leveldb of Chromium's,
//! whose values are compressed, and in files of their own when they are long.
//!
//! PRIVACY CONSTRAINT: that answer holds much more than an address. This reader
//! only ever takes the one written right after the id it was asked about, and
//! must never read out, log, or store anything else of it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::discord::find_all;
use super::{HookContext, NameHook};

/// The leveldb, and the folder of the values that are too long for it.
const DATABASE_PATH: &str = "database";
const BLOBS_PATH: &str = "blobs";

const KEY: &str = "react-query-cache";

/// How long a file may be, and a value once decompressed.
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// How much one look reads, whatever the folders hold.
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// What Chromium writes before a value it has compressed with snappy.
const COMPRESSED: &[u8] = &[0xff, 0x11, 0x02];
/// How far that may be: a version number comes first.
const COMPRESSED_WINDOW: usize = 16;

/// How far from the account's id its address is looked for.
const ADDRESS_WINDOW: usize = 512;

/// The blocks of a leveldb log, and the header of each record in one.
const LOG_BLOCK: usize = 32 * 1024;
const LOG_HEADER: usize = 7;
/// What a write starts with, before its entries.
const BATCH_HEADER: usize = 12;
/// The end of a leveldb table, and what follows each of its blocks.
const TABLE_FOOTER: usize = 48;
const TABLE_MAGIC: &[u8] = &[0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb];

pub struct WebCacheHook;

pub static WEB_CACHE: WebCacheHook = WebCacheHook;

impl NameHook for WebCacheHook {
    fn name(&self) -> &'static str {
        "claude-web-cache"
    }

    fn required_paths(&self) -> &'static [&'static str] {
        &[DATABASE_PATH, BLOBS_PATH]
    }

    fn account_name(&self, ctx: &HookContext, id: &str) -> Option<String> {
        let mut files = Vec::new();
        list(ctx.path(DATABASE_PATH)?, 0, &mut files);
        if let Some(blobs) = ctx.path(BLOBS_PATH) {
            // `<database>/<two digits>/<number>`.
            list(blobs, 2, &mut files);
        }
        files.sort_by_key(|(written, _, _)| std::cmp::Reverse(*written));
        let mut left = MAX_TOTAL_BYTES;
        files.into_iter().find_map(|(_, size, path)| {
            left = left.checked_sub(size)?;
            address_in_file(&path, id)
        })
    }
}

/// The files of `dir` and of `depth` levels below, with when each was written
/// and its size.
fn list(dir: &Path, depth: usize, found: &mut Vec<(SystemTime, u64, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() && depth > 0 {
            list(&entry.path(), depth - 1, found);
        } else if meta.is_file() && meta.len() <= MAX_BYTES as u64 {
            let written = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            found.push((written, meta.len(), entry.path()));
        }
    }
}

fn address_in_file(path: &Path, id: &str) -> Option<String> {
    let bytes = || fs::read(path).ok();
    let values = match path.extension().and_then(|end| end.to_str()) {
        Some("log") => log_values(&bytes()?),
        Some("ldb") => table_values(&bytes()?),
        // A value in a file of its own.
        None => vec![bytes()?],
        Some(_) => return None,
    };
    values.iter().find_map(|value| address_of(value, id))
}

/// The address written after the id `id` in one stored value.
fn address_of(value: &[u8], id: &str) -> Option<String> {
    let start = &value[..value.len().min(COMPRESSED_WINDOW)];
    let unpacked = match find_all(start, COMPRESSED).first() {
        Some(at) => unpack(&value[at + COMPRESSED.len()..])?,
        None => value.to_vec(),
    };
    // One-byte strings: a quote, the length, the text.
    let text = |text: &str| [&[b'"', text.len() as u8], text.as_bytes()].concat();
    let (owner, address) = (text("uuid"), text("email_address"));
    let this_one = [owner.as_slice(), &text(id)].concat();
    find_all(&unpacked, &this_one)
        .into_iter()
        .rev()
        .find_map(|at| {
            let rest = &unpacked[at + this_one.len()..];
            let near = &rest[..rest.len().min(ADDRESS_WINDOW)];
            let at = *find_all(near, &address).first()?;
            // An id in between is the one the address belongs to.
            if !find_all(&near[..at], &owner).is_empty() {
                return None;
            }
            let mut rest = near[at + address.len()..].strip_prefix(b"\"")?;
            let len = varint(&mut rest)?;
            let found = std::str::from_utf8(rest.get(..len)?).ok()?;
            found.contains('@').then(|| found.to_string())
        })
}

fn unpack(packed: &[u8]) -> Option<Vec<u8>> {
    let len = snap::raw::decompress_len(packed).ok()?;
    if len > MAX_BYTES {
        return None;
    }
    snap::raw::Decoder::new().decompress_vec(packed).ok()
}

/// The values kept under [`KEY`] in a leveldb log, latest first. A damaged file
/// gives those that come before the damage.
fn log_values(log: &[u8]) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    let mut write = Vec::new();
    for block in log.chunks(LOG_BLOCK) {
        let mut rest = block;
        while let Some((header, after)) = rest.split_at_checked(LOG_HEADER) {
            let len = usize::from(u16::from_le_bytes([header[4], header[5]]));
            let Some((part, after)) = after.split_at_checked(len) else {
                break;
            };
            rest = after;
            // Whole, first, middle, last. Nothing else follows in this block.
            match header[6] {
                1 | 2 => write = part.to_vec(),
                3 | 4 => write.extend_from_slice(part),
                _ => break,
            }
            if matches!(header[6], 1 | 4) {
                batch_values(&std::mem::take(&mut write), &mut found);
            }
        }
    }
    found.reverse();
    found
}

/// Adds those of one write.
fn batch_values(write: &[u8], found: &mut Vec<Vec<u8>>) -> Option<()> {
    let mut rest = write.get(BATCH_HEADER..)?;
    while let Some((kind, after)) = rest.split_first() {
        rest = after;
        let key = sized(&mut rest)?;
        if *kind == 1 {
            let value = sized(&mut rest)?;
            if is_cache(key) {
                found.push(value.to_vec());
            }
        }
    }
    Some(())
}

/// The same as [`log_values`], of a leveldb table: sorted by key, then latest
/// first.
fn table_values(table: &[u8]) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    if let Some(index) = table_index(table) {
        entries(&index, &mut |_, mut handle| {
            if let Some(block) = block(table, &mut handle) {
                entries(&block, &mut |key, value| {
                    if is_cache(key) {
                        found.push(value.to_vec());
                    }
                });
            }
        });
    }
    found
}

/// The block that leads to the others.
fn table_index(table: &[u8]) -> Option<Vec<u8>> {
    let footer = table.get(table.len().checked_sub(TABLE_FOOTER)?..)?;
    let mut handles = footer.strip_suffix(TABLE_MAGIC)?;
    // The first handle is of a block that says nothing of the entries.
    block(table, &mut handles);
    block(table, &mut handles)
}

/// The block a handle leads to, decompressed. Moves past the handle.
fn block(table: &[u8], handle: &mut &[u8]) -> Option<Vec<u8>> {
    let at = varint(handle)?;
    let end = at.checked_add(varint(handle)?)?;
    let block = table.get(at..end)?;
    match table.get(end)? {
        0 => Some(block.to_vec()),
        1 => unpack(block),
        _ => None,
    }
}

/// Each key of a block with its value. A key is written as what it has in common
/// with the one before it, and the rest.
fn entries(block: &[u8], each: &mut dyn FnMut(&[u8], &[u8])) -> Option<()> {
    let (rest, count) = block.split_last_chunk::<4>()?;
    let restarts = usize::try_from(u32::from_le_bytes(*count)).ok()?;
    let mut rest = &rest[..rest.len().checked_sub(restarts.checked_mul(4)?)?];
    let mut key = Vec::new();
    while !rest.is_empty() {
        let common = varint(&mut rest)?;
        let (own, len) = (varint(&mut rest)?, varint(&mut rest)?);
        if common > key.len() {
            return None;
        }
        key.truncate(common);
        key.extend_from_slice(take(&mut rest, own)?);
        each(&key, take(&mut rest, len)?);
    }
    Some(())
}

/// Chromium writes the names of the page in UTF-16, high byte first.
fn is_cache(key: &[u8]) -> bool {
    let name: Vec<u8> = KEY.encode_utf16().flat_map(u16::to_be_bytes).collect();
    !find_all(key, &name).is_empty()
}

fn sized<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = varint(bytes)?;
    take(bytes, len)
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (taken, rest) = bytes.split_at_checked(len)?;
    *bytes = rest;
    Some(taken)
}

fn varint(bytes: &mut &[u8]) -> Option<usize> {
    let mut value = 0u64;
    for shift in (0..35).step_by(7) {
        let byte = take(bytes, 1)?[0];
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return usize::try_from(value).ok();
        }
    }
    None
}

/// What the page stores about one account, as Chromium writes it: for the tests
/// here and for the engine's own.
#[cfg(test)]
pub(in crate::platforms::descriptor) mod fake {
    use super::*;

    pub(super) fn number(mut value: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 0x80 {
            out.push(value as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    pub(super) fn with_size(bytes: &[u8]) -> Vec<u8> {
        [number(bytes.len()), bytes.to_vec()].concat()
    }

    /// The answer about each account, one after the other.
    pub(super) fn answer(accounts: &[(&str, &str)]) -> Vec<u8> {
        let mut out = b"\xff\x0fo\"\x07account".to_vec();
        for (id, address) in accounts {
            let words = ["tagged_id", "user_01Ab", "uuid", id, "email_address"];
            for word in words.iter().chain([address, &"full_name", &"Ada"]) {
                out.push(b'"');
                out.extend(with_size(word.as_bytes()));
            }
        }
        out
    }

    pub(super) fn packed(answer: &[u8]) -> Vec<u8> {
        let packed = snap::raw::Encoder::new().compress_vec(answer).unwrap();
        [COMPRESSED, &packed].concat()
    }

    pub(super) fn key(name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        [b"\x00\x01\x01\x01\x01".as_slice(), &with_size(&name)].concat()
    }

    /// The log of writes that each put one value under one name.
    pub(super) fn log_of(writes: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut log = Vec::new();
        for (name, value) in writes {
            let entry = [with_size(&key(name)), with_size(value)].concat();
            let write = [vec![0; BATCH_HEADER], vec![1], entry].concat();
            let mut rest = write.as_slice();
            let mut first = true;
            while first || !rest.is_empty() {
                let room = LOG_BLOCK - log.len() % LOG_BLOCK;
                if room < LOG_HEADER {
                    log.resize(log.len() + room, 0);
                    continue;
                }
                let (part, after) = rest.split_at(rest.len().min(room - LOG_HEADER));
                let kind = match (first, after.is_empty()) {
                    (true, true) => 1,
                    (true, false) => 2,
                    (false, false) => 3,
                    (false, true) => 4,
                };
                let len = (part.len() as u16).to_le_bytes();
                log.extend([0, 0, 0, 0, len[0], len[1], kind]);
                log.extend_from_slice(part);
                (rest, first) = (after, false);
            }
        }
        log
    }

    /// The log after the page was told about these accounts.
    pub(in crate::platforms::descriptor) fn log(accounts: &[(&str, &str)]) -> Vec<u8> {
        let value = [vec![1], packed(&answer(accounts))].concat();
        log_of(&[(KEY, value)])
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use std::collections::BTreeMap;

    const ADA: &str = "11111111-1111-4111-8111-111111111111";
    const BOB: &str = "22222222-2222-4222-8222-222222222222";
    const BOTH: &[(&str, &str)] = &[(ADA, "ada@example.com"), (BOB, "bob@example.com")];

    fn stored(tag: &str, files: &[(&str, Vec<u8>)]) -> (crate::test_fs::TempDir, HookContext) {
        let root = crate::test_fs::TempDir::new(format!("accshift-claude-hook-{tag}"));
        for (name, bytes) in files {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let paths = [DATABASE_PATH, BLOBS_PATH].map(|name| (name.to_string(), root.join(name)));
        let ctx = HookContext::new(BTreeMap::from(paths));
        (root, ctx)
    }

    fn name(ctx: &HookContext, id: &str) -> Option<String> {
        WEB_CACHE.account_name(ctx, id)
    }

    fn table(entries: &[(Vec<u8>, Vec<u8>)], compressed: bool) -> Vec<u8> {
        let mut table = Vec::new();
        let mut write = |entries: &[(Vec<u8>, Vec<u8>)]| {
            let mut block = Vec::new();
            let mut last: &[u8] = &[];
            for (key, value) in entries {
                let common = key.iter().zip(last).take_while(|(a, b)| a == b).count();
                block.extend(number(common));
                block.extend(number(key.len() - common));
                block.extend(number(value.len()));
                block.extend_from_slice(&key[common..]);
                block.extend_from_slice(value);
                last = key;
            }
            block.extend(0u32.to_le_bytes());
            block.extend(1u32.to_le_bytes());
            if compressed {
                block = snap::raw::Encoder::new().compress_vec(&block).unwrap();
            }
            let handle = [number(table.len()), number(block.len())].concat();
            table.extend(block);
            table.extend([compressed as u8, 0, 0, 0, 0]);
            handle
        };
        let values = write(entries);
        let about = write(&[]);
        let index = write(&[(b"z".to_vec(), values)]);
        let mut footer = [about, index].concat();
        footer.resize(TABLE_FOOTER - TABLE_MAGIC.len(), 0);
        [table, footer, TABLE_MAGIC.to_vec()].concat()
    }

    #[test]
    fn each_account_gets_the_address_written_after_its_own_id() {
        let (_root, ctx) = stored("own", &[("database/000003.log", log(BOTH))]);
        assert_eq!(name(&ctx, ADA).as_deref(), Some("ada@example.com"));
        assert_eq!(name(&ctx, BOB).as_deref(), Some("bob@example.com"));
        assert_eq!(name(&ctx, "33333333-3333-4333-8333-333333333333"), None);
    }

    #[test]
    fn an_account_with_no_address_does_not_get_the_next_one() {
        let mut answer = b"\"\x04uuid".to_vec();
        answer.push(b'"');
        answer.extend(with_size(ADA.as_bytes()));
        answer.extend(fake::answer(&[(BOB, "bob@example.com")]));
        let log = log_of(&[(KEY, packed(&answer))]);
        let (_root, ctx) = stored("next", &[("database/000003.log", log)]);
        assert_eq!(name(&ctx, ADA), None);
        assert_eq!(name(&ctx, BOB).as_deref(), Some("bob@example.com"));
    }

    #[test]
    fn the_latest_write_wins_across_the_blocks_of_a_log() {
        // Noise that does not compress, so that each write takes several blocks.
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        let mut long = |address: &str| {
            let mut answer = answer(&[(ADA, address)]);
            answer.extend((0..90_000).map(|_| noise()));
            [vec![0x81, 0x01], packed(&answer)].concat()
        };
        let writes = [
            (KEY, long("old@example.com")),
            ("something-else", long("wrong@example.com")),
            (KEY, long("new@example.com")),
            ("something-else", long("wrong@example.com")),
        ];
        let (_root, ctx) = stored("blocks", &[("database/000003.log", log_of(&writes))]);
        assert_eq!(name(&ctx, ADA).as_deref(), Some("new@example.com"));
    }

    #[test]
    fn a_table_is_read_like_a_log() {
        for compressed in [false, true] {
            let sequence = |key: Vec<u8>| [key, vec![1; 8]].concat();
            let wrong = packed(&answer(&[(ADA, "wrong@example.com")]));
            let entries = [
                (sequence(key("react-query")), wrong),
                (sequence(key(KEY)), packed(&answer(BOTH))),
            ];
            let files = [("database/000005.ldb", table(&entries, compressed))];
            let (_root, ctx) = stored("table", &files);
            assert_eq!(name(&ctx, BOB).as_deref(), Some("bob@example.com"));
        }
    }

    #[test]
    fn a_value_kept_in_a_file_of_its_own_is_read() {
        let files = [
            ("database/000003.log", log_of(&[(KEY, vec![1, 0xff, 0x11])])),
            ("blobs/1/00/2", packed(&answer(BOTH))),
        ];
        let (_root, ctx) = stored("blob", &files);
        assert_eq!(name(&ctx, ADA).as_deref(), Some("ada@example.com"));
    }

    #[test]
    fn a_damaged_file_never_gives_the_address_of_another() {
        let whole = [
            ("000003.log", log(BOTH)),
            (
                "000005.ldb",
                table(&[(key(KEY), packed(&answer(BOTH)))], true),
            ),
        ];
        for (file, bytes) in whole {
            for cut in 0..bytes.len() {
                let mut bent = bytes.clone();
                bent[cut] ^= 0xff;
                for bytes in [&bytes[..cut], &bent] {
                    let values = match file {
                        "000003.log" => log_values(bytes),
                        _ => table_values(bytes),
                    };
                    let other = "bob@example.com";
                    for value in values {
                        assert_ne!(address_of(&value, ADA).as_deref(), Some(other));
                    }
                }
            }
        }
        // A length that no memory holds.
        let huge = [COMPRESSED, &[0xff, 0xff, 0xff, 0xff, 0x0f], &[0; 9]].concat();
        assert_eq!(address_of(&huge, ADA), None);
    }
}
