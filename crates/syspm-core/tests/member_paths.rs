//! Tests the member-path rules of docs/specs/included-tree.md section 3 against the vectors in
//! tests/fixtures/included-tree/paths/cases.json, and a few cases the vectors don't cover.
//!
//! Errors and warnings are compared as sorted lists, with the paths inside each error sorted too,
//! because the specification doesn't fix their order.

mod common;

use common::{document_bytes, fixture};
use serde_json::Value;
use std::fs;
use syspm_core::{MemberPaths, TreeError, check_member_paths};

/// An error or a warning as the vectors write it: a rule and the paths it names.
type Finding = (String, Vec<String>);

/// Every case in the vector file, in file order.
fn cases() -> Vec<Value> {
    let text = fs::read_to_string(fixture("included-tree/paths/cases.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    let cases = doc["cases"].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "no member-path vectors");
    cases
}

/// A case's paths as raw bytes. A path is a string, or `{"hex": ..}` for bytes that aren't UTF-8.
fn raw_paths(case: &Value) -> Vec<Vec<u8>> {
    case["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(document_bytes)
        .collect()
}

/// Sorts findings by rule and then by paths, and the paths inside each one by their bytes.
/// Rust compares `String`s by their bytes, which is the order the specification uses.
fn sorted(mut findings: Vec<Finding>) -> Vec<Finding> {
    for (_, paths) in &mut findings {
        paths.sort();
    }
    findings.sort();
    findings
}

/// The expected errors or warnings of a case, under `key`.
fn expected(case: &Value, key: &str) -> Vec<Finding> {
    let findings = case[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            let paths = finding["paths"]
                .as_array()
                .unwrap()
                .iter()
                .map(|path| path.as_str().unwrap().to_string())
                .collect();
            (finding["rule"].as_str().unwrap().to_string(), paths)
        })
        .collect();
    sorted(findings)
}

/// The errors of a failed check, in the vectors' shape.
fn errors(errors: &[TreeError]) -> Vec<Finding> {
    let findings = errors
        .iter()
        .map(|error| {
            let paths = error.paths().into_iter().map(str::to_string).collect();
            (error.code().to_string(), paths)
        })
        .collect();
    sorted(findings)
}

/// The warnings of a passed check, in the vectors' shape. Each warning names one path.
fn warnings(paths: &MemberPaths) -> Vec<Finding> {
    let findings = paths
        .warnings
        .iter()
        .map(|warning| (warning.code().to_string(), vec![warning.path().to_string()]))
        .collect();
    sorted(findings)
}

/// The canonical paths of the members, in the order the check gives them.
fn order(paths: &MemberPaths) -> Vec<&str> {
    paths
        .members
        .iter()
        .map(|member| member.path.as_str())
        .collect()
}

/// Checks `paths` and expects it to fail. Returns the errors in the vectors' shape.
fn expect_errors(paths: &[&str]) -> Vec<Finding> {
    match check_member_paths(paths) {
        Ok(passed) => panic!("{paths:?} passed with members {:?}", order(&passed)),
        Err(found) => errors(&found),
    }
}

/// One finding of `rule`, naming `paths`.
fn finding(rule: &str, paths: &[&str]) -> Finding {
    let paths = paths.iter().map(|path| path.to_string()).collect();
    (rule.to_string(), paths)
}

#[test]
fn meets_the_member_path_vectors() {
    for case in cases() {
        let name = case["name"].as_str().unwrap();
        let result = check_member_paths(&raw_paths(&case));
        let expected_errors = expected(&case, "expected_errors");
        let expected_warnings = expected(&case, "expected_warnings");

        match (&case["expected_order"], result) {
            (Value::Null, Err(found)) => {
                assert_eq!(errors(&found), expected_errors, "{name}: errors");
                // An error leaves the tree with no members, so the vectors give it no warnings.
                assert!(expected_warnings.is_empty(), "{name}: warnings with errors");
            }
            (Value::Array(expected_order), Ok(passed)) => {
                assert!(expected_errors.is_empty(), "{name}: errors with an order");
                let expected_order: Vec<&str> =
                    expected_order.iter().map(|p| p.as_str().unwrap()).collect();
                assert_eq!(order(&passed), expected_order, "{name}: order");
                assert_eq!(warnings(&passed), expected_warnings, "{name}: warnings");
            }
            (_, Ok(passed)) => panic!("{name}: passed with members {:?}", order(&passed)),
            (_, Err(found)) => panic!("{name}: failed with {:?}", errors(&found)),
        }
    }
}

#[test]
fn folds_with_unicode_18() {
    // U+A7DD folds to U+0277 from Unicode 18.0 on. An older case-folding table leaves U+A7DD as
    // it is, so the two names wouldn't collide. Both code points are assigned in 18.0, so P5
    // accepts them (docs/architecture.md documents the version).
    // The expected paths are in byte order, and U+0277 comes first.
    assert_eq!(
        expect_errors(&["\u{A7DD}.sysml", "\u{0277}.sysml"]),
        vec![finding(
            "case-collision",
            &["\u{0277}.sysml", "\u{A7DD}.sysml"]
        )]
    );
}

#[test]
fn a_file_and_a_directory_can_collide() {
    // The file `a` and the directory `A` can't both exist on a case-insensitive file system.
    assert_eq!(
        expect_errors(&["a", "A/b"]),
        vec![finding("case-collision", &["A", "a"])]
    );
}

#[test]
fn a_collision_inside_a_directory_names_the_full_paths() {
    assert_eq!(
        expect_errors(&["x/A.sysml", "x/a.sysml"]),
        vec![finding("case-collision", &["x/A.sysml", "x/a.sysml"])]
    );
}

#[test]
fn only_the_shallowest_collision_is_reported() {
    // The directories collide, so the files inside them aren't reported as well.
    assert_eq!(
        expect_errors(&["Models/A.sysml", "models/a.sysml"]),
        vec![finding("case-collision", &["Models", "models"])]
    );
}

#[test]
fn three_names_with_one_key_are_one_collision() {
    // U+FF41 is a fullwidth `a`. NFKC maps it to `a`, but it is already NFC, so it stays a
    // separate canonical path.
    assert_eq!(
        expect_errors(&["a", "A", "\u{FF41}"]),
        vec![finding("case-collision", &["A", "a", "\u{FF41}"])]
    );
}

#[test]
fn a_path_with_an_error_takes_no_part_in_collisions() {
    // Both paths fail P3, so they have no canonical form to compare.
    assert_eq!(
        expect_errors(&["a\\b", "A\\B"]),
        vec![
            finding("backslash", &["A\\B"]),
            finding("backslash", &["a\\b"]),
        ]
    );
}

#[test]
fn invalid_utf8_is_named_in_lowercase_hex() {
    let raw: &[&[u8]] = &[b"ok.sysml", b"\xC3\x28.sysml"];
    let found = check_member_paths(raw).unwrap_err();
    assert_eq!(
        errors(&found),
        vec![finding("invalid-utf8", &["c3282e7379736d6c"])]
    );
}

#[test]
fn an_empty_tree_has_no_members() {
    let none: &[&str] = &[];
    let passed = check_member_paths(none).unwrap();
    assert!(passed.members.is_empty());
    assert!(passed.warnings.is_empty());
}

#[test]
fn the_order_does_not_depend_on_the_input_order() {
    let paths = [
        "z.sysml",
        "a/x.sysml",
        "a-b.sysml",
        "B.sysml",
        "\u{E9}.sysml",
    ];
    let mut reversed = paths;
    reversed.reverse();
    let forward = check_member_paths(&paths).unwrap();
    let backward = check_member_paths(&reversed).unwrap();
    assert_eq!(order(&forward), order(&backward));
    assert_eq!(
        order(&forward),
        [
            "B.sysml",
            "a-b.sysml",
            "a/x.sysml",
            "z.sysml",
            "\u{E9}.sysml"
        ]
    );
}

#[test]
fn each_member_points_back_to_its_source_path() {
    // The walk needs the path as the file system gave it to read the file's bytes, so each
    // member keeps the position of its source path in the input. Here the NFD name comes first.
    let paths = ["Mode\u{300}le.sysml", "A.sysml"];
    let passed = check_member_paths(&paths).unwrap();
    let members: Vec<(&str, usize)> = passed
        .members
        .iter()
        .map(|member| (member.path.as_str(), member.source))
        .collect();
    assert_eq!(members, [("A.sysml", 1), ("Mod\u{E8}le.sysml", 0)]);
}

#[test]
fn a_path_with_two_warnings_gets_both() {
    // `CON.` is a reserved name and ends in a dot.
    let passed = check_member_paths(&["CON."]).unwrap();
    assert_eq!(
        warnings(&passed),
        vec![
            finding("windows-reserved-name", &["CON."]),
            finding("windows-trailing-dot-or-space", &["CON."]),
        ]
    );
}
