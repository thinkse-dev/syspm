//! Verification of captured packages (docs/specs/freshness.md section 5), checked against the
//! vectors in tests/fixtures/freshness/.
//!
//! For each case, a store is filled from the `before` state with `capture`, following the case's
//! lock in tests/fixtures/lock/freshness-locks/: a path package from its directory, and a Git
//! package from its stored content. The case's `after.objects` edits are then
//! made to the stored objects, and the `after` state is written as the workspace being checked.

mod common;

use common::{
    file_bytes, fixture, freshness_base, object_directory, patched, read_vectors, write_workspace,
    write_workspace_as_written,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use syspm_core::{
    ContentDigest, JsonLimits, Lock, ObjectResult, OriginResult, Package, ResolvedOrigin,
    StoreError, Verification, VerifyError, capture, read_lock, read_lock_file, verify_captured,
};
use tempfile::TempDir;

/// The lock for the `before` state of the freshness case `name`.
fn case_lock(name: &str) -> Lock {
    let path = fixture(&format!("lock/freshness-locks/{name}.json"));
    read_lock_file(&path, JsonLimits::default()).unwrap()
}

/// The freshness case `name`.
fn case(name: &str) -> Value {
    let cases = read_vectors("freshness/cases.json");
    cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no freshness case {name}"))
        .clone()
}

/// The origin and digest of every captured or provided package in `lock`, keyed by IRI.
fn captured(lock: &Lock) -> BTreeMap<String, (ResolvedOrigin, ContentDigest)> {
    let mut out = BTreeMap::new();
    for closure in lock.closures().values() {
        for (iri, package) in &closure.packages {
            match package {
                Package::Captured { origin, digest, .. }
                | Package::Provided { origin, digest, .. } => {
                    out.insert(iri.clone(), (origin.clone(), digest.clone()));
                }
                Package::Live { .. } => {}
            }
        }
    }
    out
}

/// The directory of the stored object for `digest`.
fn object(store: &Path, digest: &ContentDigest) -> PathBuf {
    store.join("sha256").join(&digest.sha256)
}

/// A workspace being checked, the store filled from its `before` state, and the lock.
struct Setup {
    workspace: TempDir,
    store: TempDir,
    lock: Lock,
}

/// Builds the store from the case's `before` state, makes its `after.objects` edits to the stored
/// objects, and writes its `after` state as the workspace.
fn setup(case: &Value) -> Setup {
    let name = case["name"].as_str().unwrap();
    let none = json!({});
    let before = patched(&freshness_base(), case.get("before").unwrap_or(&none));
    let after = patched(&before, case.get("after").unwrap_or(&none));
    let lock = case_lock(name);

    let source = tempfile::tempdir().unwrap();
    write_workspace(&before, source.path());
    let store = tempfile::tempdir().unwrap();
    let packages = captured(&lock);
    for (iri, (origin, digest)) in &packages {
        let from = match origin {
            ResolvedOrigin::Path(path) => source.path().join(path),
            ResolvedOrigin::Git(_) => source.path().join(object_directory(iri)),
            ResolvedOrigin::Archive(_) => panic!("{name}: no case has an archive"),
        };
        capture(store.path(), &from, digest, JsonLimits::default())
            .unwrap_or_else(|e| panic!("{name}: capturing {iri}: {e:?}"));
    }

    let edits = after_objects(case);
    for (iri, files) in &edits {
        let (_, digest) = &packages[iri.as_str()];
        let dir = object(store.path(), digest);
        if files.is_null() {
            fs::remove_dir_all(&dir).unwrap();
            continue;
        }
        for (path, file) in files.as_object().unwrap() {
            let full = dir.join(path);
            if file.is_null() {
                fs::remove_file(full).unwrap();
            } else {
                fs::create_dir_all(full.parent().unwrap()).unwrap();
                fs::write(full, file_bytes(file)).unwrap();
            }
        }
    }

    let workspace = tempfile::tempdir().unwrap();
    write_workspace_as_written(&after, workspace.path());
    Setup {
        workspace,
        store,
        lock,
    }
}

/// The case's edits to stored objects, keyed by IRI. Each object is edited once, even when
/// several closures record it.
fn after_objects(case: &Value) -> Map<String, Value> {
    case.get("after")
        .and_then(|after| after.get("objects"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// Verifies the captured packages of the setup's lock.
fn verify(setup: &Setup) -> Result<BTreeMap<String, BTreeMap<String, Verification>>, VerifyError> {
    verify_captured(
        setup.workspace.path(),
        setup.store.path(),
        &setup.lock,
        JsonLimits::default(),
    )
}

/// One package's results as the vectors write them.
fn verification_json(v: &Verification) -> Value {
    let mut out = json!({"object": v.object.kind(), "origin": v.origin.kind()});
    if let ObjectResult::ContentChanged {
        version_unchanged, ..
    } = &v.object
    {
        out["version"] = Value::from(if *version_unchanged {
            "unchanged"
        } else {
            "changed"
        });
    }
    out
}

/// Every closure's results as the vectors write them.
fn results_json(results: &BTreeMap<String, BTreeMap<String, Verification>>) -> Value {
    let mut out = json!({});
    for (root, packages) in results {
        for (iri, v) in packages {
            out[root.as_str()][iri.as_str()] = verification_json(v);
        }
    }
    out
}

#[test]
fn each_freshness_case_gives_its_verification_results() {
    let cases = read_vectors("freshness/cases.json");
    let mut failures = Vec::new();
    let mut checked = 0;
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let expected = case["expected"]
            .get("verification")
            .unwrap_or(&cases["defaults"]["verification"]);
        checked += 1;

        // With no lock, nothing is verified.
        if case.get("after").and_then(|a| a.get("lock")) == Some(&json!("absent")) {
            assert_eq!(expected, &json!({}), "{name}");
            continue;
        }

        let got = match verify(&setup(case)) {
            Ok(results) => results_json(&results),
            Err(error) => {
                failures.push(format!("{name}: {error:?}"));
                continue;
            }
        };
        if &got != expected {
            failures.push(format!("{name}\n  got      {got}\n  expected {expected}"));
        }
    }
    assert_eq!(checked, 50, "tests/fixtures/freshness/README.md counts 50");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The result for `iri` in root `.` when the freshness case `name` is verified.
fn verified(name: &str, iri: &str) -> Value {
    let results = verify(&setup(&case(name))).unwrap();
    verification_json(&results["."][iri])
}

#[test]
fn edits_that_keep_the_version_are_reported() {
    // A captured package's source is edited and its version kept. The stored object is still what
    // the lock records, and the edit is reported so that it can be refreshed.
    assert_eq!(
        verified("captured-source-edited", UNITS),
        json!({"object": "verified", "origin": "source-changed"})
    );
    // A stored copy is edited and its version kept. That is an integrity failure.
    assert_eq!(
        verified("captured-object-corrupted", GAUGE),
        json!({"object": "content-changed", "version": "unchanged", "origin": "immutable"})
    );
}

const UNITS: &str = "https://example.invalid/syspm-experiment/units-library.kpar";
const GAUGE: &str = "https://example.invalid/syspm-experiment/gauge-library.kpar";
/// An IRI no case uses, for a second package at units-library's path.
const UNITS_COPY: &str = "https://example.invalid/syspm-experiment/units-copy.kpar";

/// The base state's workspace and filled store, with nothing changed.
fn unchanged() -> Setup {
    setup(&case("unchanged"))
}

/// The stored object of `iri` in `setup`.
fn object_of(setup: &Setup, iri: &str) -> PathBuf {
    let (_, digest) = &captured(&setup.lock)[iri];
    object(setup.store.path(), digest)
}

#[test]
fn every_captured_package_is_verified_and_no_live_one() {
    let setup = unchanged();
    let results = verify(&setup).unwrap();
    let packages: Vec<&String> = results["."].keys().collect();
    assert_eq!(packages, [GAUGE, UNITS], "live packages are not verified");
    assert_eq!(results["."][UNITS].object, ObjectResult::Verified);
    assert_eq!(results["."][UNITS].origin, OriginResult::SourceUnchanged);
    assert_eq!(results["."][GAUGE].origin, OriginResult::Immutable);
}

#[test]
fn an_object_with_another_version_is_content_changed_with_the_version_changed() {
    let setup = unchanged();
    let manifest = object_of(&setup, UNITS).join(".project.json");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("\"0.1.0\"", "\"0.1.1\"")).unwrap();

    let results = verify(&setup).unwrap();
    let ObjectResult::ContentChanged {
        found,
        version_unchanged,
    } = &results["."][UNITS].object
    else {
        panic!(
            "expected content-changed, got {:?}",
            results["."][UNITS].object
        );
    };
    assert!(!version_unchanged);
    assert_ne!(found, &captured(&setup.lock)[UNITS].1);
}

#[test]
fn an_object_whose_manifest_does_not_read_has_its_version_changed() {
    let setup = unchanged();
    fs::write(object_of(&setup, UNITS).join(".project.json"), "{").unwrap();
    let results = verify(&setup).unwrap();
    assert!(matches!(
        results["."][UNITS].object,
        ObjectResult::ContentChanged {
            version_unchanged: false,
            ..
        }
    ));
}

#[test]
fn a_source_whose_manifest_does_not_read_is_source_changed_not_an_error() {
    let setup = unchanged();
    let manifest = setup
        .workspace
        .path()
        .join("vendor/units-library/.project.json");
    fs::write(manifest, "{").unwrap();
    let results = verify(&setup).unwrap();
    assert!(matches!(
        results["."][UNITS].origin,
        OriginResult::SourceChanged { .. }
    ));
    assert_eq!(results["."][UNITS].object, ObjectResult::Verified);
}

#[test]
fn a_source_with_a_tree_error_reports_its_errors() {
    let setup = setup(&case("source-tree-error"));
    let results = verify(&setup).unwrap();
    let OriginResult::SourceInvalid(errors) = &results["."][UNITS].origin else {
        panic!(
            "expected source-invalid, got {:?}",
            results["."][UNITS].origin
        );
    };
    assert!(!errors.is_empty());
}

#[test]
fn an_object_with_a_tree_error_reports_its_errors() {
    let setup = setup(&case("object-tree-error"));
    let results = verify(&setup).unwrap();
    let ObjectResult::Invalid(errors) = &results["."][UNITS].object else {
        panic!("expected invalid, got {:?}", results["."][UNITS].object);
    };
    assert!(!errors.is_empty());
}

#[test]
fn a_shared_object_gives_the_same_results_in_each_closure() {
    let setup = setup(&case("two-roots-unchanged"));
    let results = verify(&setup).unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results["."][GAUGE], results["apps/test-rig"][GAUGE]);
}

#[test]
fn a_source_two_closures_record_with_different_digests_is_checked_against_each() {
    // After resolving only some roots, two closures can record the same captured path under two
    // IRIs with different digests: the source changed in between (lock.md section 7). Here
    // apps/test-rig gains units-copy at units-library's path, recorded with another digest.
    let mut setup = setup(&case("two-roots-unchanged"));
    let path = fixture("lock/freshness-locks/two-roots-unchanged.json");
    let mut lock: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let rig = &mut lock["closures"]["apps/test-rig"];
    rig["bindings"].as_array_mut().unwrap().push(json!({
        "iri": UNITS_COPY, "kind": "captured", "origin": {"path": "vendor/units-library"},
    }));
    let mut package = rig["packages"][UNITS].clone();
    package["digest"]["value"] = json!("0".repeat(64));
    rig["packages"][UNITS_COPY] = package;
    rig["trees"]["apps/test-rig"]["usages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"resource": UNITS_COPY, "result": "satisfied", "versionConstraint": "0.1.0"}));
    let text = serde_json::to_string(&lock).unwrap();
    setup.lock = read_lock(text.as_bytes(), JsonLimits::default()).unwrap();

    let results = verify(&setup).unwrap();
    let recorded = |root: &str, iri: &str| match &setup.lock.closures()[root].packages[iri] {
        Package::Captured { digest, .. } => digest.clone(),
        other => panic!("{iri} is not captured: {other:?}"),
    };
    assert_eq!(results["."][UNITS].origin, OriginResult::SourceUnchanged);
    assert_eq!(
        results["apps/test-rig"][UNITS].origin,
        OriginResult::SourceUnchanged
    );
    assert_eq!(
        results["apps/test-rig"][UNITS_COPY].origin,
        OriginResult::SourceChanged {
            found: recorded(".", UNITS)
        }
    );
}

#[cfg(unix)]
#[test]
fn a_store_reached_through_a_link_is_refused() {
    let setup = unchanged();
    let objects = setup.store.path().join("sha256");
    fs::rename(&objects, setup.store.path().join("real")).unwrap();
    std::os::unix::fs::symlink("real", &objects).unwrap();
    let error = verify(&setup).unwrap_err();
    assert!(
        matches!(
            error,
            VerifyError::Store(StoreError::ManagedPathIsLink { .. })
        ),
        "{error:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_source_reached_through_a_link_is_refused() {
    let setup = unchanged();
    let vendor = setup.workspace.path().join("vendor");
    fs::rename(&vendor, setup.workspace.path().join("real-vendor")).unwrap();
    std::os::unix::fs::symlink("real-vendor", &vendor).unwrap();
    let error = verify(&setup).unwrap_err();
    let VerifyError::PathThroughLink { path, link } = error else {
        panic!("expected path-through-link, got {error:?}");
    };
    assert_eq!(
        (path.as_str(), link.as_str()),
        ("vendor/units-library", "vendor")
    );
}
