//! The i18n runtime: the locales, the boot locale choice, the embedded
//! dictionaries and the template formatter.
//!
//! The dictionaries are `i18n/<locale>.json`, embedded here. A key missing
//! from a locale falls back to English, then to the key itself.

use crate::js;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

/// A shipped locale. The code is a lowercase BCP 47 tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Locale {
    #[default]
    En,
    Es,
    Fr,
    Pt,
    PtBr,
    Ru,
    Zh,
}

pub const DEFAULT_LOCALE: Locale = Locale::En;

/// Every locale, in picker order.
pub const LOCALES: [Locale; 7] = [
    Locale::En,
    Locale::Es,
    Locale::Fr,
    Locale::Pt,
    Locale::PtBr,
    Locale::Ru,
    Locale::Zh,
];

/// One entry of the language picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageOption {
    pub code: Locale,
    pub label_key: &'static str,
}

/// Default first, then alphabetical by code: the settings picker order.
pub const LANGUAGE_OPTIONS: [LanguageOption; 7] = [
    LanguageOption {
        code: Locale::En,
        label_key: "language.english",
    },
    LanguageOption {
        code: Locale::Es,
        label_key: "language.spanish",
    },
    LanguageOption {
        code: Locale::Fr,
        label_key: "language.french",
    },
    LanguageOption {
        code: Locale::Pt,
        label_key: "language.portuguese",
    },
    LanguageOption {
        code: Locale::PtBr,
        label_key: "language.portugueseBrazil",
    },
    LanguageOption {
        code: Locale::Ru,
        label_key: "language.russian",
    },
    LanguageOption {
        code: Locale::Zh,
        label_key: "language.chinese",
    },
];

impl Locale {
    pub fn code(self) -> &'static str {
        match self {
            Locale::En => "en",
            Locale::Es => "es",
            Locale::Fr => "fr",
            Locale::Pt => "pt",
            Locale::PtBr => "pt-br",
            Locale::Ru => "ru",
            Locale::Zh => "zh",
        }
    }

    /// The locale spelled exactly `code`.
    pub fn from_code(code: &str) -> Option<Locale> {
        LOCALES.into_iter().find(|locale| locale.code() == code)
    }

    /// The deflated packed value table built by `build.rs`.
    fn packed_values_deflate(self) -> &'static [u8] {
        match self {
            Locale::En => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-en.deflate")),
            Locale::Es => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-es.deflate")),
            Locale::Fr => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-fr.deflate")),
            Locale::Pt => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-pt.deflate")),
            Locale::PtBr => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-pt-br.deflate")),
            Locale::Ru => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-ru.deflate")),
            Locale::Zh => include_bytes!(concat!(env!("OUT_DIR"), "/i18n-zh.deflate")),
        }
    }
}

impl std::fmt::Display for Locale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}

impl Serialize for Locale {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.code())
    }
}

impl<'de> Deserialize<'de> for Locale {
    /// Lenient like [`normalize_locale`]: anything unknown reads as English.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(normalize_locale(Some(&value)))
    }
}

/// True for the code of a supported locale.
pub fn is_locale(value: Option<&Value>) -> bool {
    js::as_str(value).and_then(Locale::from_code).is_some()
}

/// The locale of a code, or English for anything else.
pub fn normalize_locale(value: Option<&Value>) -> Locale {
    js::as_str(value)
        .and_then(Locale::from_code)
        .unwrap_or(DEFAULT_LOCALE)
}

/// The first supported locale among the OS's preferred languages, most
/// preferred first: the exact tag first, then its base subtag, so "pt-BR" is `pt-br` while
/// "pt-PT", "es-419" and "zh-CN" land on `pt`, `es` and `zh`.
pub fn detect_preferred_locale<S: AsRef<str>>(candidates: &[S]) -> Locale {
    for raw in candidates {
        let normalized = js::trim(raw.as_ref()).to_lowercase();
        if normalized.is_empty() {
            continue;
        }
        if let Some(locale) = Locale::from_code(&normalized) {
            return locale;
        }
        let base = normalized.split('-').next().unwrap_or_default();
        if let Some(locale) = Locale::from_code(base) {
            return locale;
        }
    }
    DEFAULT_LOCALE
}

