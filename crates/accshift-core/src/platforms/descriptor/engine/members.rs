//! A few top-level members of a JSON file, taken and put back in its text: the
//! rest of the file keeps every byte.

use crate::platforms::descriptor::schema::names_member;
use std::ops::Range;

/// What a file that is not there yet starts from.
pub(super) const EMPTY: &str = "{}";

/// One top-level member, by where it is in the text.
struct Member {
    name: String,
    whole: Range<usize>,
    value: Range<usize>,
}

/// The top-level members of a JSON object, in their order.
fn members(text: &str) -> Result<Vec<Member>, String> {
    let body = text.trim_start_matches('\u{feff}');
    serde_json::from_str::<serde::de::IgnoredAny>(body)
        .map_err(|e| format!("it is not valid JSON ({e})"))?;
    if !body.trim_start().starts_with('{') {
        return Err("it is not a JSON object".to_string());
    }
    // The text is valid from here: only its strings need care.
    let bytes = text.as_bytes();
    let blank = |at: usize| bytes[at].is_ascii_whitespace();
    let skip = |mut at: usize| {
        while blank(at) || bytes[at] == b',' || bytes[at] == b':' {
            at += 1;
        }
        at
    };
    let string_end = |start: usize| {
        let mut at = start + 1;
        while bytes[at] != b'"' {
            at += if bytes[at] == b'\\' { 2 } else { 1 };
        }
        at + 1
    };
    let mut found = Vec::new();
    let mut at = skip(text.find('{').unwrap_or_default() + 1);
    while bytes[at] != b'}' {
        let start = at;
        at = string_end(at);
        let quoted = &text[start..at];
        let name = serde_json::from_str(quoted).unwrap_or_else(|_| quoted.to_string());
        at = skip(at);
        let from = at;
        let mut depth = 0usize;
        while depth > 0 || !matches!(bytes[at], b',' | b'}') {
            match bytes[at] {
                b'"' => {
                    at = string_end(at);
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                _ => {}
            }
            at += 1;
        }
        let mut end = at;
        while blank(end - 1) {
            end -= 1;
        }
        found.push(Member {
            name,
            whole: start..end,
            value: from..end,
        });
        at = skip(at);
    }
    Ok(found)
}

/// The members of `text` among `names`, each with its value as it is written.
/// When a name comes twice, the last one counts, as it does for a reader.
pub(super) fn pick<'a>(text: &'a str, names: &[String]) -> Result<Vec<(String, &'a str)>, String> {
    let found = members(text)?;
    let last = |at: usize| {
        let mut later = found[at + 1..].iter();
        !later.any(|member| member.name == found[at].name)
    };
    let picked = names.iter().flat_map(|wanted| {
        let ours = (0..found.len()).filter(|at| names_member(wanted, &found[*at].name));
        ours.filter(|at| last(*at)).map(|at| &found[at])
    });
    Ok(picked
        .map(|member| (member.name.clone(), &text[member.value.clone()]))
        .collect())
}

/// A JSON object of its own for picked members.
pub(super) fn object_of(picked: &[(String, &str)]) -> String {
    let written: Vec<String> = picked
        .iter()
        .map(|(name, value)| format!("{}:{value}", quoted(name)))
        .collect();
    format!("{{{}}}", written.join(","))
}

/// `text` with the members `names` as `held` has them: replaced where they
/// are, added at the end, or taken out when `held` does not have them.
pub(super) fn put(text: &str, names: &[String], held: &str) -> Result<String, String> {
    let held = pick(held, names)?;
    let found = members(text)?;
    let (Some(first), Some(last)) = (found.first(), found.last()) else {
        let open = text.find('{').unwrap_or_default() + 1;
        let inside = object_of(&held);
        return Ok(format!(
            "{}{}{}",
            &text[..open],
            &inside[1..inside.len() - 1],
            &text[open..]
        ));
    };
    // What the file writes before its first member, and between two of them.
    let open = text.find('{').unwrap_or_default() + 1;
    let lead = &text[open..first.whole.start];
    let mut out = text[..open].to_string();
    let mut wrote = false;
    for (index, member) in found.iter().enumerate() {
        let ours = names
            .iter()
            .any(|wanted| names_member(wanted, &member.name));
        let value = held.iter().find(|(name, _)| *name == member.name);
        let again = found[index + 1..]
            .iter()
            .any(|later| later.name == member.name);
        if ours && (value.is_none() || again) {
            continue;
        }
        match index.checked_sub(1).filter(|_| wrote) {
            Some(before) => out.push_str(&text[found[before].whole.end..member.whole.start]),
            None => out.push_str(lead),
        }
        wrote = true;
        match value {
            Some((_, value)) => {
                out.push_str(&text[member.whole.start..member.value.start]);
                out.push_str(value);
            }
            None => out.push_str(&text[member.whole.clone()]),
        }
    }
    for (name, value) in &held {
        if found.iter().any(|member| member.name == *name) {
            continue;
        }
        if wrote {
            out.push(',');
        }
        wrote = true;
        // `"name": value` or `"name":value`, as the first member is written.
        let spaced = text[..first.value.start].ends_with(' ');
        let colon = if spaced { ": " } else { ":" };
        out.push_str(&format!("{lead}{}{colon}{value}", quoted(name)));
    }
    out.push_str(&text[last.whole.end..]);
    Ok(out)
}

