//! Tests reading and writing the lock (docs/specs/lock.md) against tests/fixtures/lock/. They
//! cover the valid locks byte for byte, the invalid vectors, the record, graph and closure rules
//! beyond the vectors, the order of writing, reading a lock from a file, and reading and writing
//! the lock file of a workspace.

mod common;

use common::{apply_patch, document_bytes, errors, file_errors, fixture, io_error, sorted};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io;
use syspm_core::{
    Binding, BindingOrigin, Closure, ContentDigest, GitCommit, GitRef, GitRequest, InvalidDocument,
    JsonLimits, Lock, LockFile, LockFileError, Package, PathKind, ProviderSetSelection,
    ResolvedOrigin, Tree, Usage, UsageResult, read_lock, read_lock_file, read_lock_in, write_lock,
    write_lock_file,
};

// ---- the vectors

/// The vectors, tests/fixtures/lock/cases.json.
fn vectors() -> Value {
    let text = fs::read_to_string(fixture("lock/cases.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The text of the valid lock named `name`.
fn valid_text(name: &str) -> String {
    let vectors = vectors();
    let case = vectors["valid"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no valid lock named {name:?}"));
    fs::read_to_string(fixture("lock/valid").join(case["file"].as_str().unwrap())).unwrap()
}

/// The valid lock named `name`, as JSON.
fn valid_document(name: &str) -> Value {
    serde_json::from_str(&valid_text(name)).unwrap()
}

/// The valid lock named `name` with `operations` applied, written out.
///
/// It is written by `serde_json`, not in the fixed text. The errors depend only on what the text
/// parses to, and arrays keep their order.
fn patched_text(name: &str, operations: &Value) -> String {
    let document = apply_patch(valid_document(name), operations.as_array().unwrap());
    serde_json::to_string_pretty(&document).unwrap()
}

/// The bytes of an invalid vector: its `text`, its `hex`, or its base lock patched.
fn invalid_bytes(case: &Value) -> Vec<u8> {
    if let Some(text) = case["text"].as_str() {
        return text.as_bytes().to_vec();
    }
    if case["hex"].is_string() {
        return document_bytes(&json!({"hex": case["hex"]}));
    }
    patched_text(case["base"].as_str().unwrap(), &case["patch"]).into_bytes()
}

/// Reads a lock with the default limits.
fn read(bytes: &[u8]) -> Result<Lock, InvalidDocument> {
    read_lock(bytes, JsonLimits::default())
}

/// Reads `text` as a lock and writes it out again.
fn rewrite(text: &str) -> String {
    match read(text.as_bytes()) {
        Ok(lock) => write_lock(&lock),
        Err(invalid) => panic!("{invalid}"),
    }
}

/// The errors of the valid lock `name` with `operations` applied.
fn patched_errors(name: &str, operations: Value) -> Vec<(String, String)> {
    errors(read(patched_text(name, &operations).as_bytes()))
}

/// Reverses every array in `value`, at every depth.
///
/// Returns how many arrays had two or more items, and so changed.
fn reverse_arrays(value: &mut Value) -> usize {
    match value {
        Value::Array(items) => {
            let changed = usize::from(items.len() > 1);
            items.reverse();
            changed + items.iter_mut().map(reverse_arrays).sum::<usize>()
        }
        Value::Object(members) => members.values_mut().map(reverse_arrays).sum(),
        _ => 0,
    }
}

#[test]
fn every_valid_lock_is_read_and_rewritten_byte_for_byte() {
    // lock.md section 10: each valid lock is in the fixed text.
    let vectors = vectors();
    let cases = vectors["valid"].as_array().unwrap();
    assert_eq!(cases.len(), 9, "tests/fixtures/lock/README.md counts 9");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let text = valid_text(name);
        assert_eq!(rewrite(&text), text, "{name}");
    }
}

#[test]
fn every_freshness_lock_is_read_and_rewritten_byte_for_byte() {
    let mut count = 0;
    for entry in fs::read_dir(fixture("lock/freshness-locks")).unwrap() {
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
    assert_eq!(count, 50);
}

#[test]
fn writing_puts_every_array_in_order_whatever_order_it_was_read_in() {
    // lock.md section 9: reading accepts any order, and writing sorts usages, bindings and
    // overrides by UTF-8 bytes. `utf8-order` puts U+FF21 before U+1D538 in `bindings`.
    let vectors = vectors();
    let mut reversed = 0;
    for case in vectors["valid"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut document = valid_document(name);
        reversed += reverse_arrays(&mut document);
        let text = serde_json::to_string_pretty(&document).unwrap();
        assert_eq!(rewrite(&text), valid_text(name), "{name}");
    }
    assert!(reversed > 0, "no valid lock has an array to reverse");
}

#[test]
fn every_invalid_vector_gives_its_errors() {
    // Every vector runs before any failure is reported, so a single run shows them all.
    let vectors = vectors();
    let cases = vectors["invalid"].as_array().unwrap();
    assert_eq!(cases.len(), 62, "tests/fixtures/lock/README.md counts 62");
    let mut failures = Vec::new();
    for case in cases {
        let expected: Vec<(&str, &str)> = case["expected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| (pair[0].as_str().unwrap(), pair[1].as_str().unwrap()))
            .collect();
        let expected = sorted(&expected);
        match read(&invalid_bytes(case)) {
            Ok(_) => failures.push(format!("{}: read as valid", case["name"])),
            Err(invalid) => {
                let found = errors::<Lock>(Err(invalid));
                if found != expected {
                    failures.push(format!(
                        "{}: expected {expected:?}, found {found:?}",
                        case["name"]
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---- what a lock reads as

/// A usage with an exact constraint.
fn usage(resource: &str, constraint: &str, result: UsageResult) -> Usage {
    Usage {
        resource: resource.to_owned(),
        version_constraint: Some(constraint.to_owned()),
        result,
    }
}

/// An `included-tree-v1` digest with the default policy.
fn digest(sha256: &str) -> ContentDigest {
    ContentDigest {
        format: "included-tree-v1".to_owned(),
        policy: "default-v1".to_owned(),
        sha256: sha256.to_owned(),
    }
}

#[test]
fn the_minimal_lock_has_one_closure_with_only_its_root_tree() {
    let closure = Closure {
        trees: BTreeMap::from([(
            ".".to_owned(),
            Tree {
                usages: vec![],
                version: None,
            },
        )]),
        packages: BTreeMap::new(),
        bindings: vec![],
        overrides: vec![],
        provider_set: None,
    };
    assert_eq!(
        *read(valid_text("minimal").as_bytes()).unwrap().closures(),
        BTreeMap::from([(".".to_owned(), closure)])
    );
}

#[test]
fn a_live_a_captured_and_a_provided_package_are_read() {
    // The `provider-set` lock has one package of each kind, and a Git binding at a tag.
    const COMPONENT: &str = "https://example.invalid/syspm-experiment/component-library.kpar";
    const GAUGE: &str = "https://example.invalid/syspm-experiment/gauge-library.kpar";
    const UNITS: &str = "https://example.invalid/syspm-experiment/units-library.kpar";
    const UPSTREAM: &str = "https://example.invalid/upstream.git";
    let satisfied = |resource| usage(resource, "0.1.0", UsageResult::Satisfied);
    let closure = Closure {
        trees: BTreeMap::from([
            (
                ".".to_owned(),
                Tree {
                    usages: vec![satisfied(COMPONENT), satisfied(GAUGE)],
                    version: None,
                },
            ),
            (
                "libs/component-library".to_owned(),
                Tree {
                    usages: vec![satisfied(UNITS)],
                    version: Some("0.1.0".to_owned()),
                },
            ),
        ]),
        packages: BTreeMap::from([
            (
                COMPONENT.to_owned(),
                Package::Live {
                    path: "libs/component-library".to_owned(),
                },
            ),
            (
                GAUGE.to_owned(),
                Package::Captured {
                    origin: ResolvedOrigin::Git(GitCommit {
                        url: UPSTREAM.to_owned(),
                        subdirectory: "libs/gauge-library".to_owned(),
                        commit: "cc80556a19737542fbd7144be60dce1fd943e0ca".to_owned(),
                    }),
                    version: "0.1.0".to_owned(),
                    digest: digest(
                        "f725c944b53cc9682d656c3afbb02a10d523d17dd94fc1c9788cdf974e63a719",
                    ),
                    usages: vec![],
                },
            ),
            (
                UNITS.to_owned(),
                Package::Provided {
                    origin: ResolvedOrigin::Path("vendor/units-library".to_owned()),
                    version: "0.1.0".to_owned(),
                    digest: digest(
                        "2faacc0d62a4139493b03a6ea1c43caefcbb749d5443f78a958f203a729429a7",
                    ),
                },
            ),
        ]),
        bindings: vec![
            Binding {
                iri: COMPONENT.to_owned(),
                origin: BindingOrigin::Path {
                    path: "libs/component-library".to_owned(),
                    kind: PathKind::Live,
                },
            },
            Binding {
                iri: GAUGE.to_owned(),
                origin: BindingOrigin::Git(GitRequest {
                    url: UPSTREAM.to_owned(),
                    subdirectory: "libs/gauge-library".to_owned(),
                    git_ref: GitRef::Tag("v0.1.0".to_owned()),
                }),
            },
        ],
        overrides: vec![],
        provider_set: Some(ProviderSetSelection {
            path: "providers/units-set.provider-set.json".to_owned(),
            sha256: "01f62388641754663259142918e4d11131e2c69e6df5ac83de883435dfac621e".to_owned(),
        }),
    };
    assert_eq!(
        *read(valid_text("provider-set").as_bytes())
            .unwrap()
            .closures(),
        BTreeMap::from([(".".to_owned(), closure)])
    );
}

#[test]
fn an_absent_constraint_and_an_empty_one_are_different_usages() {
    // lock.md section 5: an absent constraint stays absent, and is distinct from "". So the two
    // are not `duplicate-entry`, and "" is a constraint that is not exact.
    const COMPONENT: &str = "https://example.invalid/syspm-experiment/component-library.kpar";
    let usages = ["closures", ".", "trees", ".", "usages"];
    let text = patched_text(
        "freshness-base",
        &json!([
            {"op": "append", "path": usages,
             "value": {"resource": COMPONENT, "result": "unconstrained"}},
            {"op": "append", "path": usages,
             "value": {"resource": COMPONENT, "versionConstraint": "", "result": "unsupported"}},
        ]),
    );
    let constraints = |lock: &Lock| -> Vec<Option<String>> {
        lock.closures()["."].trees["."]
            .usages
            .iter()
            .filter(|usage| usage.resource == COMPONENT)
            .map(|usage| usage.version_constraint.clone())
            .collect()
    };
    // Reading keeps the file's order.
    let lock = read(text.as_bytes()).unwrap();
    assert_eq!(
        constraints(&lock),
        [Some("0.1.0".to_owned()), None, Some(String::new())]
    );
    // Writing sorts an absent constraint first, then "", and the written text is stable.
    let written = write_lock(&lock);
    let reread = read(written.as_bytes()).unwrap();
    assert_eq!(
        constraints(&reread),
        [None, Some(String::new()), Some("0.1.0".to_owned())]
    );
    assert_eq!(write_lock(&reread), written);
}

// ---- the schema stage beyond the vectors

#[test]
fn a_usage_with_an_invalid_result_is_still_compared() {
    // As in the sources file, an entry is compared once its key can be read, even if other
    // parts of it are invalid. No vector tells this apart from comparing only valid entries.
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "append", "path": ["closures", ".", "trees", ".", "usages"],
            "value": {
                "resource": "https://example.invalid/syspm-experiment/component-library.kpar",
                "versionConstraint": "0.1.0",
                "result": "maybe",
            }}]),
        ),
        sorted(&[
            ("duplicate-entry", "/closures/./trees/./usages/2"),
            ("invalid-value", "/closures/./trees/./usages/2/result"),
        ])
    );
}

#[test]
fn a_tree_with_an_invalid_path_is_still_checked() {
    assert_eq!(
        patched_errors(
            "minimal",
            json!([{"op": "set", "path": ["closures", ".", "trees", "/abs"],
                    "value": {"usages": true}}]),
        ),
        sorted(&[
            ("absolute-path", "/closures/./trees/~1abs"),
            ("invalid-type", "/closures/./trees/~1abs/usages"),
        ])
    );
}

#[test]
fn a_package_with_an_empty_iri_is_still_checked() {
    // The empty key's pointer ends in `/`, and its members' pointers have `//`.
    assert_eq!(
        patched_errors(
            "minimal",
            json!([{"op": "set", "path": ["closures", ".", "packages", ""],
                    "value": {"kind": "other", "source": "binding",
                              "origin": {"path": "libs/a"}}}]),
        ),
        sorted(&[
            ("invalid-value", "/closures/./packages/"),
            ("invalid-value", "/closures/./packages//kind"),
        ])
    );
}

#[test]
fn a_closure_with_an_invalid_root_is_still_checked() {
    assert_eq!(
        patched_errors(
            "minimal",
            json!([
                {"op": "set", "path": ["closures", ".", "providerSet"], "value": true},
                {"op": "rename", "path": ["closures", "."], "to": "/abs"},
            ]),
        ),
        sorted(&[
            ("absolute-path", "/closures/~1abs"),
            ("invalid-type", "/closures/~1abs/providerSet"),
        ])
    );
}

#[test]
fn closures_trees_and_packages_must_be_objects() {
    assert_eq!(
        patched_errors(
            "minimal",
            json!([{"op": "set", "path": ["closures"], "value": []}]),
        ),
        sorted(&[("invalid-type", "/closures")])
    );
    assert_eq!(
        patched_errors(
            "minimal",
            json!([
                {"op": "set", "path": ["closures", ".", "trees"], "value": []},
                {"op": "set", "path": ["closures", ".", "packages"], "value": "none"},
            ]),
        ),
        sorted(&[
            ("invalid-type", "/closures/./packages"),
            ("invalid-type", "/closures/./trees"),
        ])
    );
}

#[test]
fn a_closure_missing_a_property_stops_its_check_but_not_the_others() {
    // A closure without all five properties is checked no further. So the bad binding kind in
    // `apps/vehicle` isn't reported, but the bad source in `libs/shared` is.
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "remove", "path": ["closures", "apps/vehicle", "trees"]},
                {"op": "set", "path": ["closures", "apps/vehicle", "bindings", 0, "kind"],
                 "value": "other"},
                {"op": "set",
                 "path": ["closures", "libs/shared", "packages",
                          "https://www.omg.org/spec/KerML/20250201/Semantic-Library.kpar",
                          "source"],
                 "value": "other"},
            ]),
        ),
        sorted(&[
            ("missing-property", "/closures/apps~1vehicle/trees"),
            (
                "invalid-value",
                "/closures/libs~1shared/packages/https:~1~1www.omg.org~1spec~1KerML~120250201~1Semantic-Library.kpar/source",
            ),
        ])
    );
}

// ---- record rules the vectors don't cover

/// The pointer to a package in the closure of `freshness-base`, whose root is `.`.
const GAUGE_AT: &str =
    "/closures/./packages/https:~1~1example.invalid~1syspm-experiment~1gauge-library.kpar";
const UNITS_AT: &str =
    "/closures/./packages/https:~1~1example.invalid~1syspm-experiment~1units-library.kpar";
const COMPONENT_AT: &str =
    "/closures/./packages/https:~1~1example.invalid~1syspm-experiment~1component-library.kpar";

/// The patch path to a package's property in the closure of `freshness-base`.
fn package_path(name: &str, property: &str) -> Value {
    json!([
        "closures",
        ".",
        "packages",
        format!("https://example.invalid/syspm-experiment/{name}.kpar"),
        property
    ])
}

/// Reads the valid lock `name` with `operations` applied, which must leave it valid.
fn patched_lock(name: &str, operations: Value) -> Lock {
    match read(patched_text(name, &operations).as_bytes()) {
        Ok(lock) => lock,
        Err(invalid) => panic!("{invalid}"),
    }
}

#[test]
fn a_git_binding_at_a_tag_or_a_branch_accepts_any_commit() {
    // lock.md section 4: the package records the commit, and the tag or branch stays in the
    // binding. `freshness-base` binds gauge-library at a tag.
    let other_commit = json!({"op": "set", "path": package_path("gauge-library", "origin"),
        "value": {"git": {"commit": "0123456789abcdef0123456789abcdef01234567",
                          "subdirectory": "libs/gauge-library",
                          "url": "https://example.invalid/upstream.git"}}});
    patched_lock("freshness-base", json!([other_commit]));
    patched_lock(
        "freshness-base",
        json!([
            other_commit,
            {"op": "remove", "path": ["closures", ".", "bindings", 1, "origin", "git", "tag"]},
            {"op": "set", "path": ["closures", ".", "bindings", 1, "origin", "git", "branch"],
             "value": "main"},
        ]),
    );
}

#[test]
fn a_git_binding_disagrees_with_another_repository_or_directory() {
    for (property, value) in [
        ("url", "https://example.invalid/fork.git"),
        ("subdirectory", "libs/other"),
    ] {
        let mut path = package_path("gauge-library", "origin");
        path.as_array_mut()
            .unwrap()
            .extend([json!("git"), json!(property)]);
        assert_eq!(
            patched_errors(
                "freshness-base",
                json!([{"op": "set", "path": path, "value": value}]),
            ),
            sorted(&[("binding-mismatch", GAUGE_AT)]),
            "{property}"
        );
    }
}

#[test]
fn an_archive_binding_agrees_only_with_the_same_archive() {
    // units-library is bound to a captured path in `freshness-base`. Here both the binding and
    // the package use an archive instead.
    const SHA256: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    let bound = |archive: Value| {
        json!([
            {"op": "set", "path": ["closures", ".", "bindings", 2],
             "value": {"iri": "https://example.invalid/syspm-experiment/units-library.kpar",
                       "origin": {"archive": {"sha256": SHA256,
                                              "url": "https://example.invalid/units.kpar"}}}},
            {"op": "set", "path": package_path("units-library", "origin"),
             "value": {"archive": archive}},
        ])
    };
    patched_lock(
        "freshness-base",
        bound(json!({"sha256": SHA256, "url": "https://example.invalid/units.kpar"})),
    );
    for archive in [
        json!({"sha256": "2222222222222222222222222222222222222222222222222222222222222222",
               "url": "https://example.invalid/units.kpar"}),
        json!({"sha256": SHA256, "url": "https://example.invalid/other.kpar"}),
        json!({"sha256": SHA256, "path": "vendor/units.kpar"}),
    ] {
        assert_eq!(
            patched_errors("freshness-base", bound(archive.clone())),
            sorted(&[("binding-mismatch", UNITS_AT)]),
            "{archive}"
        );
    }
}

#[test]
fn a_captured_path_binding_needs_a_captured_package_at_its_path() {
    // A captured package from Git, where the binding names a path.
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "set", "path": package_path("units-library", "origin"),
                    "value": {"git": {"commit": "cc80556a19737542fbd7144be60dce1fd943e0ca",
                                      "subdirectory": ".",
                                      "url": "https://example.invalid/units.git"}}}]),
        ),
        sorted(&[("binding-mismatch", UNITS_AT)])
    );
    // A live package, where the binding asks for a captured one. Its tree is still used.
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "set", "path": ["closures", ".", "bindings", 0, "kind"],
                    "value": "captured"}]),
        ),
        sorted(&[("binding-mismatch", COMPONENT_AT)])
    );
}

