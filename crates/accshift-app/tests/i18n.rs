//! The i18n runtime and messages against the embedded dictionaries.

use accshift_app::i18n::{
    boot_locale, detect_preferred_locale, dictionary, format_template, is_locale, normalize_locale,
    translate, translate_with, Locale, TranslationValue, DEFAULT_LOCALE, LANGUAGE_OPTIONS, LOCALES,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

// ------------------------------------------------------------ locale codes

#[test]
fn is_locale_accepts_en() {
    assert!(is_locale(Some(&json!("en"))));
}

#[test]
fn is_locale_accepts_fr() {
    assert!(is_locale(Some(&json!("fr"))));
}

#[test]
fn is_locale_rejects_de() {
    assert!(!is_locale(Some(&json!("de"))));
}

#[test]
fn is_locale_rejects_null() {
    assert!(!is_locale(Some(&Value::Null)));
    assert!(!is_locale(None));
}

#[test]
fn is_locale_rejects_a_number() {
    assert!(!is_locale(Some(&json!(42))));
}

#[test]
fn normalize_locale_passes_a_valid_locale_through() {
    assert_eq!(normalize_locale(Some(&json!("fr"))), Locale::Fr);
}

#[test]
fn normalize_locale_defaults_an_invalid_one_to_en() {
    assert_eq!(normalize_locale(Some(&json!("xx"))), Locale::En);
}

#[test]
fn normalize_locale_defaults_null_to_en() {
    assert_eq!(normalize_locale(Some(&Value::Null)), Locale::En);
}

// ------------------------------------------------------------ translate

#[test]
fn translates_a_known_key_in_en() {
    let result = translate(Locale::En, "common.close");
    assert!(!result.is_empty());
    assert_ne!(result, "common.close");
}

#[test]
fn interpolates_parameters() {
    let result = translate_with(
        Locale::En,
        "time.minutesAgo",
        &[("count", TranslationValue::from(5))],
    );
    assert!(result.contains('5'), "{result}");
}

#[test]
fn serves_fr_strings() {
    assert_eq!(translate(Locale::Fr, "common.close"), "Fermer");
}

#[test]
fn an_unknown_key_renders_as_itself() {
    assert_eq!(translate(Locale::Fr, "no.such.key"), "no.such.key");
}

#[test]
fn format_template_empties_missing_params_and_renders_values() {
    assert_eq!(
        format_template(
            "{a} {b} {missing}",
            Some(&[
                ("a", TranslationValue::from("x")),
                ("b", TranslationValue::from(true))
            ])
        ),
        "x true "
    );
    assert_eq!(format_template("{a}", None), "{a}");
}

// ------------------------------------------------------------ preferred locale

#[test]
fn detect_returns_an_exact_match() {
    assert_eq!(detect_preferred_locale(&["fr"]), Locale::Fr);
}

#[test]
fn detect_falls_back_from_a_regional_tag_to_its_base() {
    assert_eq!(detect_preferred_locale(&["fr-CA"]), Locale::Fr);
}

#[test]
fn detect_defaults_unsupported_locales_to_en() {
    assert_eq!(detect_preferred_locale(&["de-DE"]), Locale::En);
}

#[test]
fn detect_prefers_the_regional_dictionary_when_both_ship() {
    assert_eq!(detect_preferred_locale(&["pt-BR"]), Locale::PtBr);
}

#[test]
fn detect_maps_a_regional_tag_without_a_dictionary_to_its_base() {
    assert_eq!(detect_preferred_locale(&["pt-PT"]), Locale::Pt);
    assert_eq!(detect_preferred_locale(&["es-419"]), Locale::Es);
    assert_eq!(detect_preferred_locale(&["zh-CN"]), Locale::Zh);
}

#[test]
fn detect_defaults_to_en_with_no_languages() {
    assert_eq!(detect_preferred_locale::<&str>(&[]), Locale::En);
}

#[test]
fn detect_skips_an_unsupported_entry_and_matches_a_later_one() {
    assert_eq!(detect_preferred_locale(&["de-DE", "en-GB"]), Locale::En);
}

#[test]
fn boot_locale_reads_stored_settings_then_the_os() {
    let stored = json!({ "language": "ru" });
    assert_eq!(boot_locale(Some(&stored), &["fr-FR"]), Locale::Ru);
    assert_eq!(
        boot_locale(Some(&json!({ "language": "xx" })), &["fr-FR"]),
        Locale::En
    );
    assert_eq!(boot_locale(None, &["fr-FR"]), Locale::Fr);
    assert_eq!(boot_locale(Some(&json!({})), &["zh-CN"]), Locale::Zh);
}

// ------------------------------------------------------------ messages

fn placeholders(value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if len > 0 && after[len..].starts_with('}') {
            found.push(format!("{{{}}}", &after[..len]));
        }
        rest = after;
    }
    found.sort();
    found
}

