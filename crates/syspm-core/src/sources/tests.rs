//! Module tests for reading the sources file and provider-set descriptions, including private helpers.

use super::*;
use crate::{JsonLimits, JsonValue, ReadError, ValueError, check_commit, check_sha256, parse_json};

fn error(code: FormatCode, pointer: &str) -> FormatError {
    FormatError {
        code,
        pointer: pointer.to_string(),
    }
}

/// An invalid document's errors as `(code, pointer)` pairs, in its order.
fn pairs(document: &InvalidDocument) -> Vec<(&'static str, &str)> {
    document
        .errors()
        .iter()
        .map(|error| (error.code.code(), error.pointer.as_str()))
        .collect()
}

#[test]
fn pointers_are_built_from_keys_and_indexes() {
    let root = Pointer::root();
    assert_eq!(root.as_str(), "");
    assert_eq!(
        root.key("bindings").index(3).key("iri").as_str(),
        "/bindings/3/iri"
    );
    // Building a child leaves the parent as it was.
    let bindings = root.key("bindings");
    let _ = bindings.index(0);
    assert_eq!(bindings.as_str(), "/bindings");
}

#[test]
fn pointers_escape_tilde_and_slash() {
    // RFC 6901 section 3: `~` becomes `~0` and `/` becomes `~1`, with `~` first, so that a
    // key spelled `~1` is not read back as `/`.
    let root = Pointer::root();
    assert_eq!(root.key("a/b").as_str(), "/a~1b");
    assert_eq!(root.key("m~n").as_str(), "/m~0n");
    assert_eq!(root.key("~1").as_str(), "/~01");
    assert_eq!(root.key("").as_str(), "/");
}

#[test]
fn errors_are_sorted_by_pointer_then_code() {
    // docs/specs/shared-formats.md section 8: by the pointer's UTF-8 bytes, then by code. A
    // pointer sorts before the pointers below it, and `é` (0xC3 0xA9) after `z`. Codes at one
    // pointer are compared as text, not in the enum's order.
    let document = InvalidDocument::new(vec![
        error(FormatCode::UnknownProperty, "/providerSet/url"),
        error(FormatCode::MissingProperty, "/providerSet/path"),
        error(FormatCode::InvalidOrigin, "/b"),
        error(FormatCode::Value(ValueError::InvalidCommit), "/b"),
        error(FormatCode::DuplicateEntry, "/b"),
        error(FormatCode::UnknownProperty, "/\u{E9}"),
        error(FormatCode::MissingProperty, "/z"),
        error(FormatCode::InvalidValue, "/a/b"),
        error(FormatCode::InvalidValue, "/a"),
        error(FormatCode::Read(ReadError::InvalidJson), ""),
    ]);
    assert_eq!(
        pairs(&document),
        [
            ("invalid-json", ""),
            ("invalid-value", "/a"),
            ("invalid-value", "/a/b"),
            ("duplicate-entry", "/b"),
            ("invalid-commit", "/b"),
            ("invalid-origin", "/b"),
            ("missing-property", "/providerSet/path"),
            ("unknown-property", "/providerSet/url"),
            ("missing-property", "/z"),
            ("unknown-property", "/\u{E9}"),
        ]
    );
}

#[test]
fn an_invalid_document_names_every_error() {
    // The message is for a person: every code and pointer, whatever the layout.
    let document = InvalidDocument::new(vec![
        error(FormatCode::MissingProperty, "/providerSet/sha256"),
        error(FormatCode::UnknownProperty, "/lockfile"),
    ]);
    let message = document.to_string();
    for part in [
        "missing-property",
        "/providerSet/sha256",
        "unknown-property",
        "/lockfile",
    ] {
        assert!(message.contains(part), "{part:?} is not in {message:?}");
    }
    // The errors are the root cause; a file's error wraps the document as its source.
    assert!(std::error::Error::source(&document).is_none());
}

// ---- the checking helpers

/// A test document, read with the default limits.
fn json(text: &str) -> JsonValue {
    parse_json(text.as_bytes(), JsonLimits::default()).expect("test JSON is valid")
}