#[test]
fn a_provider_set_package_with_a_binding_and_no_selection_gives_both_errors() {
    // The two faults are independent, so each is reported. The binding isn't also unused.
    const SOURCE_AT: &str = "/closures/libs~1shared/packages/https:~1~1www.omg.org~1spec~1KerML~120250201~1Semantic-Library.kpar/source";
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "append", "path": ["closures", "libs/shared", "bindings"],
                 "value": {"iri": "https://www.omg.org/spec/KerML/20250201/Semantic-Library.kpar",
                           "kind": "captured", "origin": {"path": "vendor/semantic"}}},
                {"op": "set", "path": ["closures", "libs/shared", "providerSet"], "value": null},
            ]),
        ),
        sorted(&[
            ("ambiguous-iri", SOURCE_AT),
            ("missing-provider-set", SOURCE_AT),
        ])
    );
}

#[test]
fn an_inconsistent_package_without_its_binding_gives_both_errors() {
    // The record and the missing binding are separate faults. A package that fits no variant is
    // never compared with a binding, so there is no `binding-mismatch` either way.
    let inconsistent = json!({"op": "remove", "path": package_path("units-library", "digest")});
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([
                inconsistent,
                {"op": "remove", "path": ["closures", ".", "bindings", 2]},
            ]),
        ),
        sorted(&[
            ("inconsistent-package", UNITS_AT),
            ("missing-binding", &format!("{UNITS_AT}/source")),
        ])
    );
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([
                inconsistent,
                {"op": "set", "path": ["closures", ".", "bindings", 2, "origin", "path"],
                 "value": "vendor/elsewhere"},
            ]),
        ),
        sorted(&[("inconsistent-package", UNITS_AT)])
    );
}

