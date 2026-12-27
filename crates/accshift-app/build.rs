// Packs the seven translation JSON files into deflated tables in `OUT_DIR`:
// one shared sorted key list and one value list per locale. The repo keeps
// plain JSON; the binary embeds only the compressed bytes and avoids JSON
// parsing at startup.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const LOCALES: [&str; 7] = ["en", "es", "fr", "pt", "pt-br", "ru", "zh"];
const MISSING_SENTINEL: &str = "\x01";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let out_dir = Path::new(&out_dir);

    let mut maps: Vec<(&str, BTreeMap<String, String>)> = Vec::with_capacity(LOCALES.len());
    let mut key_set: BTreeSet<String> = BTreeSet::new();

    for locale in LOCALES {
        let rel = format!("i18n/{locale}.json");
        println!("cargo:rerun-if-changed={rel}");
        let text =
            std::fs::read_to_string(&rel).unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let map: BTreeMap<String, String> =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("failed to parse {rel}: {e}"));
        for key in map.keys() {
            assert!(!key.contains('\0'), "NUL byte in i18n key {locale}:{key}");
            key_set.insert(key.clone());
        }
        maps.push((locale, map));
    }

    let keys: Vec<String> = key_set.into_iter().collect();

    let mut raw_keys = Vec::new();
    for key in &keys {
        raw_keys.extend_from_slice(key.as_bytes());
        raw_keys.push(0);
    }
    let compressed_keys = miniz_oxide::deflate::compress_to_vec(&raw_keys, 10);
    std::fs::write(out_dir.join("i18n-keys.deflate"), compressed_keys)
        .expect("write i18n-keys.deflate");

    for (locale, map) in maps {
        let mut raw_values = Vec::new();
        for key in &keys {
            match map.get(key) {
                Some(value) => {
                    assert!(
                        !value.contains('\0') && value != MISSING_SENTINEL,
                        "reserved control byte in i18n value {locale}:{key}"
                    );
                    raw_values.extend_from_slice(value.as_bytes());
                }
                None => raw_values.extend_from_slice(MISSING_SENTINEL.as_bytes()),
            }
            raw_values.push(0);
        }
        let compressed = miniz_oxide::deflate::compress_to_vec(&raw_values, 10);
        std::fs::write(out_dir.join(format!("i18n-{locale}.deflate")), compressed)
            .unwrap_or_else(|e| panic!("write i18n-{locale}.deflate: {e}"));
    }
}
