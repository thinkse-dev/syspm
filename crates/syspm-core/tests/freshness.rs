//! Lock freshness (docs/specs/freshness.md sections 3, 4 and 6), checked against the vectors in
//! tests/fixtures/freshness/. Each case's `after` state is written as a workspace and checked
//! against the lock for its `before` state in tests/fixtures/lock/freshness-locks/ (section 9).
//! Verification and labels are checked elsewhere.

mod common;

use common::{
    fixture, freshness_base, patched, read_vectors, write_workspace, write_workspace_as_written,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use syspm_core::{
    Change, FreshnessError, JsonLimits, Lock, ResolveLimits, RootFreshness, UsedBy,
    check_freshness, read_lock_file, resolve,
};

/// The lock for the `before` state of the freshness case `name`.
fn case_lock(name: &str) -> Lock {
    let path = fixture(&format!("lock/freshness-locks/{name}.json"));
    read_lock_file(&path, JsonLimits::default()).unwrap()
}

/// `change` as the vectors write it, with `root` added when the change belongs to a closure.
fn change_json(root: Option<&str>, change: &Change) -> Value {
    let used_by = |u: &UsedBy| Value::from(u.as_str());
    let mut out = match change {
        Change::UsageAdded {
            package,
            iri,
            constraint,
        }
        | Change::UsageRemoved {
            package,
            iri,
            constraint,
        } => json!({"package": used_by(package), "iri": iri, "constraint": constraint}),
        Change::ConstraintChanged {
            package,
            iri,
            from,
            to,
        } => json!({"package": used_by(package), "iri": iri, "from": from, "to": to}),
        Change::VersionChanged { package, from, to } => {
            json!({"package": used_by(package), "from": from, "to": to})
        }
        Change::BindingAdded { iri }
        | Change::BindingRemoved { iri }
        | Change::BindingChanged { iri } => json!({"iri": iri}),
        Change::OverrideAdded { package, iri }
        | Change::OverrideRemoved { package, iri }
        | Change::OverrideChanged { package, iri } => {
            json!({"package": used_by(package), "iri": iri})
        }
        Change::ProviderSetChanged { from, to } => {
            let selection = |s: &Option<_>| {
                s.as_ref().map(|s: &syspm_core::ProviderSetSelection| {
                    json!({"path": s.path, "sha256": s.sha256})
                })
            };
            json!({"from": selection(from), "to": selection(to)})
        }
        Change::RootRemoved { root } => json!({"root": root}),
        Change::UnrecordedOverride { used_by: u, iri } => {
            json!({"usedBy": used_by(u), "iri": iri})
        }
        Change::UnrecordedRootBinding { root, iri } => json!({"root": root, "iri": iri}),
    };
    out["kind"] = Value::from(change.kind());
    if let Some(root) = root {
        out["root"] = Value::from(root);
    }
    out
}

/// `values` as sorted JSON texts, so that lists written in any order compare equal.
fn sorted_texts(values: &[Value]) -> Vec<String> {
    let mut texts: Vec<String> = values.iter().map(Value::to_string).collect();
    texts.sort();
    texts
}

/// The freshness result, changes and errors of checking the workspace at `dir` against `lock`,
/// in the vectors' shape.
fn results(dir: &Path, lock: Option<&Lock>) -> Value {
    match check_freshness(dir, lock, ResolveLimits::default()) {
        Err(error) => {
            let mut found = json!({"kind": error.code()});
            if let FreshnessError::LivePackageMissing { iri, path } = &error {
                found["iri"] = Value::from(iri.as_str());
                let relative = path.strip_prefix(dir).unwrap();
                found["path"] = Value::from(relative.to_str().unwrap());
            }
            json!({"freshness": "error", "changes": [], "errors": [found]})
        }
        Ok(freshness) => {
            let mut changes = Vec::new();
            for (root, result) in freshness.roots() {
                match result {
                    RootFreshness::Fresh => {}
                    // With a lock, a root with no closure is the change `root-added`.
                    RootFreshness::Missing if lock.is_some() => {
                        changes.push(json!({"kind": "root-added", "root": root}));
                    }
                    RootFreshness::Missing => {}
                    RootFreshness::Stale(found) => {
                        assert!(!found.is_empty(), "a stale root names its changes");
                        changes.extend(found.iter().map(|c| change_json(Some(root), c)));
                    }
                }
            }
            changes.extend(freshness.changes().iter().map(|c| change_json(None, c)));
            let state = if lock.is_none() {
                "missing"
            } else if freshness.is_fresh() {
                "fresh"
            } else {
                "stale"
            };
            if lock.is_some() {
                assert_eq!(state == "fresh", changes.is_empty(), "{changes:?}");
            }
            json!({"freshness": state, "changes": changes, "errors": []})
        }
    }
}

#[test]
fn each_freshness_case_gives_its_result_changes_and_errors() {
    let cases = read_vectors("freshness/cases.json");
    let base = freshness_base();
    let mut failures = Vec::new();
    let mut checked = 0;
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let none = json!({});
        let before = patched(&base, case.get("before").unwrap_or(&none));
        let after = patched(&before, case.get("after").unwrap_or(&none));
        let lock = (after.get("lock") != Some(&json!("absent"))).then(|| case_lock(name));

        let dir = tempfile::tempdir().unwrap();
        write_workspace_as_written(&after, dir.path());
        let got = results(dir.path(), lock.as_ref());

        let mut expected = cases["defaults"].clone();
        for (key, value) in case["expected"].as_object().unwrap() {
            expected[key.as_str()] = value.clone();
        }
        for key in ["changes", "errors"] {
            let (got, wanted) = (
                got[key].as_array().unwrap(),
                expected[key].as_array().unwrap(),
            );
            if sorted_texts(got) != sorted_texts(wanted) {
                failures.push(format!(
                    "{name}: {key}\n  got      {got:?}\n  expected {wanted:?}"
                ));
            }
        }
        if got["freshness"] != expected["freshness"] {
            failures.push(format!(
                "{name}: freshness {} expected {}",
                got["freshness"], expected["freshness"]
            ));
        }
        checked += 1;
    }
    assert_eq!(checked, 50, "tests/fixtures/freshness/README.md counts 50");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The base state written as a workspace in `dir`, with the lock for the case `unchanged`.
fn unchanged_workspace(dir: &Path) -> Lock {
    write_workspace_as_written(&freshness_base(), dir);
    case_lock("unchanged")
}

fn error_code(dir: &Path, lock: &Lock) -> &'static str {
    check_freshness(dir, Some(lock), ResolveLimits::default())
        .unwrap_err()
        .code()
}