#[test]
fn an_unused_tree_with_a_version_is_only_unused() {
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "set", "path": ["closures", ".", "trees", "docs/old"],
                    "value": {"usages": [], "version": "1.0.0"}}]),
        ),
        sorted(&[("unused-tree", "/closures/./trees/docs~1old")])
    );
}

#[test]
fn the_record_rules_run_on_every_closure() {
    // Each closure without its root's tree is reported. No graph rule runs, so the packages the
    // missing trees used aren't reported as unreachable (lock.md section 8).
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "remove", "path": ["closures", "apps/test-rig", "trees", "apps/test-rig"]},
                {"op": "remove", "path": ["closures", "apps/vehicle", "trees", "apps/vehicle"]},
            ]),
        ),
        sorted(&[
            ("missing-tree", "/closures/apps~1test-rig"),
            ("missing-tree", "/closures/apps~1vehicle"),
        ])
    );
}

// ---- graph rules the vectors don't cover

#[test]
fn a_record_error_in_one_closure_stops_the_graph_rules_in_every_closure() {
    // apps/vehicle no longer reaches gauge.kpar, but that isn't reported while apps/test-rig has
    // a record error (lock.md section 8).
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "remove", "path": ["closures", "apps/test-rig", "trees", "apps/test-rig"]},
                {"op": "remove",
                 "path": ["closures", "apps/vehicle", "trees", "apps/vehicle", "usages", 0]},
            ]),
        ),
        sorted(&[("missing-tree", "/closures/apps~1test-rig")])
    );
}