/// Errors as `(code, pointer)` pairs, sorted as an [`InvalidDocument`] sorts them, so a test
/// does not depend on the order a helper reports in.
fn found(errors: &[FormatError]) -> Vec<(&'static str, &str)> {
    let mut found: Vec<_> = errors
        .iter()
        .map(|error| (error.code.code(), error.pointer.as_str()))
        .collect();
    found.sort_by(|a, b| (a.1, a.0).cmp(&(b.1, b.0)));
    found
}

/// The pointer most tests check at: `/x`.
fn at() -> Pointer {
    Pointer::root().key("x")
}

#[test]
fn an_error_is_built_at_a_pointer() {
    let error = FormatError::at(FormatCode::MissingProperty, &at().key("a/b"));
    assert_eq!(error, self::error(FormatCode::MissingProperty, "/x/a~1b"));
}

#[test]
fn object_refuses_another_type() {
    for text in ["[]", "\"a\"", "null", "true"] {
        let value = json(text);
        let mut errors = Vec::new();
        assert_eq!(
            object(&value, &["a"], &[], &at(), &mut errors),
            None,
            "{text}"
        );
        assert_eq!(found(&errors), [("invalid-type", "/x")], "{text}");
    }
}

#[test]
fn object_reports_unknown_and_missing_properties_together() {
    // Each at the property's own pointer, escaped; a missing property makes it unusable.
    let value = json(r#"{"a": "", "c": "", "d/e": ""}"#);
    let mut errors = Vec::new();
    assert_eq!(object(&value, &["a", "b"], &[], &at(), &mut errors), None);
    assert_eq!(
        found(&errors),
        [
            ("missing-property", "/x/b"),
            ("unknown-property", "/x/c"),
            ("unknown-property", "/x/d~1e"),
        ]
    );
}

#[test]
fn object_with_only_unknown_properties_can_still_be_checked() {
    // The unknown property is reported, and checking goes on below the object.
    let value = json(r#"{"a": "", "c": ""}"#);
    let mut errors = Vec::new();
    let checked = object(&value, &["a"], &[], &at(), &mut errors);
    assert!(checked.is_some_and(|members| members.contains_key("a")));
    assert_eq!(found(&errors), [("unknown-property", "/x/c")]);
}

#[test]
fn object_accepts_optional_properties_given_or_not() {
    for text in [r#"{"a": ""}"#, r#"{"a": "", "o": ""}"#] {
        let value = json(text);
        let mut errors = Vec::new();
        assert!(
            object(&value, &["a"], &["o"], &at(), &mut errors).is_some(),
            "{text}"
        );
        assert!(errors.is_empty(), "{text}: {errors:?}");
    }
}

#[test]
fn string_refuses_another_type_but_not_the_empty_string() {
    let mut errors = Vec::new();
    assert_eq!(string(&json("true"), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);

    let mut errors = Vec::new();
    assert_eq!(string(&json(r#""""#), &at(), &mut errors), Some(""));
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn non_empty_refuses_the_empty_string() {
    let mut errors = Vec::new();
    assert_eq!(non_empty(&json(r#""""#), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-value", "/x")]);

    let mut errors = Vec::new();
    assert_eq!(
        non_empty(&json(r#""abc""#), &at(), &mut errors),
        Some("abc")
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn non_empty_reports_only_the_type_of_a_non_string() {
    let mut errors = Vec::new();
    assert_eq!(non_empty(&json("null"), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn path_reports_the_value_rule_it_breaks() {
    // The value code keeps its own spelling (docs/specs/shared-formats.md section 6).
    let mut errors = Vec::new();
    assert_eq!(path(&json(r#""/abs""#), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("absolute-path", "/x")]);

    let mut errors = Vec::new();
    assert_eq!(path(&json(r#""""#), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("empty-path", "/x")]);
}

#[test]
fn path_reports_only_the_type_of_a_non_string() {
    let mut errors = Vec::new();
    assert_eq!(path(&json("[]"), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn path_accepts_a_valid_path() {
    let mut errors = Vec::new();
    assert_eq!(
        path(&json(r#""models/a.sysml""#), &at(), &mut errors),
        Some("models/a.sysml")
    );
    assert!(errors.is_empty(), "{errors:?}");
}

/// An array item for the `array` tests: a string is keyed by its text and is valid unless it
/// is empty, so `""` stands for an entry that has a key but is otherwise invalid. Anything
/// else is `invalid-type`, with no key.
fn item<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<&'a str>, Option<&'a str>) {
    let key = string(value, at, errors);
    (key, key.filter(|text| !text.is_empty()))
}

#[test]
fn array_refuses_another_type() {
    let mut errors = Vec::new();
    assert_eq!(array(&json("{}"), &at(), &mut errors, item), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn array_gives_every_item_in_order() {
    let mut errors = Vec::new();
    assert_eq!(
        array(&json(r#"["b", "a"]"#), &at(), &mut errors, item),
        Some(vec!["b", "a"])
    );
    assert!(errors.is_empty(), "{errors:?}");

    let mut errors = Vec::new();
    assert_eq!(array(&json("[]"), &at(), &mut errors, item), Some(vec![]));
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn array_reports_each_repeat_at_the_later_entry() {
    // The first "a" is not a duplicate; each later one is. A repeat only reports: the
    // document is already invalid by its error list.
    let mut errors = Vec::new();
    assert_eq!(
        array(&json(r#"["a", "a", "b", "a"]"#), &at(), &mut errors, item),
        Some(vec!["a", "a", "b", "a"])
    );
    assert_eq!(
        found(&errors),
        [("duplicate-entry", "/x/1"), ("duplicate-entry", "/x/3")]
    );
}

#[test]
fn array_compares_an_invalid_item_that_has_a_key() {
    // As for a binding with a bad origin but a readable `iri`.
    let mut errors = Vec::new();
    assert_eq!(array(&json(r#"["", ""]"#), &at(), &mut errors, item), None);
    assert_eq!(found(&errors), [("duplicate-entry", "/x/1")]);
}

#[test]
fn array_does_not_compare_an_item_without_a_key() {
    // Each item is checked at its own index.
    let mut errors = Vec::new();
    assert_eq!(
        array(&json(r#"[null, null, "a"]"#), &at(), &mut errors, item),
        None
    );
    assert_eq!(
        found(&errors),
        [("invalid-type", "/x/0"), ("invalid-type", "/x/1")]
    );
}

// ---- origins, the content digest and the selection

/// A valid SHA-256, of a file or a tree.
const SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A valid Git commit: a full SHA-1 object id.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn checked_applies_its_value_rule() {
    let mut errors = Vec::new();
    assert_eq!(
        checked(&json(r#""abc""#), &at(), &mut errors, check_sha256),
        None
    );
    assert_eq!(found(&errors), [("invalid-digest", "/x")]);

    let mut errors = Vec::new();
    assert_eq!(
        checked(&json(r#""0123abc""#), &at(), &mut errors, check_commit),
        None
    );
    assert_eq!(found(&errors), [("invalid-commit", "/x")]);

    let mut errors = Vec::new();
    assert_eq!(
        checked(
            &json(&format!(r#""{COMMIT}""#)),
            &at(),
            &mut errors,
            check_commit
        ),
        Some(COMMIT)
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn checked_reports_only_the_type_of_a_non_string() {
    let mut errors = Vec::new();
    assert_eq!(
        checked(&json("null"), &at(), &mut errors, check_sha256),
        None
    );
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn url_refuses_the_empty_string_before_its_value_rule() {
    let mut errors = Vec::new();
    assert_eq!(url(&json(r#""""#), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-value", "/x")]);
}

#[test]
fn url_reports_the_value_rule_it_breaks() {
    for (text, code) in [
        (r#""https://user@example.com/a.git""#, "credentials-in-url"),
        (r#""file:///srv/a.git""#, "local-url"),
    ] {
        let mut errors = Vec::new();
        assert_eq!(url(&json(text), &at(), &mut errors), None, "{text}");
        assert_eq!(found(&errors), [(code, "/x")], "{text}");
    }
}

#[test]
fn url_accepts_a_valid_url() {
    let mut errors = Vec::new();
    assert_eq!(
        url(&json(r#""https://example.com/a.git""#), &at(), &mut errors),
        Some("https://example.com/a.git")
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn origin_kind_refuses_another_type() {
    let mut errors = Vec::new();
    assert_eq!(origin_kind(&json("[]"), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn origin_kind_needs_exactly_one_known_property() {
    // Not `unknown-property` or `missing-property`: the origin as a whole is wrong (vector
    // `two-origins`).
    for text in ["{}", r#"{"svn": ""}"#, r#"{"path": ".", "git": {}}"#] {
        let mut errors = Vec::new();
        assert_eq!(origin_kind(&json(text), &at(), &mut errors), None, "{text}");
        assert_eq!(found(&errors), [("invalid-origin", "/x")], "{text}");
    }
}

#[test]
fn origin_kind_gives_the_kind_and_its_value() {
    // The value is not looked at here, whatever it is.
    for (text, kind) in [
        (r#"{"path": null}"#, OriginKind::Path),
        (r#"{"git": null}"#, OriginKind::Git),
        (r#"{"archive": null}"#, OriginKind::Archive),
    ] {
        let mut errors = Vec::new();
        assert_eq!(
            origin_kind(&json(text), &at(), &mut errors),
            Some((kind, &JsonValue::Null)),
            "{text}"
        );
        assert!(errors.is_empty(), "{text}: {errors:?}");
    }
}

#[test]
fn archive_refuses_another_type() {
    let mut errors = Vec::new();
    assert_eq!(archive(&json(r#""a.kpar""#), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn archive_is_at_a_path_or_a_url() {
    let mut errors = Vec::new();
    let value = json(&format!(r#"{{"path": "a.kpar", "sha256": "{SHA256}"}}"#));
    assert_eq!(
        archive(&value, &at(), &mut errors),
        Some(Archive {
            location: ArchiveLocation::Path("a.kpar".into()),
            sha256: SHA256.into(),
        })
    );
    assert!(errors.is_empty(), "{errors:?}");

    let mut errors = Vec::new();
    let value = json(&format!(
        r#"{{"url": "https://example.com/a.kpar", "sha256": "{SHA256}"}}"#
    ));
    assert_eq!(
        archive(&value, &at(), &mut errors),
        Some(Archive {
            location: ArchiveLocation::Url("https://example.com/a.kpar".into()),
            sha256: SHA256.into(),
        })
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn archive_needs_exactly_one_of_path_and_url() {
    // At the archive itself (vector `archive-path-and-url`).
    for text in [
        format!(
            r#"{{"path": "a.kpar", "url": "https://example.com/a.kpar", "sha256": "{SHA256}"}}"#
        ),
        format!(r#"{{"sha256": "{SHA256}"}}"#),
    ] {
        let mut errors = Vec::new();
        assert_eq!(archive(&json(&text), &at(), &mut errors), None, "{text}");
        assert_eq!(found(&errors), [("invalid-origin", "/x")], "{text}");
    }
}

#[test]
fn archive_checks_its_location_without_a_sha256() {
    // A missing `sha256` does not stop `path` being checked, unlike a missing property of a
    // plain object (vector `archive-without-sha256`).
    let mut errors = Vec::new();
    assert_eq!(
        archive(&json(r#"{"path": "/a.kpar"}"#), &at(), &mut errors),
        None
    );
    assert_eq!(
        found(&errors),
        [
            ("absolute-path", "/x/path"),
            ("missing-property", "/x/sha256")
        ]
    );
}

#[test]
fn archive_reports_its_values_and_unknown_properties() {
    // Vectors `archive-short-sha256` and `archive-file-url`.
    let mut errors = Vec::new();
    let value = json(r#"{"url": "file:///a.kpar", "sha256": "abc", "size": ""}"#);
    assert_eq!(archive(&value, &at(), &mut errors), None);
    assert_eq!(
        found(&errors),
        [
            ("invalid-digest", "/x/sha256"),
            ("unknown-property", "/x/size"),
            ("local-url", "/x/url"),
        ]
    );
}

#[test]
fn requested_origin_is_a_path_git_or_archive() {
    let git = |reference: &str| {
        format!(
            r#"{{"git": {{"url": "https://example.com/a.git", "subdirectory": ".", {reference}}}}}"#
        )
    };
    let request = |git_ref| {
        RequestedOrigin::Git(GitRequest {
            url: "https://example.com/a.git".into(),
            subdirectory: ".".into(),
            git_ref,
        })
    };
    let cases = [
        (
            r#"{"path": "models"}"#.to_owned(),
            OriginKind::Path,
            RequestedOrigin::Path("models".into()),
        ),
        (
            git(&format!(r#""commit": "{COMMIT}""#)),
            OriginKind::Git,
            request(GitRef::Commit(COMMIT.into())),
        ),
        (
            git(r#""tag": "v1.0.0""#),
            OriginKind::Git,
            request(GitRef::Tag("v1.0.0".into())),
        ),
        (
            git(r#""branch": "main""#),
            OriginKind::Git,
            request(GitRef::Branch("main".into())),
        ),
        (
            format!(r#"{{"archive": {{"path": "a.kpar", "sha256": "{SHA256}"}}}}"#),
            OriginKind::Archive,
            RequestedOrigin::Archive(Archive {
                location: ArchiveLocation::Path("a.kpar".into()),
                sha256: SHA256.into(),
            }),
        ),
    ];
    for (text, kind, origin) in cases {
        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json(&text), &at(), &mut errors),
            (Some(kind), Some(origin)),
            "{text}"
        );
        assert!(errors.is_empty(), "{text}: {errors:?}");
    }
}

#[test]
fn requested_origin_gives_its_kind_even_when_invalid() {
    // A binding needs the kind to check its own `kind` property.
    let mut errors = Vec::new();
    assert_eq!(
        requested_origin(&json(r#"{"path": "/models"}"#), &at(), &mut errors),
        (Some(OriginKind::Path), None)
    );
    assert_eq!(found(&errors), [("absolute-path", "/x/path")]);

    let mut errors = Vec::new();
    assert_eq!(
        requested_origin(
            &json(r#"{"git": "https://example.com/a.git"}"#),
            &at(),
            &mut errors
        ),
        (Some(OriginKind::Git), None)
    );
    assert_eq!(found(&errors), [("invalid-type", "/x/git")]);

    let mut errors = Vec::new();
    assert_eq!(
        requested_origin(&json(r#"{"archive": {}}"#), &at(), &mut errors),
        (Some(OriginKind::Archive), None)
    );
    assert_eq!(
        found(&errors),
        [
            ("invalid-origin", "/x/archive"),
            ("missing-property", "/x/archive/sha256"),
        ]
    );
}

#[test]
fn requested_origin_without_a_kind() {
    let mut errors = Vec::new();
    assert_eq!(
        requested_origin(&json("{}"), &at(), &mut errors),
        (None, None)
    );
    assert_eq!(found(&errors), [("invalid-origin", "/x")]);
}

#[test]
fn requested_git_names_exactly_one_reference() {
    // At the Git object (vectors `git-without-ref` and `git-tag-and-branch`). The values of
    // the references are not checked then.
    for reference in ["", r#", "tag": "", "branch": "main""#] {
        let text = format!(
            r#"{{"git": {{"url": "https://example.com/a.git", "subdirectory": "."{reference}}}}}"#
        );
        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json(&text), &at(), &mut errors),
            (Some(OriginKind::Git), None),
            "{text}"
        );
        assert_eq!(found(&errors), [("invalid-origin", "/x/git")], "{text}");
    }
}

#[test]
fn requested_git_checks_each_value() {
    // Vectors `git-short-commit`, `git-empty-tag`, `git-without-subdirectory` and
    // `git-credentials`, one at a time.
    for (git, error) in [
        (
            r#"{"url": "https://example.com/a.git", "subdirectory": ".", "commit": "0123abc"}"#,
            ("invalid-commit", "/x/git/commit"),
        ),
        (
            r#"{"url": "https://example.com/a.git", "subdirectory": ".", "tag": ""}"#,
            ("invalid-value", "/x/git/tag"),
        ),
        (
            r#"{"url": "https://example.com/a.git", "branch": "main"}"#,
            ("missing-property", "/x/git/subdirectory"),
        ),
        (
            r#"{"url": "https://user@example.com/a.git", "subdirectory": ".", "branch": "main"}"#,
            ("credentials-in-url", "/x/git/url"),
        ),
        (
            r#"{"url": "https://example.com/a.git", "subdirectory": "/", "branch": "main"}"#,
            ("absolute-path", "/x/git/subdirectory"),
        ),
    ] {
        let text = format!(r#"{{"git": {git}}}"#);
        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json(&text), &at(), &mut errors),
            (Some(OriginKind::Git), None),
            "{text}"
        );
        assert_eq!(found(&errors), [error], "{text}");
    }
}

#[test]
fn requested_git_reports_its_url_and_subdirectory_together() {
    let text = r#"{"git": {"url": "", "subdirectory": "a/../b", "tag": "v1"}}"#;
    let mut errors = Vec::new();
    assert_eq!(
        requested_origin(&json(text), &at(), &mut errors),
        (Some(OriginKind::Git), None)
    );
    assert_eq!(
        found(&errors),
        [
            ("invalid-segment", "/x/git/subdirectory"),
            ("invalid-value", "/x/git/url"),
        ]
    );
}

#[test]
fn resolved_origin_is_a_path_git_commit_or_archive() {
    let cases = [
        (
            r#"{"path": "models"}"#.to_owned(),
            ResolvedOrigin::Path("models".into()),
        ),
        (
            format!(
                r#"{{"git": {{"url": "https://example.com/a.git", "subdirectory": "lib", "commit": "{COMMIT}"}}}}"#
            ),
            ResolvedOrigin::Git(GitCommit {
                url: "https://example.com/a.git".into(),
                subdirectory: "lib".into(),
                commit: COMMIT.into(),
            }),
        ),
        (
            format!(
                r#"{{"archive": {{"url": "https://example.com/a.kpar", "sha256": "{SHA256}"}}}}"#
            ),
            ResolvedOrigin::Archive(Archive {
                location: ArchiveLocation::Url("https://example.com/a.kpar".into()),
                sha256: SHA256.into(),
            }),
        ),
    ];
    for (text, origin) in cases {
        let mut errors = Vec::new();
        assert_eq!(
            resolved_origin(&json(&text), &at(), &mut errors),
            Some(origin),
            "{text}"
        );
        assert!(errors.is_empty(), "{text}: {errors:?}");
    }
}

#[test]
fn resolved_git_needs_a_commit_and_no_other_reference() {
    // Vector `entry-git-tag`.
    let text = r#"{"git": {"url": "https://example.com/a.git", "subdirectory": ".", "tag": "v1"}}"#;
    let mut errors = Vec::new();
    assert_eq!(resolved_origin(&json(text), &at(), &mut errors), None);
    assert_eq!(
        found(&errors),
        [
            ("missing-property", "/x/git/commit"),
            ("unknown-property", "/x/git/tag"),
        ]
    );
}

#[test]
fn resolved_origin_reports_what_is_wrong() {
    for (text, error) in [
        (r#"{"path": "a", "git": {}}"#.to_owned(), ("invalid-origin", "/x")),
        (r#"{"path": "a\\b"}"#.to_owned(), ("backslash", "/x/path")),
        (
            r#"{"git": {"url": "https://example.com/a.git", "subdirectory": ".", "commit": "0123abc"}}"#
                .to_owned(),
            ("invalid-commit", "/x/git/commit"),
        ),
        (
            format!(r#"{{"archive": {{"url": "file:///a.kpar", "sha256": "{SHA256}"}}}}"#),
            ("local-url", "/x/archive/url"),
        ),
    ] {
        let mut errors = Vec::new();
        assert_eq!(
            resolved_origin(&json(&text), &at(), &mut errors),
            None,
            "{text}"
        );
        assert_eq!(found(&errors), [error], "{text}");
    }
}

/// A content digest with these four values, each JSON text.
fn digest(format: &str, policy: &str, algorithm: &str, value: &str) -> JsonValue {
    json(&format!(
        r#"{{"format": {format}, "policy": {policy}, "algorithm": {algorithm}, "value": {value}}}"#
    ))
}

#[test]
fn content_digest_holds_its_format_policy_and_sha256() {
    // `format` and `policy` are not checked here; a wrong one fails when the digest is
    // recomputed (included-tree.md H3).
    let mut errors = Vec::new();
    let value = digest(
        r#""any format""#,
        r#""any policy""#,
        r#""sha256""#,
        &format!(r#""{SHA256}""#),
    );
    assert_eq!(
        content_digest(&value, &at(), &mut errors),
        Some(ContentDigest {
            format: "any format".into(),
            policy: "any policy".into(),
            sha256: SHA256.into(),
        })
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn content_digest_reports_one_invalid_digest_at_the_digest() {
    // At the digest itself, not at `algorithm` or `value`, and once whichever is wrong
    // (vector `entry-sha1-digest`).
    let good = format!(r#""{SHA256}""#);
    for (algorithm, value) in [
        (r#""sha1""#, good.as_str()),
        (r#""SHA256""#, good.as_str()),
        (r#""sha256""#, r#""abc""#),
        (r#""sha1""#, r#""abc""#),
    ] {
        let mut errors = Vec::new();
        let digest = digest(r#""f""#, r#""p""#, algorithm, value);
        assert_eq!(
            content_digest(&digest, &at(), &mut errors),
            None,
            "{algorithm} {value}"
        );
        assert_eq!(
            found(&errors),
            [("invalid-digest", "/x")],
            "{algorithm} {value}"
        );
    }
}

#[test]
fn content_digest_reports_every_value_that_is_not_a_string() {
    // Every one is reported, not just the first, as everything else here does. The algorithm
    // and value are still checked when both are strings.
    let mut errors = Vec::new();
    let value = digest("null", "true", r#""sha1""#, &format!(r#""{SHA256}""#));
    assert_eq!(content_digest(&value, &at(), &mut errors), None);
    assert_eq!(
        found(&errors),
        [
            ("invalid-digest", "/x"),
            ("invalid-type", "/x/format"),
            ("invalid-type", "/x/policy"),
        ]
    );

    let mut errors = Vec::new();
    let value = digest(r#""f""#, r#""p""#, "null", "[]");
    assert_eq!(content_digest(&value, &at(), &mut errors), None);
    assert_eq!(
        found(&errors),
        [
            ("invalid-type", "/x/algorithm"),
            ("invalid-type", "/x/value")
        ]
    );
}

#[test]
fn content_digest_reports_its_properties() {
    // Vector `entry-without-digest` is the digest missing as a whole, which is the entry's.
    let mut errors = Vec::new();
    let value = json(r#"{"format": "f", "policy": "p", "algorithm": "sha256", "sha": ""}"#);
    assert_eq!(content_digest(&value, &at(), &mut errors), None);
    assert_eq!(
        found(&errors),
        [
            ("unknown-property", "/x/sha"),
            ("missing-property", "/x/value"),
        ]
    );

    let mut errors = Vec::new();
    assert_eq!(content_digest(&json("[]"), &at(), &mut errors), None);
    assert_eq!(found(&errors), [("invalid-type", "/x")]);
}

#[test]
fn selection_may_be_null() {
    let mut errors = Vec::new();
    assert_eq!(selection(&json("null"), &at(), &mut errors), Some(None));
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn selection_names_a_path_and_its_sha256() {
    let mut errors = Vec::new();
    let value = json(&format!(
        r#"{{"path": "providers/set.json", "sha256": "{SHA256}"}}"#
    ));
    assert_eq!(
        selection(&value, &at(), &mut errors),
        Some(Some(ProviderSetSelection {
            path: "providers/set.json".into(),
            sha256: SHA256.into(),
        }))
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn selection_reports_what_is_wrong() {
    // Vectors `provider-set-as-name`, `provider-set-without-sha256` and `provider-set-url`.
    for (text, expected) in [
        (r#""set-a""#.to_owned(), vec![("invalid-type", "/x")]),
        (
            r#"{"path": "set.json"}"#.to_owned(),
            vec![("missing-property", "/x/sha256")],
        ),
        (
            format!(r#"{{"url": "https://example.com/set.json", "sha256": "{SHA256}"}}"#),
            vec![
                ("missing-property", "/x/path"),
                ("unknown-property", "/x/url"),
            ],
        ),
        (
            r#"{"path": "/set.json", "sha256": "abc"}"#.to_owned(),
            vec![
                ("absolute-path", "/x/path"),
                ("invalid-digest", "/x/sha256"),
            ],
        ),
    ] {
        let mut errors = Vec::new();
        assert_eq!(selection(&json(&text), &at(), &mut errors), None, "{text}");
        assert_eq!(found(&errors), expected, "{text}");
    }
}

// ---- the sources file

#[test]
fn required_gives_a_property_or_reports_it_missing() {
    // For an object that goes on being checked after a missing property, such as a binding.
    let value = json(r#"{"a": "text"}"#);
    let JsonValue::Object(object) = &value else {
        panic!("the test value is an object");
    };
    let mut errors = Vec::new();
    assert_eq!(
        required(object, "a", &at(), &mut errors),
        Some(&JsonValue::String("text".into()))
    );
    assert!(errors.is_empty(), "{errors:?}");

    assert_eq!(required(object, "b", &at(), &mut errors), None);
    assert_eq!(found(&errors), [("missing-property", "/x/b")]);
}