fn keys(locale: Locale) -> BTreeSet<&'static str> {
    dictionary(locale).keys().map(String::as_str).collect()
}

#[test]
fn has_a_dictionary_for_every_shipped_locale() {
    let shipped: BTreeSet<&str> = LANGUAGE_OPTIONS
        .iter()
        .map(|option| option.code.code())
        .collect();
    let registered: BTreeSet<&str> = LOCALES.iter().map(|locale| locale.code()).collect();
    assert_eq!(registered, shipped);
    assert_eq!(DEFAULT_LOCALE, Locale::En);
}

#[test]
fn every_locale_covers_exactly_the_en_key_set() {
    let en = keys(Locale::En);
    for locale in LOCALES {
        assert_eq!(keys(locale), en, "{}", locale.code());
    }
}

#[test]
fn every_locale_keeps_the_en_placeholders() {
    let en = dictionary(Locale::En);
    for locale in LOCALES {
        let dict = dictionary(locale);
        for (key, value) in en {
            assert_eq!(
                placeholders(dict.get(key).map_or("", String::as_str)),
                placeholders(value),
                "placeholders in {}:{key}",
                locale.code()
            );
        }
    }
}

#[test]
fn no_locale_has_an_em_or_en_dash() {
    for locale in LOCALES {
        for (key, value) in dictionary(locale) {
            assert!(
                !value.contains(['\u{2013}', '\u{2014}']),
                "dash in {}:{key}",
                locale.code()
            );
        }
    }
}

#[test]
fn no_locale_has_an_empty_string() {
    for locale in LOCALES {
        for (key, value) in dictionary(locale) {
            assert!(
                !value.trim().is_empty(),
                "empty message for {}:{key}",
                locale.code()
            );
        }
    }
}

/// The text between the quotes `open` and `close`, quotes included.
fn quoted(text: &str) -> &str {
    const PAIRS: [(char, char); 3] = [('\u{201c}', '\u{201d}'), ('«', '»'), ('\'', '\'')];
    PAIRS
        .iter()
        .find_map(|&(open, close)| {
            let start = text.find(open)?;
            let end = text.rfind(close).filter(|end| *end > start)?;
            Some(&text[start..end + close.len_utf8()])
        })
        .unwrap_or_else(|| panic!("no quoted label in: {text}"))
}

#[test]
fn both_riot_sign_in_texts_name_the_checkbox_the_same_way() {
    for locale in LOCALES {
        let dict = dictionary(locale);
        assert_eq!(
            quoted(&dict["riot.captureSignInFirst"]),
            quoted(&dict["session.reconnectRiot"]),
            "{}",
            locale.code()
        );
    }
}

#[test]
fn a_riot_capture_with_nothing_to_save_starts_with_what_to_do() {
    // Signed in already with the client closed: opening it is enough. A toast
    // shows about 50 characters before it is cut.
    for (locale, start) in [
        (Locale::En, "Open Riot Client, and sign in if needed"),
        (
            Locale::Es,
            "Abre el cliente de Riot e inicia sesión si hace",
        ),
        (Locale::Fr, "Ouvre Riot Client, et connecte-toi si besoin"),
        (Locale::Pt, "Abre o cliente Riot e inicia sessão se for"),
        (Locale::PtBr, "Abra o cliente da Riot e entre, se preciso"),
        (
            Locale::Ru,
            "Откройте клиент Riot и при необходимости войдите",
        ),
        (Locale::Zh, "请打开 Riot 客户端，必要时登录"),
    ] {
        let text = &dictionary(locale)["riot.captureSignInFirst"];
        assert!(text.starts_with(start), "{}: {text}", locale.code());
        assert!(start.chars().count() <= 50, "{}", locale.code());
    }
}