/// The IRI of package `name` in `freshness-base`.
fn iri(name: &str) -> String {
    format!("https://example.invalid/syspm-experiment/{name}.kpar")
}

/// A usage of package `name` in `freshness-base` that asks for 0.2.0, which isn't the bound
/// 0.1.0, recorded as `overridden`.
fn overridden_usage(name: &str) -> Value {
    json!({"resource": iri(name), "result": "overridden", "versionConstraint": "0.2.0"})
}

/// A usage of package `name` in `freshness-base` that is satisfied.
fn satisfied_usage(name: &str) -> Value {
    json!({"resource": iri(name), "result": "satisfied", "versionConstraint": "0.1.0"})
}

/// An operation that adds an override to the closure `.` that lets `used_by` accept 0.1.0 of
/// package `name` where it asks for 0.2.0.
fn add_override(used_by: &str, name: &str) -> Value {
    json!({"op": "append", "path": ["closures", ".", "overrides"],
           "value": {"accept": "0.1.0", "constraint": "0.2.0", "iri": iri(name),
                     "reason": "0.1.0 has the parts needed", "usedBy": used_by}})
}

#[test]
fn an_unknown_usage_hides_unused_overrides_but_not_unreachable_packages() {
    // The root asks for 0.1.0 of gauge-library, so the override is never used.
    let unused = add_override(".", "gauge-library");
    assert_eq!(
        patched_errors("freshness-base", json!([unused])),
        sorted(&[("unused-override", "/closures/./overrides/0")])
    );
    // With an unknown usage, the overrides aren't checked, but reachability is. component-library
    // and units-library, which only it leads to, are no longer reached.
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([
                unused,
                {"op": "set", "path": ["closures", ".", "trees", ".", "usages", 0, "resource"],
                 "value": "https://example.invalid/missing.kpar"},
            ]),
        ),
        sorted(&[
            ("unknown-package", "/closures/./trees/./usages/0/resource"),
            ("unreachable-package", COMPONENT_AT),
            ("unreachable-package", UNITS_AT),
        ])
    );
}

#[test]
fn an_unknown_usage_in_a_captured_package_is_reported_at_the_package() {
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "append", "path": package_path("gauge-library", "usages"),
                    "value": {"resource": "https://example.invalid/missing.kpar",
                              "result": "unconstrained"}}]),
        ),
        sorted(&[("unknown-package", &format!("{GAUGE_AT}/usages/0/resource"))])
    );
}

#[test]
fn a_captured_packages_usages_are_owned_by_the_package_alone() {
    let usage = json!({"op": "append", "path": package_path("gauge-library", "usages"),
                       "value": overridden_usage("units-library")});
    patched_lock(
        "freshness-base",
        json!([usage, add_override(&iri("gauge-library"), "units-library")]),
    );
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([usage, add_override(".", "units-library")])
        ),
        sorted(&[
            (
                "inconsistent-result",
                &format!("{GAUGE_AT}/usages/0/result")
            ),
            ("unused-override", "/closures/./overrides/0"),
        ])
    );
}

#[test]
fn a_live_packages_tree_is_owned_by_the_package_and_not_by_the_root() {
    let usage = json!({"op": "set",
                       "path": ["closures", ".", "trees", "libs/component-library", "usages", 0],
                       "value": overridden_usage("units-library")});
    patched_lock(
        "freshness-base",
        json!([
            usage,
            add_override(&iri("component-library"), "units-library")
        ]),
    );
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([usage, add_override(".", "units-library")])
        ),
        sorted(&[
            (
                "inconsistent-result",
                "/closures/./trees/libs~1component-library/usages/0/result"
            ),
            ("unused-override", "/closures/./overrides/0"),
        ])
    );
}

#[test]
fn the_roots_tree_is_owned_by_the_root_and_by_a_live_package_there() {
    // rig-library is a live package in the root's own directory, used by component-library. Both
    // owners of the root's tree have an override for its usage of gauge-library, and each
    // applies. The lock still has a cycle, since rig-library uses what the root uses.
    let rig = iri("rig-library");
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([
                {"op": "append", "path": ["closures", ".", "bindings"],
                 "value": {"iri": rig, "kind": "live", "origin": {"path": "."}}},
                {"op": "set", "path": ["closures", ".", "packages", rig],
                 "value": {"kind": "live", "origin": {"path": "."}, "source": "binding"}},
                {"op": "set", "path": ["closures", ".", "trees", ".", "version"],
                 "value": "0.1.0"},
                {"op": "append",
                 "path": ["closures", ".", "trees", "libs/component-library", "usages"],
                 "value": satisfied_usage("rig-library")},
                {"op": "set", "path": ["closures", ".", "trees", ".", "usages", 1],
                 "value": overridden_usage("gauge-library")},
                add_override(&rig, "gauge-library"),
                add_override(".", "gauge-library"),
            ]),
        ),
        sorted(&[
            ("package-cycle", COMPONENT_AT),
            (
                "package-cycle",
                "/closures/./packages/https:~1~1example.invalid~1syspm-experiment~1rig-library.kpar"
            ),
        ])
    );
}

#[test]
fn an_override_is_used_even_by_a_usage_whose_recorded_result_is_wrong() {
    // The override still makes the usage overridden, so only the result is wrong.
    assert_eq!(
        patched_errors(
            "override-two-roots",
            json!([{"op": "set", "path": ["closures", ".", "trees", ".", "usages", 1, "result"],
                    "value": "satisfied"}]),
        ),
        sorted(&[("inconsistent-result", "/closures/./trees/./usages/1/result")])
    );
}