#[test]
fn moving_the_workspace_keeps_its_lock_fresh() {
    // Every path in a lock is relative to the workspace directory.
    let parent = tempfile::tempdir().unwrap();
    let (from, to) = (parent.path().join("from"), parent.path().join("moved/to"));
    write_workspace(&freshness_base(), &from);
    let lock = Lock::from(resolve(&from, ResolveLimits::default()).unwrap());
    let fresh = |dir: &Path| {
        check_freshness(dir, Some(&lock), ResolveLimits::default())
            .unwrap()
            .is_fresh()
    };
    assert!(fresh(&from));

    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::rename(&from, &to).unwrap();
    assert!(fresh(&to));
}

#[test]
fn changes_in_a_closure_come_in_the_documented_order() {
    // Change: the root's usages, then each package, then overrides, then the selection.
    let cases = read_vectors("freshness/cases.json");
    let case = &cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "override-added-in-closure")
        .unwrap();
    let after = patched(&patched(&freshness_base(), &case["before"]), &case["after"]);
    let dir = tempfile::tempdir().unwrap();
    write_workspace_as_written(&after, dir.path());

    let lock = case_lock("override-added-in-closure");
    let freshness = check_freshness(dir.path(), Some(&lock), ResolveLimits::default()).unwrap();
    let RootFreshness::Stale(changes) = &freshness.roots()["apps/test-rig"] else {
        panic!("apps/test-rig is stale");
    };
    let kinds: Vec<&str> = changes.iter().map(Change::kind).collect();
    assert_eq!(kinds, ["constraint-changed", "override-added"]);
    assert_eq!(freshness.roots()["."], RootFreshness::Fresh);
}

#[test]
fn with_no_lock_every_listed_root_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = freshness_base();
    state["roots"] = json!([".", "libs/component-library"]);
    write_workspace_as_written(&state, dir.path());
    let freshness = check_freshness(dir.path(), None, ResolveLimits::default()).unwrap();
    assert!(!freshness.is_fresh());
    assert!(freshness.changes().is_empty());
    assert_eq!(
        freshness.roots().keys().collect::<Vec<_>>(),
        [".", "libs/component-library"]
    );
    assert!(
        freshness
            .roots()
            .values()
            .all(|r| *r == RootFreshness::Missing)
    );
}

#[test]
fn an_unreadable_or_invalid_sources_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let lock = unchanged_workspace(dir.path());
    fs::write(dir.path().join(".project-sources.json"), "{}").unwrap();
    assert_eq!(error_code(dir.path(), &lock), "invalid-sources");
    fs::remove_file(dir.path().join(".project-sources.json")).unwrap();
    assert_eq!(error_code(dir.path(), &lock), "unreadable-sources");
}

#[test]
fn a_root_without_a_valid_manifest_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let lock = unchanged_workspace(dir.path());
    fs::write(dir.path().join(".project.json"), "{").unwrap();
    assert_eq!(error_code(dir.path(), &lock), "invalid-root-manifest");
    fs::remove_file(dir.path().join(".project.json")).unwrap();
    assert_eq!(error_code(dir.path(), &lock), "invalid-root-manifest");
}

#[test]
fn a_live_package_with_an_invalid_manifest_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let lock = unchanged_workspace(dir.path());
    let manifest = dir.path().join("libs/component-library/.project.json");
    fs::write(&manifest, "{").unwrap();
    assert_eq!(error_code(dir.path(), &lock), "invalid-package-manifest");
}

#[test]
fn a_captured_package_is_never_read() {
    // freshness.md section 3: a captured package's manifest isn't an input, and section 7:
    // freshness reads no captured content. Its source can be unreadable and the lock stays fresh.
    let dir = tempfile::tempdir().unwrap();
    let lock = unchanged_workspace(dir.path());
    let manifest = dir.path().join("vendor/units-library/.project.json");
    fs::write(&manifest, "{").unwrap();
    let freshness = check_freshness(dir.path(), Some(&lock), ResolveLimits::default()).unwrap();
    assert!(freshness.is_fresh());
}

#[cfg(unix)]
#[test]
fn a_live_package_reached_through_a_link_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let lock = unchanged_workspace(dir.path());
    let libs = dir.path().join("libs");
    fs::rename(&libs, dir.path().join("real-libs")).unwrap();
    std::os::unix::fs::symlink("real-libs", &libs).unwrap();
    let error = check_freshness(dir.path(), Some(&lock), ResolveLimits::default()).unwrap_err();
    assert_eq!(error.code(), "path-through-link");
    let FreshnessError::PathThroughLink { path, link } = error else {
        unreachable!()
    };
    assert_eq!(
        (path.as_str(), link.as_str()),
        ("libs/component-library", "libs")
    );
}
