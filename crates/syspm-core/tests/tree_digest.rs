//! Tests the `included-tree-v1` manifest and digest of docs/specs/included-tree.md section 5
//! against the vectors in tests/fixtures/included-tree/digest/cases.json.
//!
//! These tests start from members that are already checked and in order, taken from each case's
//! expected manifest. Reading a tree from a directory, and hashing its files, is tested with
//! `read_included_tree`.

mod common;

use common::fixture;
use serde_json::Value;
use std::fs;
use syspm_core::{ContentDigest, Member, tree_digest, tree_manifest};

/// The SHA-256 of no bytes at all.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Every case in the vector file, in file order.
fn cases() -> Vec<Value> {
    let text = fs::read_to_string(fixture("included-tree/digest/cases.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    let cases = doc["cases"].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "no digest vectors");
    cases
}

/// The case's expected manifest lines, without their line ends.
fn expected_lines(case: &Value) -> Vec<&str> {
    case["expected_manifest"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap())
        .collect()
}

/// The members a manifest line lists. Each line is the SHA-256, two spaces, then the path.
fn members(lines: &[&str]) -> Vec<Member> {
    lines
        .iter()
        .map(|line| {
            let (sha256, path) = line.split_once("  ").unwrap();
            Member {
                path: path.to_string(),
                sha256: sha256.to_string(),
            }
        })
        .collect()
}

/// A member with the given path and SHA-256.
fn member(path: &str, sha256: &str) -> Member {
    Member {
        path: path.to_string(),
        sha256: sha256.to_string(),
    }
}

#[test]
fn meets_the_digest_vectors() {
    for case in cases() {
        let name = case["name"].as_str().unwrap();
        let lines = expected_lines(&case);
        let members = members(&lines);

        // Every line ends in LF, the last one included.
        let expected_manifest: String = lines.iter().map(|line| format!("{line}\n")).collect();
        assert_eq!(
            tree_manifest(&members),
            expected_manifest,
            "{name}: manifest"
        );

        let digest = tree_digest(&members);
        assert_eq!(
            digest.sha256,
            case["expected_digest"].as_str().unwrap(),
            "{name}: digest"
        );
    }
}

#[test]
fn the_digest_records_its_format_and_policy() {
    // H3: the format and policy are recorded beside the value, not hashed into it.
    let digest = tree_digest(&[member(".project.json", EMPTY_SHA256)]);
    assert_eq!(digest.format, "included-tree-v1");
    assert_eq!(digest.policy, "default-v1");
}

#[test]
fn the_digest_is_the_sha256_of_the_manifest() {
    // H1. This is the manifest of the `single-member` case, hashed with `shasum -a 256`.
    let members = [member(
        ".project.json",
        "36fd4b8c88af8d191d4c443e2e4977301b14a2ddb7dbe6151888792edf2984bc",
    )];
    assert_eq!(
        tree_digest(&members),
        ContentDigest {
            format: "included-tree-v1".to_string(),
            policy: "default-v1".to_string(),
            sha256: "7199e9d2a7c616b69022057216a8d52bf61ea8a57f5e0f813d5984f3cddee20f".to_string(),
        }
    );
}

#[test]
fn a_tree_without_members_has_an_empty_manifest() {
    // A real package always has `.project.json`, but the definition still holds: no lines, and
    // the digest of no bytes.
    assert_eq!(tree_manifest(&[]), "");
    assert_eq!(tree_digest(&[]).sha256, EMPTY_SHA256);
}

#[test]
fn a_path_with_spaces_is_written_as_it_is() {
    // P3 and P4 keep backslashes and control characters out of paths, so nothing is escaped.
    // A space is just part of the path.
    let manifest = tree_manifest(&[member("My Model.sysml", EMPTY_SHA256)]);
    assert_eq!(manifest, format!("{EMPTY_SHA256}  My Model.sysml\n"));
}

#[test]
fn the_manifest_keeps_the_order_it_is_given() {
    // Ordering is done before the manifest is written, by `check_member_paths`. The manifest
    // doesn't sort again, so it can't disagree with the members' order.
    let members = [
        member("b.sysml", EMPTY_SHA256),
        member("a.sysml", EMPTY_SHA256),
    ];
    assert_eq!(
        tree_manifest(&members),
        format!("{EMPTY_SHA256}  b.sysml\n{EMPTY_SHA256}  a.sysml\n")
    );
}