#[test]
fn the_graph_rules_run_on_every_closure() {
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "set", "path": ["closures", "apps/test-rig", "overrides"], "value": []},
                {"op": "remove",
                 "path": ["closures", "apps/vehicle", "trees", "apps/vehicle", "usages", 0]},
            ]),
        ),
        sorted(&[
            (
                "inconsistent-result",
                "/closures/apps~1test-rig/trees/apps~1test-rig/usages/0/result"
            ),
            (
                "unreachable-package",
                "/closures/apps~1vehicle/packages/https:~1~1example.invalid~1libs~1gauge.kpar"
            ),
        ])
    );
}

#[test]
fn a_package_that_uses_itself_is_on_a_cycle() {
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "append", "path": package_path("gauge-library", "usages"),
                    "value": satisfied_usage("gauge-library")}]),
        ),
        sorted(&[("package-cycle", GAUGE_AT)])
    );
}

#[test]
fn a_package_that_leads_into_a_cycle_is_not_on_it() {
    // component-library uses units-library, which is on a cycle with gauge-library.
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([
                {"op": "append", "path": package_path("gauge-library", "usages"),
                 "value": satisfied_usage("units-library")},
                {"op": "append", "path": package_path("units-library", "usages"),
                 "value": satisfied_usage("gauge-library")},
            ]),
        ),
        sorted(&[("package-cycle", GAUGE_AT), ("package-cycle", UNITS_AT)])
    );
}

#[test]
fn a_package_reached_only_from_an_unreachable_one_is_unreachable_too() {
    // Without the root's usage of component-library, nothing reaches it or units-library.
    assert_eq!(
        patched_errors(
            "freshness-base",
            json!([{"op": "remove", "path": ["closures", ".", "trees", ".", "usages", 0]}]),
        ),
        sorted(&[
            ("unreachable-package", COMPONENT_AT),
            ("unreachable-package", UNITS_AT),
        ])
    );
}

// ---- closure rules the vectors don't cover

/// The IRI of the provided package in every closure of `multi-root`.
const SEMANTIC_LIBRARY: &str = "https://www.omg.org/spec/KerML/20250201/Semantic-Library.kpar";

/// A SHA-256 value that `multi-root` doesn't use.
const OTHER_SHA256: &str = "2222222222222222222222222222222222222222222222222222222222222222";

/// The patch path to a property of the provided package in the closure `root` of `multi-root`.
fn semantic_library_path(root: &str, property: &str) -> Value {
    json!(["closures", root, "packages", SEMANTIC_LIBRARY, property])
}

/// An operation that gives the provided package in the closure `root` of `multi-root` another
/// digest.
fn other_semantic_digest(root: &str) -> Value {
    let mut path = semantic_library_path(root, "digest");
    path.as_array_mut().unwrap().push(json!("value"));
    json!({"op": "set", "path": path, "value": OTHER_SHA256})
}

/// An operation that gives the closure `root` of `multi-root` another provider-set selection.
fn other_selection(root: &str) -> Value {
    json!({"op": "set", "path": ["closures", root, "providerSet", "sha256"],
           "value": "1111111111111111111111111111111111111111111111111111111111111111"})
}

#[test]
fn a_shared_tree_may_record_other_results_in_another_order() {
    // In `root-binding`, apps/test-rig binds gauge-library elsewhere. Here that copy is 0.2.0,
    // so component-library's usage of 0.1.0 is satisfied in `.` and overridden in apps/test-rig.
    // The tree lists its usages in another order there too. Neither is a difference.
    let gauge = iri("gauge-library");
    patched_lock(
        "root-binding",
        json!([
            {"op": "append", "path": ["closures", ".", "trees", "libs/component-library", "usages"],
             "value": satisfied_usage("gauge-library")},
            {"op": "set",
             "path": ["closures", "apps/test-rig", "trees", "libs/component-library", "usages"],
             "value": [
                 {"resource": gauge, "result": "overridden", "versionConstraint": "0.1.0"},
                 satisfied_usage("units-library"),
             ]},
            {"op": "set", "path": ["closures", "apps/test-rig", "packages", gauge, "version"],
             "value": "0.2.0"},
            {"op": "set",
             "path": ["closures", "apps/test-rig", "trees", "apps/test-rig", "usages", 1],
             "value": {"resource": gauge, "result": "satisfied", "versionConstraint": "0.2.0"}},
            {"op": "append", "path": ["closures", "apps/test-rig", "overrides"],
             "value": {"accept": "0.2.0", "constraint": "0.1.0", "iri": gauge,
                       "reason": "0.2.0 still has the parts needed",
                       "usedBy": iri("component-library")}},
        ]),
    );
}

#[test]
fn a_shared_tree_with_other_usages_and_another_version_is_one_error() {
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "set", "path": ["closures", "apps/vehicle", "trees", "libs/shared", "version"],
                 "value": "2.0.1"},
                {"op": "set",
                 "path": ["closures", "apps/vehicle", "trees", "apps/vehicle", "usages", 1,
                          "versionConstraint"],
                 "value": "2.0.1"},
                {"op": "set",
                 "path": ["closures", "apps/vehicle", "trees", "libs/shared", "usages", 0,
                          "versionConstraint"],
                 "value": "^1.2.0"},
            ]),
        ),
        sorted(&[(
            "inconsistent-tree",
            "/closures/apps~1vehicle/trees/libs~1shared"
        )])
    );
}

#[test]
fn each_shared_tree_is_compared_on_its_own() {
    // Both closures of `override-two-roots` gain the live package zeta-library at libs/zeta, so
    // they share two trees. Only libs/component-library differs, and libs/zeta, which comes after
    // it, isn't reported with it.
    let zeta = iri("zeta-library");
    let mut operations = Vec::new();
    for root in [".", "apps/test-rig"] {
        operations.extend([
            json!({"op": "append", "path": ["closures", root, "bindings"],
                   "value": {"iri": zeta, "kind": "live", "origin": {"path": "libs/zeta"}}}),
            json!({"op": "set", "path": ["closures", root, "packages", zeta],
                   "value": {"kind": "live", "origin": {"path": "libs/zeta"}, "source": "binding"}}),
            json!({"op": "set", "path": ["closures", root, "trees", "libs/zeta"],
                   "value": {"usages": [], "version": "0.1.0"}}),
            json!({"op": "append", "path": ["closures", root, "trees", root, "usages"],
                   "value": {"resource": zeta, "result": "unconstrained"}}),
        ]);
    }
    operations.push(json!({"op": "set",
        "path": ["closures", "apps/test-rig", "trees", "libs/component-library", "usages", 0],
        "value": {"resource": iri("units-library"), "result": "unsupported",
                  "versionConstraint": "^0.1.0"}}));
    assert_eq!(
        patched_errors("override-two-roots", Value::Array(operations)),
        sorted(&[(
            "inconsistent-tree",
            "/closures/apps~1test-rig/trees/libs~1component-library"
        )])
    );
}

#[test]
fn a_version_is_compared_with_the_first_version_not_the_first_tree() {
    // Without apps/test-rig, and with apps/vehicle renamed to sort last, libs/shared's own
    // closure is the first with its tree. It records no version, so zz/vehicle's version has
    // nothing to differ from.
    patched_lock(
        "multi-root",
        json!([
            {"op": "remove", "path": ["closures", "apps/test-rig"]},
            {"op": "rename", "path": ["closures", "apps/vehicle"], "to": "zz/vehicle"},
            {"op": "rename", "path": ["closures", "zz/vehicle", "trees", "apps/vehicle"],
             "to": "zz/vehicle"},
        ]),
    );
}