/// The locale the first frame renders in: the stored settings' language, or
/// the OS's preferred one when no settings exist yet.
pub fn boot_locale<S: AsRef<str>>(stored_settings: Option<&Value>, preferred: &[S]) -> Locale {
    let raw = js::as_record(stored_settings);
    match raw.and_then(|record| record.get("language").map(Some)) {
        Some(language) => normalize_locale(language),
        None => detect_preferred_locale(preferred),
    }
}

/// A dictionary: message key to template.
pub type Dictionary = HashMap<String, String>;

const PACKED_KEYS_DEFLATE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/i18n-keys.deflate"));
const MISSING_SENTINEL: &str = "\x01";

/// NUL-terminated UTF-8 strings inflated once from a deflated blob.
struct PackedList {
    buf: String,
    /// Start byte offset of each entry, plus `buf.len()` as the trailing bound.
    starts: Vec<u32>,
}

impl PackedList {
    fn inflate(deflated: &[u8]) -> Self {
        let bytes = miniz_oxide::inflate::decompress_to_vec(deflated).unwrap_or_default();
        let buf = String::from_utf8(bytes).unwrap_or_default();
        let mut starts = Vec::new();
        let mut pos = 0usize;
        for (i, &b) in buf.as_bytes().iter().enumerate() {
            if b == 0 {
                starts.push(pos as u32);
                pos = i + 1;
            }
        }
        starts.push(pos as u32);
        Self { buf, starts }
    }

    fn len(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    fn get(&self, index: usize) -> Option<&str> {
        let start = *self.starts.get(index)? as usize;
        let next = *self.starts.get(index + 1)? as usize;
        self.buf.get(start..next.checked_sub(1)?)
    }

    fn index_of(&self, needle: &str) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.get(mid)?.cmp(needle) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }
}

fn packed_keys() -> &'static PackedList {
    static KEYS: OnceLock<PackedList> = OnceLock::new();
    KEYS.get_or_init(|| PackedList::inflate(PACKED_KEYS_DEFLATE))
}

fn packed_values(locale: Locale) -> &'static PackedList {
    static VALUES: [OnceLock<PackedList>; 7] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let index = LOCALES
        .iter()
        .position(|candidate| *candidate == locale)
        .unwrap_or(0);
    VALUES[index].get_or_init(|| PackedList::inflate(LOCALES[index].packed_values_deflate()))
}

/// The parsed dictionary of `locale`, built once.
pub fn dictionary(locale: Locale) -> &'static Dictionary {
    static CACHE: [OnceLock<Dictionary>; 7] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let index = LOCALES
        .iter()
        .position(|candidate| *candidate == locale)
        .unwrap_or(0);
    CACHE[index].get_or_init(|| {
        let keys = packed_keys();
        let vals = packed_values(LOCALES[index]);
        let mut map = HashMap::with_capacity(keys.len());
        for i in 0..keys.len() {
            if let (Some(k), Some(v)) = (keys.get(i), vals.get(i)) {
                if v != MISSING_SENTINEL {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
        map
    })
}

/// A value for a `{param}` placeholder.
#[derive(Debug, Clone, PartialEq)]
pub enum TranslationValue {
    Str(String),
    Num(f64),
    Bool(bool),
    /// `null` or `undefined`: prints nothing.
    Null,
}

impl TranslationValue {
    /// `String(value)`, empty for `Null`.
    pub fn render(&self) -> String {
        match self {
            TranslationValue::Str(text) => text.clone(),
            TranslationValue::Num(number) => js::number_to_string(*number),
            TranslationValue::Bool(flag) => flag.to_string(),
            TranslationValue::Null => String::new(),
        }
    }
}

impl From<&str> for TranslationValue {
    fn from(value: &str) -> Self {
        TranslationValue::Str(value.to_string())
    }
}
impl From<String> for TranslationValue {
    fn from(value: String) -> Self {
        TranslationValue::Str(value)
    }
}
impl From<&String> for TranslationValue {
    fn from(value: &String) -> Self {
        TranslationValue::Str(value.clone())
    }
}
impl From<bool> for TranslationValue {
    fn from(value: bool) -> Self {
        TranslationValue::Bool(value)
    }
}
impl From<f64> for TranslationValue {
    fn from(value: f64) -> Self {
        TranslationValue::Num(value)
    }
}
macro_rules! from_int {
    ($($ty:ty),*) => {$(
        impl From<$ty> for TranslationValue {
            fn from(value: $ty) -> Self {
                TranslationValue::Num(value as f64)
            }
        }
    )*};
}
from_int!(i32, i64, u32, u64, usize);
impl<T: Into<TranslationValue>> From<Option<T>> for TranslationValue {
    fn from(value: Option<T>) -> Self {
        value.map_or(TranslationValue::Null, Into::into)
    }
}

/// Named parameters for [`translate_with`].
pub type TranslationParams<'a> = [(&'a str, TranslationValue)];

