mod common;

use common::{fixture, json_limits};
use std::fs;
use syspm_core::{JsonLimits, JsonObject, JsonValue, ReadError, parse_json};

/// Parses `text` with the default limits.
fn parse(text: &str) -> Result<JsonValue, ReadError> {
    parse_json(text.as_bytes(), JsonLimits::default())
}

/// Parses `bytes` with the default limits, except at most `max_bytes` bytes.
fn parse_with_max_bytes(bytes: &[u8], max_bytes: usize) -> Result<JsonValue, ReadError> {
    let limits = JsonLimits {
        max_bytes,
        ..JsonLimits::default()
    };
    parse_json(bytes, limits)
}

/// Parses `bytes` with the default limits, except at most `max_depth` levels of nesting.
fn parse_with_max_depth(bytes: &[u8], max_depth: usize) -> Result<JsonValue, ReadError> {
    let limits = JsonLimits {
        max_depth,
        ..JsonLimits::default()
    };
    parse_json(bytes, limits)
}

#[test]
fn reads_literals_with_surrounding_whitespace() {
    // JSON whitespace is space, tab, LF and CR (RFC 8259 section 2).
    for (text, expected) in [
        ("true", JsonValue::Bool(true)),
        ("false", JsonValue::Bool(false)),
        ("null", JsonValue::Null),
        (" \t\r\nnull\n\t", JsonValue::Null),
    ] {
        assert_eq!(parse(text), Ok(expected), "{text:?}");
    }
}

#[test]
fn rejects_text_that_is_not_one_literal() {
    // U+00A0 is a space in Unicode, but not JSON whitespace.
    for text in [
        "",
        " \t\r\n",
        "nul",
        "false false",
        "falsefalse",
        "\u{00A0}true",
    ] {
        assert_eq!(parse(text), Err(ReadError::InvalidJson), "{text:?}");
    }
}

#[test]
fn allows_exactly_max_bytes() {
    // `null` is exactly 4 bytes.
    for (text, expected) in [
        ("null", Ok(JsonValue::Null)),
        (" null", Err(ReadError::MaxJsonBytes)),
    ] {
        assert_eq!(
            parse_with_max_bytes(text.as_bytes(), 4),
            expected,
            "{text:?}"
        );
    }
}

#[test]
fn checks_size_before_the_byte_order_mark() {
    // Size is the first reading step (docs/specs/shared-formats.md section 8). The byte order
    // mark makes the text 7 bytes long.
    assert_eq!(
        parse_with_max_bytes("\u{FEFF}null".as_bytes(), 4),
        Err(ReadError::MaxJsonBytes)
    );
}

#[test]
fn rejects_a_byte_order_mark() {
    assert_eq!(parse("\u{FEFF}null"), Err(ReadError::ByteOrderMark));
}

#[test]
fn rejects_invalid_utf8() {
    // A `&str` is always valid UTF-8, so the invalid byte needs a byte string.
    assert_eq!(
        parse_json(b"\xFFnull", JsonLimits::default()),
        Err(ReadError::InvalidUtf8)
    );
}

#[test]
fn checks_the_byte_order_mark_before_utf8() {
    // A byte order mark followed by the invalid byte `FF` (docs/specs/shared-formats.md
    // section 8).
    assert_eq!(
        parse_json(b"\xEF\xBB\xBF\xFF", JsonLimits::default()),
        Err(ReadError::ByteOrderMark)
    );
}

#[test]
fn default_limits_match_the_specification() {
    // The safety vectors record the provisional defaults of docs/specs/safety.md section 6.
    let text = fs::read_to_string(fixture("safety/cases.json")).unwrap();
    let cases: serde_json::Value = serde_json::from_str(&text).unwrap();
    let defaults = &cases["defaultLimits"];

    let limits = JsonLimits::default();
    assert_eq!(
        defaults["maxJsonBytes"].as_u64(),
        Some(u64::try_from(limits.max_bytes).unwrap())
    );
    assert_eq!(
        defaults["maxJsonDepth"].as_u64(),
        Some(u64::try_from(limits.max_depth).unwrap())
    );
}

#[test]
fn meets_the_safety_json_vectors() {
    // The `json` group of the safety vectors, read with the small `testLimits` of that file. An
    // expected result is "ok" or an error code.
    let text = fs::read_to_string(fixture("safety/cases.json")).unwrap();
    let cases: serde_json::Value = serde_json::from_str(&text).unwrap();
    let limits = json_limits(&cases["testLimits"]);
    for case in cases["json"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let text = case["text"].as_str().unwrap();
        let outcome = match parse_json(text.as_bytes(), limits) {
            Ok(_) => "ok",
            Err(error) => error.code(),
        };
        assert_eq!(outcome, case["expected"].as_str().unwrap(), "{name}");
    }
}