#[test]
fn a_graph_error_stops_the_closure_rules() {
    // apps/vehicle's copy of libs/shared differs, but that isn't reported while apps/test-rig
    // has a graph error.
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                {"op": "set", "path": ["closures", "apps/test-rig", "overrides"], "value": []},
                {"op": "set",
                 "path": ["closures", "apps/vehicle", "trees", "libs/shared", "usages", 0,
                          "versionConstraint"],
                 "value": "^1.2.0"},
            ]),
        ),
        sorted(&[(
            "inconsistent-result",
            "/closures/apps~1test-rig/trees/apps~1test-rig/usages/0/result"
        )])
    );
}

#[test]
fn a_later_closure_is_compared_with_the_first_not_with_a_different_one_between() {
    // apps/vehicle differs from apps/test-rig. libs/shared agrees with apps/test-rig, so it isn't
    // reported, though it differs from apps/vehicle.
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([{"op": "set",
                    "path": ["closures", "apps/vehicle", "trees", "libs/shared", "usages", 0,
                             "versionConstraint"],
                    "value": "^1.2.0"}]),
        ),
        sorted(&[(
            "inconsistent-tree",
            "/closures/apps~1vehicle/trees/libs~1shared"
        )])
    );
}

#[test]
fn a_captured_package_from_the_same_binding_has_the_same_usages() {
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([{"op": "append",
                    "path": ["closures", "apps/vehicle", "packages",
                             "https://example.invalid/libs/gauge.kpar", "usages"],
                    "value": {"resource": "https://example.invalid/libs/shared.kpar",
                              "result": "satisfied", "versionConstraint": "2.0.0"}}]),
        ),
        sorted(&[(
            "inconsistent-closures",
            "/closures/apps~1vehicle/packages/https:~1~1example.invalid~1libs~1gauge.kpar"
        )])
    );
}

#[test]
fn a_provided_package_from_another_selection_may_differ() {
    patched_lock(
        "multi-root",
        json!([
            other_selection("libs/shared"),
            other_semantic_digest("libs/shared")
        ]),
    );
}

#[test]
fn a_package_is_compared_with_the_first_closure_with_the_same_input() {
    // apps/test-rig has another selection, so apps/vehicle is the first with the selection
    // libs/shared has. libs/shared differs from apps/vehicle, though it agrees with apps/test-rig.
    assert_eq!(
        patched_errors(
            "multi-root",
            json!([
                other_selection("apps/test-rig"),
                other_semantic_digest("apps/test-rig"),
                other_semantic_digest("libs/shared"),
            ]),
        ),
        sorted(&[(
            "inconsistent-closures",
            "/closures/libs~1shared/packages/https:~1~1www.omg.org~1spec~1KerML~120250201~1Semantic-Library.kpar"
        )])
    );
}

#[test]
fn a_package_from_a_binding_is_not_compared_with_one_from_a_provider_set() {
    // In libs/shared the package comes from a binding to the same archive, with another digest.
    // The other closures still have it from the same selection libs/shared records.
    patched_lock(
        "multi-root",
        json!([
            {"op": "set", "path": semantic_library_path("libs/shared", "source"),
             "value": "binding"},
            {"op": "set", "path": semantic_library_path("libs/shared", "usages"), "value": []},
            other_semantic_digest("libs/shared"),
            {"op": "append", "path": ["closures", "libs/shared", "bindings"],
             "value": {"iri": SEMANTIC_LIBRARY,
                       "origin": {"archive": {
                           "sha256": "0000000000000000000000000000000000000000000000000000000000000001",
                           "url": "https://example.invalid/stdlib/Kernel_Semantic_Library-1.1.0-dev.20260501.kpar"}}}},
        ]),
    );
}

// ---- writing

#[test]
fn overrides_usages_and_bindings_are_written_in_order() {
    // lock.md section 9: overrides sort by `usedBy`, then `iri`. No valid vector has more than one
    // override, so this lock has three, all applied, read in reverse order. Root `.` overrides its
    // usages of A and C, and the live package B overrides its usage of A. Its usages and bindings
    // are reversed too.
    const A: &str = "https://example.invalid/a.kpar";
    const B: &str = "https://example.invalid/b.kpar";
    const C: &str = "https://example.invalid/c.kpar";
    let overridden =
        |iri: &str| json!({"resource": iri, "versionConstraint": "1.0.0", "result": "overridden"});
    let captured = |path: &str| {
        json!({
            "kind": "captured",
            "source": "binding",
            "origin": {"path": path},
            "version": "2.0.0",
            "digest": {
                "format": "included-tree-v1",
                "policy": "default-v1",
                "algorithm": "sha256",
                "value": "0".repeat(64),
            },
            "usages": [],
        })
    };
    let override_for = |used_by: &str, iri: &str| {
        json!({
            "usedBy": used_by,
            "iri": iri,
            "constraint": "1.0.0",
            "accept": "2.0.0",
            "reason": "Tested together.",
        })
    };
    let document = json!({
        "format": "project-lock-v1",
        "closures": {
            ".": {
                "trees": {
                    ".": {
                        "usages": [
                            overridden(C),
                            overridden(A),
                            {"resource": B, "result": "unconstrained"},
                        ],
                    },
                    "libs/b": {"usages": [overridden(A)], "version": "0.1.0"},
                },
                "packages": {
                    A: captured("vendor/a"),
                    B: {"kind": "live", "source": "binding", "origin": {"path": "libs/b"}},
                    C: captured("vendor/c"),
                },
                "bindings": [
                    {"iri": C, "kind": "captured", "origin": {"path": "vendor/c"}},
                    {"iri": B, "kind": "live", "origin": {"path": "libs/b"}},
                    {"iri": A, "kind": "captured", "origin": {"path": "vendor/a"}},
                ],
                "overrides": [override_for(B, A), override_for(".", C), override_for(".", A)],
                "providerSet": null,
            },
        },
    });
    let lock = read(serde_json::to_string_pretty(&document).unwrap().as_bytes()).unwrap();

    let written: Value = serde_json::from_str(&write_lock(&lock)).unwrap();
    let closure = &written["closures"]["."];
    let texts = |array: &Value, field: &str| -> Vec<String> {
        array
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item[field].as_str().unwrap().to_owned())
            .collect()
    };
    let overrides: Vec<(String, String)> = texts(&closure["overrides"], "usedBy")
        .into_iter()
        .zip(texts(&closure["overrides"], "iri"))
        .collect();
    let expected = [(".", A), (".", C), (B, A)].map(|(u, i)| (u.to_owned(), i.to_owned()));
    assert_eq!(overrides, expected);
    assert_eq!(
        texts(&closure["trees"]["."]["usages"], "resource"),
        [A, B, C]
    );
    assert_eq!(texts(&closure["bindings"], "iri"), [A, B, C]);
}

// ---- reading from a file
//
// `read_lock_file` shares its reading with the sources file and provider-set description, which
// tests/sources.rs covers in full: links, pipes, devices and huge files. These check that the lock
// is wired to it.

