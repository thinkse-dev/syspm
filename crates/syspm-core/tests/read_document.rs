mod common;

use common::{document_bytes, json_limits, shared_format_vectors};
use syspm_core::{JsonLimits, JsonObject, JsonValue, ReadError, read_document};

/// The shared format identifiers (docs/specs/shared-formats.md section 4).
const KNOWN: &[&str] = &["project-sources-v1", "project-lock-v1", "provider-set-v1"];

/// Reads `text` as a document in any of the shared formats, with the default limits.
fn read(text: &str) -> Result<JsonObject, ReadError> {
    read_document(text.as_bytes(), KNOWN, JsonLimits::default())
}

#[test]
fn known_formats_match_the_vectors() {
    let vectors = shared_format_vectors();
    let known: Vec<&str> = vectors["known_formats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|format| format.as_str().unwrap())
        .collect();
    assert_eq!(known, KNOWN);
}

#[test]
fn meets_the_shared_format_document_vectors() {
    // Every document is read with the default limits unless it has its own. An expected result
    // is "ok" or an error code.
    let vectors = shared_format_vectors();
    let documents = vectors["documents"].as_array().unwrap();
    assert!(!documents.is_empty());
    for case in documents {
        let name = case["name"].as_str().unwrap();
        let limits = case
            .get("limits")
            .map_or_else(JsonLimits::default, json_limits);
        let outcome = match read_document(&document_bytes(&case["bytes"]), KNOWN, limits) {
            Ok(_) => "ok",
            Err(error) => error.code(),
        };
        assert_eq!(outcome, case["expected"].as_str().unwrap(), "{name}");
    }
}

#[test]
fn returns_the_object_with_its_format() {
    // The schema checks of each format need every member, `format` included.
    let expected = JsonObject::from([
        ("a".to_string(), JsonValue::String("x".to_string())),
        (
            "format".to_string(),
            JsonValue::String("project-lock-v1".to_string()),
        ),
    ]);
    assert_eq!(
        read(r#"{"format": "project-lock-v1", "a": "x"}"#),
        Ok(expected)
    );
}

#[test]
fn rejects_values_that_are_not_objects() {
    for text in [
        "[]",
        r#"["project-lock-v1"]"#,
        r#""project-lock-v1""#,
        "true",
        "null",
    ] {
        assert_eq!(read(text), Err(ReadError::NotAnObject), "{text:?}");
    }
}

#[test]
fn requires_a_string_format() {
    // A `format` that is not a string is missing (docs/specs/shared-formats.md section 4).
    for text in [
        "{}",
        r#"{"roots": []}"#,
        r#"{"format": true}"#,
        r#"{"format": null}"#,
        r#"{"format": []}"#,
        r#"{"format": {}}"#,
        r#"{"Format": "project-lock-v1"}"#,
    ] {
        assert_eq!(read(text), Err(ReadError::MissingFormat), "{text:?}");
    }
}

#[test]
fn rejects_formats_the_reader_does_not_know() {
    // Identifiers are compared exactly.
    for text in [
        r#"{"format": "project-lock-v2"}"#,
        r#"{"format": ""}"#,
        r#"{"format": "Project-Lock-V1"}"#,
        r#"{"format": " project-lock-v1"}"#,
    ] {
        assert_eq!(read(text), Err(ReadError::UnsupportedFormat), "{text:?}");
    }
}

#[test]
fn knows_only_the_formats_it_is_given() {
    // A reader for one format does not accept another shared format.
    let lock = br#"{"format": "project-lock-v1"}"#;
    assert_eq!(
        read_document(lock, &["project-sources-v1"], JsonLimits::default()),
        Err(ReadError::UnsupportedFormat)
    );
    assert_eq!(
        read_document(lock, &[], JsonLimits::default()),
        Err(ReadError::UnsupportedFormat)
    );
    assert!(read_document(lock, &["project-lock-v1"], JsonLimits::default()).is_ok());
}

#[test]
fn reports_reading_errors_before_the_format() {
    // The top level and the format are checked only on a text that parsed
    // (docs/specs/shared-formats.md section 8).
    for (text, expected) in [
        (
            r#"{"format": "project-lock-v9", "n": 1}"#,
            ReadError::NumberNotAllowed,
        ),
        ("[1]", ReadError::NumberNotAllowed),
        (r#"{"a": "1", "a": "2"}"#, ReadError::DuplicateName),
        (r#"["a""#, ReadError::InvalidJson),
    ] {
        assert_eq!(read(text), Err(expected), "{text:?}");
    }
}