fn quoted(name: &str) -> String {
    serde_json::Value::from(name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    const FILE: &str = "{\n  \"locale\": \"fr\",\n  \"oauth:v2\": {\"a\": [1, \"}\\\"\"]},\n  \"big\": 12345678901234567890.10,\n  \"last.id\": \"one\",\n  \"nested\": { \"oauth:v2\": \"not this one\" }\n}\n";

    #[test]
    fn a_member_is_taken_by_its_whole_name_as_it_is_written() {
        let picked = pick(FILE, &names(&["last.id", "oauth:v2", "absent"])).unwrap();
        assert_eq!(
            object_of(&picked),
            r#"{"last.id":"one","oauth:v2":{"a": [1, "}\""]}}"#
        );
    }

    #[test]
    fn putting_members_back_leaves_every_other_byte() {
        let chosen = names(&["oauth:v2", "last.id"]);
        let held = r#"{"last.id":"two","oauth:v2":null}"#;
        let expected = FILE
            .replace(r#"{"a": [1, "}\""]}"#, "null")
            .replace("\"one\"", "\"two\"");
        let put_back = put(FILE, &chosen, held).unwrap();
        assert_eq!(put_back, expected);
        let own = object_of(&pick(FILE, &chosen).unwrap());
        assert_eq!(put(&put_back, &chosen, &own).unwrap(), FILE);
    }

    #[test]
    fn a_member_the_snapshot_lacks_goes_and_one_the_file_lacks_comes_last() {
        let chosen = names(&["locale", "nested", "new\"one"]);
        assert_eq!(
            put(
                "{\n  \"locale\": 1,\n  \"kept\": 2,\n  \"nested\": 3\n}",
                &chosen,
                "{}"
            )
            .unwrap(),
            "{\n  \"kept\": 2\n}"
        );
        assert_eq!(
            put("{\n  \"kept\": 2\n}", &chosen, r#"{"new\"one":[3]}"#).unwrap(),
            "{\n  \"kept\": 2,\n  \"new\\\"one\": [3]\n}"
        );
        assert_eq!(put("{\"locale\":1}", &chosen, "{}").unwrap(), "{}");
        assert_eq!(
            put("{\"locale\":1}", &chosen, r#"{"nested":2}"#).unwrap(),
            r#"{"nested":2}"#
        );
        assert_eq!(
            put(EMPTY, &chosen, r#"{"locale":1,"nested":2}"#).unwrap(),
            r#"{"locale":1,"nested":2}"#
        );
    }

    #[test]
    fn a_name_ending_with_a_star_is_every_member_that_starts_so() {
        let chosen = names(&["oauth:*"]);
        let file = r#"{"oauth:v1":1,"locale":"fr","oauth:v2":2,"my oauth:v3":3}"#;
        let picked = pick(file, &chosen).unwrap();
        assert_eq!(object_of(&picked), r#"{"oauth:v1":1,"oauth:v2":2}"#);
        assert_eq!(
            put(file, &chosen, r#"{"oauth:v2":20,"oauth:v9":90}"#).unwrap(),
            r#"{"locale":"fr","oauth:v2":20,"my oauth:v3":3,"oauth:v9":90}"#
        );
    }

    #[test]
    fn a_member_written_twice_is_left_once_with_the_right_value() {
        let twice = r#"{"id":1,"kept":0,"id":2}"#;
        let chosen = names(&["id"]);
        assert_eq!(object_of(&pick(twice, &chosen).unwrap()), r#"{"id":2}"#);
        assert_eq!(
            put(twice, &chosen, r#"{"id":3}"#).unwrap(),
            r#"{"kept":0,"id":3}"#
        );
        assert_eq!(put(twice, &chosen, "{}").unwrap(), r#"{"kept":0}"#);
    }

    #[test]
    fn a_text_that_is_not_a_json_object_is_refused() {
        for text in ["", "{\"a\": 1", "{\"a\": 1} x", "[1]", "\"{}\"", "{a: 1}"] {
            assert!(put(text, &names(&["a"]), "{}").is_err(), "{text}");
        }
        let marked = "\u{feff}{\"a\":1,\"b\":2}";
        assert_eq!(
            put(marked, &names(&["a"]), "{}").unwrap(),
            "\u{feff}{\"b\":2}"
        );
    }
}