/// Limits with `max_bytes` and the default depth.
fn max_bytes(max_bytes: usize) -> JsonLimits {
    JsonLimits {
        max_bytes,
        ..JsonLimits::default()
    }
}

#[test]
fn a_lock_is_read_from_its_path() {
    let path = fixture("lock/valid/multi-root.project-lock.json");
    assert_eq!(
        read_lock_file(&path, JsonLimits::default()).unwrap(),
        read(valid_text("multi-root").as_bytes()).unwrap()
    );
}

#[test]
fn a_missing_lock_is_an_io_error_that_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-lock.json");
    let result = read_lock_file(&path, JsonLimits::default());
    let message = result.as_ref().unwrap_err().to_string();
    assert_eq!(message, format!("cannot read {}", path.display()));
    assert_eq!(io_error(result, &path).kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_directory_is_not_read_as_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-lock.json");
    fs::create_dir(&path).unwrap();
    io_error(read_lock_file(&path, JsonLimits::default()), &path);
}

#[test]
fn an_invalid_lock_names_its_file_and_carries_every_error_as_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-lock.json");
    let text = patched_text(
        "minimal",
        &json!([{"op": "set", "path": ["closures"], "value": {}}]),
    );
    fs::write(&path, text).unwrap();

    let result = read_lock_file(&path, JsonLimits::default());
    let error = result.as_ref().unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("invalid file {}", path.display())
    );
    let source = error.source().unwrap();
    assert!(source.downcast_ref::<InvalidDocument>().is_some());
    assert_eq!(
        file_errors(result, &path),
        sorted(&[("invalid-value", "/closures")])
    );
}

#[test]
fn a_lock_of_exactly_max_json_bytes_is_read_and_one_byte_more_is_not() {
    let path = fixture("lock/valid/minimal.project-lock.json");
    let size = usize::try_from(fs::metadata(&path).unwrap().len()).unwrap();
    assert!(read_lock_file(&path, max_bytes(size)).is_ok());
    assert_eq!(
        file_errors(read_lock_file(&path, max_bytes(size - 1)), &path),
        sorted(&[("resource-limit:maxJsonBytes", "")])
    );
}

// ---- the lock file of a workspace
//
// `read_lock_in` gives the states of modes.md section 4. `write_lock_file` writes the lock
// atomically and never through a link (safety.md section 3), and leaves an unchanged lock alone.

/// The lock file of `workspace`.
fn lock_path(workspace: &std::path::Path) -> std::path::PathBuf {
    workspace.join(".project-lock.json")
}

/// Reads the lock file of `workspace` with the default limits.
fn read_in(workspace: &std::path::Path) -> Result<LockFile, LockFileError> {
    read_lock_in(workspace, JsonLimits::default())
}

/// Writes `lock` as the lock file of `workspace` with the default limits.
fn write_in(workspace: &std::path::Path, lock: &Lock) -> Result<bool, LockFileError> {
    write_lock_file(workspace, lock, JsonLimits::default())
}

/// The valid lock named `name`.
fn valid_lock(name: &str) -> Lock {
    read(valid_text(name).as_bytes()).unwrap()
}

/// The names of the entries of `dir`, sorted.
fn entries(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_workspace_without_a_lock_file_has_an_absent_lock() {
    let workspace = tempfile::tempdir().unwrap();
    assert_eq!(read_in(workspace.path()).unwrap(), LockFile::Absent);
}

#[test]
fn a_valid_lock_file_is_read_as_its_lock() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(lock_path(workspace.path()), valid_text("multi-root")).unwrap();
    assert_eq!(
        read_in(workspace.path()).unwrap(),
        LockFile::Valid(valid_lock("multi-root"))
    );
}

#[test]
fn an_unknown_format_is_unsupported_not_invalid() {
    let workspace = tempfile::tempdir().unwrap();
    let text = patched_text(
        "minimal",
        &json!([{"op": "set", "path": ["format"], "value": "project-lock-v2"}]),
    );
    fs::write(lock_path(workspace.path()), &text).unwrap();
    match read_in(workspace.path()).unwrap() {
        LockFile::Unsupported(invalid) => {
            assert_eq!(
                errors::<()>(Err(invalid)),
                sorted(&[("unsupported-format", "")])
            );
        }
        other => panic!("not unsupported: {other:?}"),
    }
}

#[test]
fn a_lock_failing_validation_is_invalid() {
    let workspace = tempfile::tempdir().unwrap();
    let text = patched_text(
        "minimal",
        &json!([{"op": "set", "path": ["closures"], "value": {}}]),
    );
    fs::write(lock_path(workspace.path()), &text).unwrap();
    match read_in(workspace.path()).unwrap() {
        LockFile::Invalid(invalid) => {
            assert_eq!(
                errors::<()>(Err(invalid)),
                sorted(&[("invalid-value", "/closures")])
            );
        }
        other => panic!("not invalid: {other:?}"),
    }
}

#[test]
fn a_lock_file_that_is_not_json_is_invalid() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(lock_path(workspace.path()), "old\n").unwrap();
    assert!(matches!(
        read_in(workspace.path()).unwrap(),
        LockFile::Invalid(_)
    ));
}

#[test]
fn a_directory_at_the_lock_path_is_an_io_error_that_names_it() {
    let workspace = tempfile::tempdir().unwrap();
    let path = lock_path(workspace.path());
    fs::create_dir(&path).unwrap();
    match read_in(workspace.path()) {
        Err(LockFileError::Io { path: found, .. }) => assert_eq!(found, path),
        other => panic!("not an I/O error: {other:?}"),
    }
}

#[test]
fn a_written_lock_is_read_back_as_the_same_lock() {
    let workspace = tempfile::tempdir().unwrap();
    let lock = valid_lock("multi-root");
    assert!(write_in(workspace.path(), &lock).unwrap());
    assert_eq!(
        fs::read_to_string(lock_path(workspace.path())).unwrap(),
        write_lock(&lock)
    );
    assert_eq!(read_in(workspace.path()).unwrap(), LockFile::Valid(lock));
}

#[test]
fn writing_replaces_a_different_lock_and_leaves_no_temporary_file() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(lock_path(workspace.path()), valid_text("minimal")).unwrap();
    let lock = valid_lock("multi-root");
    assert!(write_in(workspace.path(), &lock).unwrap());
    assert_eq!(
        fs::read_to_string(lock_path(workspace.path())).unwrap(),
        write_lock(&lock)
    );
    assert_eq!(entries(workspace.path()), [".project-lock.json"]);
}

#[test]
fn writing_over_a_lock_file_that_is_not_json_replaces_it() {
    // modes.md section 4: an invalid lock is replaced by the one resolved from scratch.
    let workspace = tempfile::tempdir().unwrap();
    fs::write(lock_path(workspace.path()), "old\n").unwrap();
    let lock = valid_lock("minimal");
    assert!(write_in(workspace.path(), &lock).unwrap());
    assert_eq!(read_in(workspace.path()).unwrap(), LockFile::Valid(lock));
}