/// Every `{word}` (ASCII word characters) of `template` becomes its
/// parameter, or nothing when the parameter is absent or null. Without
/// parameters the template is returned as is.
pub fn format_template(template: &str, params: Option<&TranslationParams<'_>>) -> String {
    let Some(params) = params else {
        return template.to_string();
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let word_len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if word_len > 0 && after.as_bytes().get(word_len) == Some(&b'}') {
            let key = &after[..word_len];
            if let Some((_, value)) = params.iter().find(|(name, _)| *name == key) {
                out.push_str(&value.render());
            }
            rest = &after[word_len + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The template of `key`: the locale's, else English, else the key.
pub fn template(locale: Locale, key: &str) -> &str {
    lookup_packed(packed_keys(), packed_values(locale), locale, key)
}

fn lookup_packed<'a>(
    keys: &PackedList,
    vals: &'a PackedList,
    locale: Locale,
    key: &'a str,
) -> &'a str {
    let Some(index) = keys.index_of(key) else {
        return key;
    };
    if let Some(value) = vals.get(index).filter(|&v| v != MISSING_SENTINEL) {
        return value;
    }
    if locale != DEFAULT_LOCALE {
        if let Some(value) = packed_values(DEFAULT_LOCALE)
            .get(index)
            .filter(|&v| v != MISSING_SENTINEL)
        {
            return value;
        }
    }
    key
}

/// The text of `key` in `locale`.
pub fn translate(locale: Locale, key: &str) -> String {
    template(locale, key).to_string()
}

/// The text of `key` in `locale`, its placeholders filled from `params`.
pub fn translate_with(locale: Locale, key: &str, params: &TranslationParams<'_>) -> String {
    format_template(template(locale, key), Some(params))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A French value table without "app.loading": the lookup must serve the
    /// real English string for it, not the key.
    #[test]
    fn falls_back_to_en_for_a_key_missing_from_a_locale() {
        let keys = packed_keys();
        let fr_orig = packed_values(Locale::Fr);
        let mut raw = Vec::new();
        for i in 0..keys.len() {
            let k = keys.get(i).unwrap();
            let v = if k == "app.loading" {
                MISSING_SENTINEL
            } else {
                fr_orig.get(i).unwrap()
            };
            raw.extend_from_slice(v.as_bytes());
            raw.push(0);
        }
        let fr_without = PackedList::inflate(&miniz_oxide::deflate::compress_to_vec(&raw, 6));
        assert_eq!(
            lookup_packed(keys, &fr_without, Locale::Fr, "app.loading"),
            "Loading..."
        );
        assert_eq!(
            lookup_packed(keys, &fr_without, Locale::Fr, "app.loading"),
            translate(Locale::En, "app.loading")
        );
        assert_eq!(
            lookup_packed(keys, &fr_without, Locale::Fr, "common.close"),
            "Fermer"
        );
    }

    #[test]
    fn packed_tables_match_source_json_exactly() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("i18n");
        for locale in LOCALES {
            let text = std::fs::read_to_string(root.join(format!("{}.json", locale.code())))
                .expect("read i18n json");
            let expected: BTreeMap<String, String> =
                serde_json::from_str(&text).expect("parse i18n json");
            let dict = dictionary(locale);
            assert_eq!(dict.len(), expected.len(), "{}", locale.code());
            for (k, v) in &expected {
                assert_eq!(template(locale, k), v.as_str(), "{}:{k}", locale.code());
                assert_eq!(dict.get(k), Some(v), "{}:{k}", locale.code());
            }
        }
    }
}