#[test]
fn reads_strings_without_escapes() {
    // `é` takes two bytes in UTF-8. U+FEFF is a byte order mark only at the start of the text;
    // inside a string it is an ordinary character. Brackets inside a string are text.
    for (text, expected) in [
        (r#""""#, ""),
        (r#""abc""#, "abc"),
        (r#""é""#, "é"),
        ("\"\u{FEFF}\"", "\u{FEFF}"),
        (r#""[[{{""#, "[[{{"),
    ] {
        assert_eq!(
            parse(text),
            Ok(JsonValue::String(expected.to_string())),
            "{text:?}"
        );
    }
}

#[test]
fn rejects_raw_control_characters_and_unterminated_strings() {
    // A control character (U+0000 to U+001F) must be escaped inside a string. Backslashes are
    // left for the escape tests.
    for text in [
        "\"a\tb\"",
        "\"\u{0000}\"",
        "\"\u{001F}\"",
        r#""abc"#,
        r#"""#,
    ] {
        assert_eq!(parse(text), Err(ReadError::InvalidJson), "{text:?}");
    }
}

#[test]
fn reads_arrays() {
    // Items keep their order. Whitespace is allowed around every item and bracket.
    for (text, expected) in [
        ("[]", JsonValue::Array(Vec::new())),
        ("[ ]", JsonValue::Array(Vec::new())),
        (
            r#"[true, null, "a"]"#,
            JsonValue::Array(vec![
                JsonValue::Bool(true),
                JsonValue::Null,
                JsonValue::String("a".to_string()),
            ]),
        ),
        (
            "[[], [[]]]",
            JsonValue::Array(vec![
                JsonValue::Array(Vec::new()),
                JsonValue::Array(vec![JsonValue::Array(Vec::new())]),
            ]),
        ),
        (
            r#" [ "a" , "b" ] "#,
            JsonValue::Array(vec![
                JsonValue::String("a".to_string()),
                JsonValue::String("b".to_string()),
            ]),
        ),
    ] {
        assert_eq!(parse(text), Ok(expected), "{text:?}");
    }
}

#[test]
fn rejects_malformed_arrays() {
    // No trailing comma, no empty item, a comma between items, and a closing bracket.
    for text in [
        "[true,]",
        "[,]",
        "[true null]",
        r#"["a""#,
        "[",
        "]",
        "[true]]",
    ] {
        assert_eq!(parse(text), Err(ReadError::InvalidJson), "{text:?}");
    }
}

#[test]
fn reads_objects() {
    // A `JsonObject` compares by name, whatever the order of the members in the text.
    for (text, expected) in [
        ("{}", JsonObject::new()),
        ("{ }", JsonObject::new()),
        (
            r#"{"a": "x"}"#,
            JsonObject::from([("a".to_string(), JsonValue::String("x".to_string()))]),
        ),
        (
            r#"{"b": true, "a": null}"#,
            JsonObject::from([
                ("a".to_string(), JsonValue::Null),
                ("b".to_string(), JsonValue::Bool(true)),
            ]),
        ),
        (
            r#"{ "a" : { "b" : [ ] } }"#,
            JsonObject::from([(
                "a".to_string(),
                JsonValue::Object(JsonObject::from([(
                    "b".to_string(),
                    JsonValue::Array(Vec::new()),
                )])),
            )]),
        ),
    ] {
        assert_eq!(parse(text), Ok(JsonValue::Object(expected)), "{text:?}");
    }
}

#[test]
fn rejects_malformed_objects() {
    // A name must be a string, so a number there is a syntax fault, not `number-not-allowed`
    // (docs/specs/shared-formats.md section 8).
    for text in [
        r#"{"a": "x",}"#,
        r#"{"a" "x"}"#,
        r#"{"a":}"#,
        r#"{"a": "x" "b": "y"}"#,
        r#"{"a": "x""#,
        "{",
        r#"{true: "x"}"#,
        r#"{1: "x"}"#,
    ] {
        assert_eq!(parse(text), Err(ReadError::InvalidJson), "{text:?}");
    }
}

#[test]
fn limits_depth_at_the_bracket_that_opens_the_level() {
    // Each object or array is one level, and the limit here is 4. Excess depth is found at the
    // bracket that opens the fifth level, so it comes before the `1`, which the parser would
    // refuse as a number (docs/specs/shared-formats.md section 8). A fault inside the fourth level
    // is an ordinary syntax fault. Depth goes back down between siblings.
    for (text, expected) in [
        (
            "[[[[]]]]",
            Ok(JsonValue::Array(vec![JsonValue::Array(vec![
                JsonValue::Array(vec![JsonValue::Array(vec![])]),
            ])])),
        ),
        (
            r#"{"a": {"b": {"c": {}}}}"#,
            Ok(JsonValue::Object(JsonObject::from([(
                "a".to_string(),
                JsonValue::Object(JsonObject::from([(
                    "b".to_string(),
                    JsonValue::Object(JsonObject::from([(
                        "c".to_string(),
                        JsonValue::Object(JsonObject::new()),
                    )])),
                )])),
            )]))),
        ),
        ("[[[[[]]]]]", Err(ReadError::MaxJsonDepth)),
        (r#"[{"a": [{}]}, [[[[]]]]]"#, Err(ReadError::MaxJsonDepth)),
        ("[[[[[1]]]]]", Err(ReadError::MaxJsonDepth)),
        ("[[[[ tru ]]]]", Err(ReadError::InvalidJson)),
        (
            "[[[[]]], [[[]]]]",
            Ok(JsonValue::Array(vec![
                JsonValue::Array(vec![JsonValue::Array(vec![JsonValue::Array(vec![])])]),
                JsonValue::Array(vec![JsonValue::Array(vec![JsonValue::Array(vec![])])]),
            ])),
        ),
    ] {
        assert_eq!(
            parse_with_max_depth(text.as_bytes(), 4),
            expected,
            "{text:?}"
        );
    }
}

#[test]
fn rejects_numbers() {
    // A number starts at its first character, a `-` or a digit, so the value need not be a valid
    // number (docs/specs/shared-formats.md section 8).
    for text in [
        "1",
        "0",
        "-1",
        "1.5",
        "1e3",
        "-x",
        "01",
        "-",
        "[true, 1]",
        r#"{"n": 1}"#,
        r#"[[["1", 1.0]]]"#,
    ] {
        assert_eq!(parse(text), Err(ReadError::NumberNotAllowed), "{text:?}");
    }
}

#[test]
fn rejects_text_that_only_looks_like_a_number() {
    // A JSON number never starts with `+` or `.`, and NaN and Infinity are not JSON.
    for text in ["+1", ".5", "NaN", "Infinity", "[NaN]"] {
        assert_eq!(parse(text), Err(ReadError::InvalidJson), "{text:?}");
    }
}

#[test]
fn rejects_repeated_names() {
    // Names are compared after unescaping: `\u0078` is `x`.
    for text in [
        r#"{"a": "x", "a": "y"}"#,
        r#"{"a": "x", "a": "x"}"#,
        r#"{"o": [{"x": "1", "x": "2"}]}"#,
        r#"{"x": "1", "\u0078": "2"}"#,
    ] {
        assert_eq!(parse(text), Err(ReadError::DuplicateName), "{text:?}");
    }
}

#[test]
fn allows_the_same_name_in_different_objects() {
    // A name is repeated only within one object, not in a sibling or an enclosing one.
    let a_null = || JsonObject::from([("a".to_string(), JsonValue::Null)]);
    for (text, expected) in [
        (
            r#"[{"a": null}, {"a": null}]"#,
            JsonValue::Array(vec![
                JsonValue::Object(a_null()),
                JsonValue::Object(a_null()),
            ]),
        ),
        (
            r#"{"a": {"a": null}}"#,
            JsonValue::Object(JsonObject::from([(
                "a".to_string(),
                JsonValue::Object(a_null()),
            )])),
        ),
    ] {
        assert_eq!(parse(text), Ok(expected), "{text:?}");
    }
}

#[test]
fn reports_the_first_fault_in_the_text() {
    // The fault that starts first in the text is reported (docs/specs/shared-formats.md
    // section 8). A repeated name is a fault at the name, before its `:` and its value. A lone
    // surrogate is a fault at its escape, and a noncharacter at the character.
    for (text, expected) in [
        (r#"{"n": 1, "n": "x"}"#, ReadError::NumberNotAllowed),
        (r#"{"a": "x", "a": 1}"#, ReadError::DuplicateName),
        (r#"{"a": "x", "a" "y"}"#, ReadError::DuplicateName),
        (r#"{"a": tru, "n": 1}"#, ReadError::InvalidJson),
        (r#"{"s": "\ud800", "n": 1}"#, ReadError::LoneSurrogate),
        (r#"{"n": 1, "s": "\uffff"}"#, ReadError::NumberNotAllowed),
        (r#"{"s": "\uffff"} x"#, ReadError::Noncharacter),
        // Each raw character is checked as it is read, so the noncharacter comes before the tab.
        ("\"\u{FFFF}\t\"", ReadError::Noncharacter),
        // A lone surrogate is a fault at its escape, before the raw U+0001 after it is judged.
        ("\"\\ud800\u{1}\"", ReadError::LoneSurrogate),
    ] {
        assert_eq!(parse(text), Err(expected), "{text:?}");
    }

    // The number comes before the bracket that opens the fifth level.
    assert_eq!(
        parse_with_max_depth(r#"{"n": 1, "a": [[[[]]]]}"#.as_bytes(), 4),
        Err(ReadError::NumberNotAllowed)
    );
}

// In the cases below, a JSON escape is written as it appears in the text, in a raw string:
// r#""￿""# is the six characters `￿` inside quotes. A raw character is written with a
// Rust escape in an ordinary string: "\"\u{FFFF}\"" is U+FFFF itself inside quotes.

#[test]
fn reads_escapes() {
    // An escaped control character is allowed; only a raw one is refused. A surrogate pair is
    // one character. Raw text and escapes can be mixed in one string.
    for (text, expected) in [
        (r#""\"""#, "\""),
        (r#""\\""#, "\\"),
        (r#""\/""#, "/"),
        (r#""\b""#, "\u{8}"),
        (r#""\f""#, "\u{C}"),
        (r#""\n""#, "\n"),
        (r#""\r""#, "\r"),
        (r#""\t""#, "\t"),
        (r#""\u0041""#, "A"),
        (r#""\u00e9""#, "é"),
        (r#""\u00E9""#, "é"),
        (r#""\ud83d\ude00""#, "\u{1F600}"),
        (r#""\u0001""#, "\u{1}"),
        (r#""\u0000""#, "\0"),
        (r#""a\nb\u0063""#, "a\nbc"),
        (r#""é\né""#, "é\né"),
    ] {
        assert_eq!(
            parse(text),
            Ok(JsonValue::String(expected.to_string())),
            "{text:?}"
        );
    }
}

#[test]
fn rejects_invalid_escapes() {
    // Only the escapes of RFC 8259 section 7 are allowed, and `\u` takes exactly four hex
    // digits. `u32::from_str_radix` would accept the `+` in `\u+123`.
    for text in [
        r#""\x""#,
        r#""\a""#,
        r#""\U0041""#,
        r#""\u12""#,
        r#""\u12G4""#,
        r#""\u+123""#,
        r#""\"#,
    ] {
        assert_eq!(parse(text), Err(ReadError::InvalidJson), "{text:?}");
    }
}

#[test]
fn rejects_lone_surrogates() {
    // A high surrogate must be followed at once by a low one. The fault is at the high
    // surrogate's escape, so `\ud800\uZZZZ` is a lone surrogate before it is a bad escape. Names
    // are checked as well as values.
    for text in [
        r#""\ud800""#,
        r#""\udc00""#,
        r#""\ud800\ud800""#,
        r#""\udfff\ud800""#,
        r#""\ud800x""#,
        r#""\ud800\u0041""#,
        r#""\ud800\uZZZZ""#,
        r#"{"\ud800": "x"}"#,
    ] {
        assert_eq!(parse(text), Err(ReadError::LoneSurrogate), "{text:?}");
    }
}

#[test]
fn rejects_noncharacters() {
    // U+FDD0 to U+FDEF, and the last two code points of each plane, whether escaped, made by a
    // surrogate pair (U+1FFFF, U+10FFFF) or written raw, in names as well as values.
    for text in [
        r#""\ufdd0""#,
        r#""\ufdef""#,
        r#""\ufffe""#,
        r#""\uffff""#,
        r#""\ud83f\udfff""#,
        r#""\udbff\udfff""#,
        "\"\u{FDD0}\"",
        "\"\u{FFFF}\"",
        "\"\u{10FFFF}\"",
        r#"{"\ufdd0": "x"}"#,
    ] {
        assert_eq!(parse(text), Err(ReadError::Noncharacter), "{text:?}");
    }
}

#[test]
fn allows_characters_next_to_noncharacters() {
    // The code points on either side of each range of noncharacters are ordinary characters.
    for (text, expected) in [
        (r#""\ufdcf""#, "\u{FDCF}"),
        (r#""\ufdf0""#, "\u{FDF0}"),
        (r#""\ufffd""#, "\u{FFFD}"),
        (r#""\ud83f\udffd""#, "\u{1FFFD}"),
        ("\"\u{FDCF}\"", "\u{FDCF}"),
        ("\"\u{FDF0}\"", "\u{FDF0}"),
        ("\"\u{FFFD}\"", "\u{FFFD}"),
        ("\"\u{1FFFD}\"", "\u{1FFFD}"),
    ] {
        assert_eq!(
            parse(text),
            Ok(JsonValue::String(expected.to_string())),
            "{text:?}"
        );
    }
}

#[test]
fn as_str_gives_the_text_of_a_string_only() {
    assert_eq!(parse(r#""a\u0062""#).unwrap().as_str(), Some("ab"));
    assert_eq!(parse(r#""""#).unwrap().as_str(), Some(""));
    for text in ["null", "true", "[]", "{}"] {
        assert_eq!(parse(text).unwrap().as_str(), None, "{text}");
    }
}