#[test]
fn writing_the_text_already_there_writes_nothing() {
    let workspace = tempfile::tempdir().unwrap();
    let path = lock_path(workspace.path());
    let lock = valid_lock("multi-root");
    fs::write(&path, write_lock(&lock)).unwrap();
    let before = fs::metadata(&path).unwrap();
    assert!(!write_in(workspace.path(), &lock).unwrap());
    let after = fs::metadata(&path).unwrap();
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    #[cfg(unix)]
    {
        // A rename would put a new file there.
        use std::os::unix::fs::MetadataExt;
        assert_eq!(after.ino(), before.ino());
    }
    assert_eq!(entries(workspace.path()), [".project-lock.json"]);
}

#[test]
fn the_same_lock_read_in_another_order_is_the_same_text() {
    // Whether a write is needed depends on the fixed text, not on the order the lock was read in.
    let workspace = tempfile::tempdir().unwrap();
    fs::write(lock_path(workspace.path()), valid_text("multi-root")).unwrap();
    let mut document = valid_document("multi-root");
    assert!(reverse_arrays(&mut document) > 0);
    let reversed = read(serde_json::to_string(&document).unwrap().as_bytes()).unwrap();
    assert!(!write_in(workspace.path(), &reversed).unwrap());
}

#[test]
fn a_directory_at_the_lock_path_is_not_replaced() {
    let workspace = tempfile::tempdir().unwrap();
    let path = lock_path(workspace.path());
    fs::create_dir(&path).unwrap();
    fs::write(path.join("keep.txt"), "keep\n").unwrap();
    match write_in(workspace.path(), &valid_lock("minimal")) {
        Err(LockFileError::Io { path: found, .. }) => assert_eq!(found, path),
        other => panic!("not an I/O error: {other:?}"),
    }
    assert_eq!(fs::read_to_string(path.join("keep.txt")).unwrap(), "keep\n");
    assert_eq!(entries(workspace.path()), [".project-lock.json"]);
}

#[cfg(unix)]
mod lock_file_links {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn a_written_lock_can_be_read_by_everyone_and_run_by_no_one() {
        let workspace = tempfile::tempdir().unwrap();
        assert!(write_in(workspace.path(), &valid_lock("minimal")).unwrap());
        let mode = fs::metadata(lock_path(workspace.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    #[test]
    fn a_link_at_the_lock_path_is_refused_when_reading() {
        // The lock is a managed path. A read refuses a link the way a write does, so an operation
        // reports it with its code before anything is written.
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("lock.json");
        fs::write(&target, valid_text("minimal")).unwrap();
        let path = lock_path(workspace.path());
        symlink(&target, &path).unwrap();
        match read_in(workspace.path()) {
            Err(LockFileError::ManagedPathIsLink { path: found }) => assert_eq!(found, path),
            other => panic!("not managed-path-is-link: {other:?}"),
        }
    }

    #[test]
    fn a_dangling_link_at_the_lock_path_is_refused_when_reading_not_absent() {
        // Read through the link, a dangling one would look like no lock at all.
        let workspace = tempfile::tempdir().unwrap();
        let path = lock_path(workspace.path());
        symlink(workspace.path().join("elsewhere.json"), &path).unwrap();
        match read_in(workspace.path()) {
            Err(LockFileError::ManagedPathIsLink { path: found }) => assert_eq!(found, path),
            other => panic!("not managed-path-is-link: {other:?}"),
        }
    }

    #[test]
    fn a_link_to_the_same_text_is_still_refused() {
        // The link check comes before the comparison, so an unchanged lock behind a link is
        // refused too.
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let lock = valid_lock("minimal");
        let target = outside.path().join("lock.json");
        fs::write(&target, write_lock(&lock)).unwrap();
        let path = lock_path(workspace.path());
        symlink(&target, &path).unwrap();
        match write_in(workspace.path(), &lock) {
            Err(LockFileError::ManagedPathIsLink { path: found }) => assert_eq!(found, path),
            other => panic!("not managed-path-is-link: {other:?}"),
        }
    }

    /// Everything below `dir`, keyed by its path relative to `dir`. A file maps to its bytes, a
    /// link to its target, and a directory to nothing. Links are not followed.
    fn snapshot(dir: &std::path::Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in fs::read_dir(&current).unwrap() {
                let path = entry.unwrap().path();
                let kind = fs::symlink_metadata(&path).unwrap().file_type();
                let contents = if kind.is_symlink() {
                    fs::read_link(&path)
                        .unwrap()
                        .into_os_string()
                        .into_encoded_bytes()
                } else if kind.is_dir() {
                    pending.push(path.clone());
                    Vec::new()
                } else {
                    fs::read(&path).unwrap()
                };
                found.insert(path.strip_prefix(dir).unwrap().to_path_buf(), contents);
            }
        }
        found
    }

    /// Writes each file of `files`, a path mapped to its text, below `base`. `null` is no files.
    fn write_files(base: &std::path::Path, files: &Value) {
        for (path, text) in files.as_object().into_iter().flatten() {
            let path = base.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text.as_str().unwrap()).unwrap();
        }
    }

    /// Builds the workspace of a lock-write `links` case and writes the minimal lock into it.
    ///
    /// Links to `outside:` point into a second temporary directory, which must be unchanged
    /// afterwards. A case that succeeds leaves the written lock and no other new file. A refused
    /// case leaves the workspace as it was.
    fn run_write_case(case: &Value) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(case["path"], ".project-lock.json", "{name}");
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write_files(workspace.path(), &case["tree"]);
        write_files(outside.path(), &case["outside"]);
        for (link, target) in case["links"].as_object().into_iter().flatten() {
            let target = match target.as_str().unwrap().split_once(':') {
                Some(("outside", rest)) => outside.path().join(rest),
                _ => panic!("{name}: unknown link target {target}"),
            };
            symlink(target, workspace.path().join(link)).unwrap();
        }

        let lock = valid_lock("minimal");
        let before_outside = snapshot(outside.path());
        let before = snapshot(workspace.path());
        let result = write_in(workspace.path(), &lock);
        assert_eq!(
            snapshot(outside.path()),
            before_outside,
            "{name}: outside changed"
        );
        match case["expected"].as_str().unwrap() {
            "ok" => {
                assert!(result.unwrap(), "{name}");
                let mut expected = before;
                expected.insert(".project-lock.json".into(), write_lock(&lock).into_bytes());
                assert_eq!(snapshot(workspace.path()), expected, "{name}");
            }
            "managed-path-is-link" => {
                match result {
                    Err(LockFileError::ManagedPathIsLink { path }) => {
                        assert_eq!(path, lock_path(workspace.path()), "{name}");
                    }
                    other => panic!("{name}: not managed-path-is-link: {other:?}"),
                }
                assert_eq!(
                    snapshot(workspace.path()),
                    before,
                    "{name}: workspace changed"
                );
            }
            code => panic!("{name}: unknown expected code {code}"),
        }
    }

    #[test]
    fn every_write_case_of_the_safety_links_group() {
        let text = fs::read_to_string(fixture("safety/cases.json")).unwrap();
        let vectors: Value = serde_json::from_str(&text).unwrap();
        let cases: Vec<&Value> = vectors["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case["op"] == "write")
            .collect();
        assert_eq!(cases.len(), 3);
        for case in cases {
            run_write_case(case);
        }
    }
}
