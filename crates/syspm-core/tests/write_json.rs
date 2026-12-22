//! Tests the fixed writing of docs/specs/shared-formats.md section 7 against the `serialization`
//! vectors in tests/fixtures/shared-formats/cases.json, and against the lock files in
//! tests/fixtures/lock/, which are all in the fixed text.

mod common;

use common::{fixture, shared_format_vectors};
use std::fs;
use std::path::Path;
use syspm_core::{JsonLimits, JsonObject, JsonValue, parse_json, write_json};

/// Turns a vector's value into a [`JsonValue`]. A number is refused with the code the
/// specification gives it, because `JsonValue` has no way to hold one.
fn json_value(value: &serde_json::Value) -> Result<JsonValue, &'static str> {
    Ok(match value {
        serde_json::Value::Null => JsonValue::Null,
        serde_json::Value::Bool(b) => JsonValue::Bool(*b),
        serde_json::Value::String(s) => JsonValue::String(s.clone()),
        serde_json::Value::Number(_) => return Err("number-not-allowed"),
        serde_json::Value::Array(items) => {
            JsonValue::Array(items.iter().map(json_value).collect::<Result<_, _>>()?)
        }
        serde_json::Value::Object(members) => JsonValue::Object(
            members
                .iter()
                .map(|(key, value)| Ok::<_, &'static str>((key.clone(), json_value(value)?)))
                .collect::<Result<JsonObject, _>>()?,
        ),
    })
}

/// Parses `text` with the default limits and writes it again.
fn rewrite(text: &str) -> String {
    let value = parse_json(text.as_bytes(), JsonLimits::default()).unwrap();
    write_json(&value)
}

/// A string value.
fn string(text: &str) -> JsonValue {
    JsonValue::String(text.to_string())
}

/// An object with these members.
fn object(members: &[(&str, JsonValue)]) -> JsonValue {
    JsonValue::Object(
        members
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect(),
    )
}

/// Checks that every `.json` file in `dir` is already in the fixed text, and returns how many
/// there are.
fn assert_files_are_fixed_text(dir: &Path) -> usize {
    let mut count = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            let text = fs::read_to_string(&path).unwrap();
            assert_eq!(rewrite(&text), text, "{}", path.display());
            count += 1;
        }
    }
    count
}

#[test]
fn meets_the_serialization_vectors() {
    let vectors = shared_format_vectors();
    let cases = vectors["serialization"].as_array().unwrap();
    assert_eq!(cases.len(), 5, "the serialization vectors changed");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let converted = json_value(&case["value"]);
        if let Some(error) = case["error"].as_str() {
            assert_eq!(converted, Err(error), "{name}");
        } else {
            let value = converted.unwrap_or_else(|code| panic!("{name}: {code}"));
            assert_eq!(
                write_json(&value),
                case["expected"].as_str().unwrap(),
                "{name}"
            );
        }
    }
}

#[test]
fn reading_the_fixed_text_and_writing_it_gives_the_same_text() {
    // Writing depends only on the value, so the vectors' expected text survives a round trip.
    let vectors = shared_format_vectors();
    for case in vectors["serialization"].as_array().unwrap() {
        if let Some(expected) = case["expected"].as_str() {
            assert_eq!(rewrite(expected), expected, "{}", case["name"]);
        }
    }
}

#[test]
fn rewrites_every_lock_vector_byte_for_byte() {
    // lock.md section 10: the valid locks and the freshness locks are all in the fixed text.
    assert_eq!(assert_files_are_fixed_text(&fixture("lock/valid")), 9);
    assert_eq!(
        assert_files_are_fixed_text(&fixture("lock/freshness-locks")),
        45
    );
}

#[test]
fn any_layout_is_written_in_the_fixed_layout() {
    // shared-formats.md section 3: reading accepts any layout. CRLF, tabs and no whitespace at all
    // give the same text.
    let expected = "{\n  \"a\": [\n    true,\n    null\n  ],\n  \"b\": {}\n}\n";
    for text in [
        r#"{"b":{},"a":[true,null]}"#,
        "{\r\n\t\"a\" : [ true , null ] ,\r\n\t\"b\" : { }\r\n}",
    ] {
        assert_eq!(rewrite(text), expected, "{text:?}");
    }
}

#[test]
fn keys_sort_by_utf16_code_units_at_every_level() {
    // U+1F600 is the surrogate pair D83D DE00, so it sorts before U+E000 by UTF-16 code units,
    // although UTF-8 bytes and code points put it after. `JsonObject` iterates in UTF-8 order, so
    // the writer must sort.
    let emoji = "\u{1F600}";
    let private = "\u{E000}";
    let inner = object(&[(private, string("2")), (emoji, string("1"))]);
    let value = object(&[(private, inner.clone()), (emoji, inner)]);
    let level = format!("\"{emoji}\": \"1\",\n    \"{private}\": \"2\"");
    let expected = format!(
        "{{\n  \"{emoji}\": {{\n    {level}\n  }},\n  \"{private}\": {{\n    {level}\n  }}\n}}\n"
    );
    assert_eq!(write_json(&value), expected);
}

#[test]
fn keys_are_escaped_like_strings() {
    let value = object(&[("a\"b\\c\nd", JsonValue::Null)]);
    assert_eq!(write_json(&value), "{\n  \"a\\\"b\\\\c\\nd\": null\n}\n");
}

#[test]
fn control_characters_without_a_short_form_use_lowercase_hex() {
    // RFC 8785 section 3.2.2.2: U+000B and U+001B have no short form, and the hex is lowercase.
    let value = string("\u{000B}\u{001B}\u{001F}");
    assert_eq!(write_json(&value), "\"\\u000b\\u001b\\u001f\"\n");
}

#[test]
fn delete_line_separators_and_non_ascii_are_literal() {
    // U+007F is not below U+0020, so it isn't escaped. Nor are U+2028, U+2029 or `/`.
    let text = "\u{007F}\u{2028}\u{2029}/é\u{1F600}";
    assert_eq!(write_json(&string(text)), format!("\"{text}\"\n"));
}

#[test]
fn arrays_keep_their_order() {
    // Array order belongs to each format (section 7), so the writer never sorts elements.
    let value = JsonValue::Array(vec![string("b"), string("a"), JsonValue::Bool(false)]);
    assert_eq!(write_json(&value), "[\n  \"b\",\n  \"a\",\n  false\n]\n");
}

#[test]
fn empty_containers_stay_on_one_line_when_nested() {
    let value = JsonValue::Array(vec![
        JsonValue::Array(Vec::new()),
        JsonValue::Object(JsonObject::new()),
    ]);
    assert_eq!(write_json(&value), "[\n  [],\n  {}\n]\n");
}

#[test]
fn a_top_level_value_need_not_be_an_object() {
    // The writer works for any value. Requiring an object is a format's rule (section 4).
    assert_eq!(write_json(&JsonValue::Null), "null\n");
    assert_eq!(write_json(&JsonValue::Bool(true)), "true\n");
    assert_eq!(write_json(&string("x")), "\"x\"\n");
    assert_eq!(write_json(&JsonValue::Array(Vec::new())), "[]\n");
}
