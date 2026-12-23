//! Tests resolving a workspace's path bindings (docs/specs/sources.md section 6). They run the
//! `resolution` group of tests/fixtures/lock/cases.json, each case built on the freshness base
//! state, plus tests for what the vectors don't cover.

mod common;

use common::{freshness_base, patched, resolution_case, resolution_case_names, write_workspace};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use syspm_core::{
    Binding, BindingOrigin, Choice, Closure, Cycle, Difference, IncludedTreeError, InvalidDocument,
    JsonLimits, Override, Package, PathKind, ProviderSetSelection, ReadError, ReadManifestError,
    Resolution, ResolveError, ResolveLimits, ResolvedOrigin, RootBinding, Tree, Usage,
    UsageRequirement, UsageResult, UsedBy, Variant, VersionMismatch, read_included_tree,
    read_sources_file, resolve,
};
use tempfile::TempDir;

/// Cases that need something resolution doesn't have yet, each with the reason.
const SKIPPED: &[(&str, &str)] = &[
    ("unknown-revision", "needs Git"),
    ("unknown-branch", "needs Git"),
];

/// Writes the workspace for resolution case `name` into a new temporary directory and resolves
/// it. Returns the directory, the result and the code the case expects.
fn resolve_case(name: &str) -> (TempDir, Result<Resolution, ResolveError>, String) {
    let (state, expected) = resolution_case(name);
    let dir = tempfile::tempdir().unwrap();
    write_workspace(&state, dir.path());
    let result = resolve(dir.path(), ResolveLimits::default());
    (dir, result, expected)
}

/// The sources file of the workspace at `dir`.
fn sources_file(dir: &Path) -> PathBuf {
    dir.join(".project-sources.json")
}

#[test]
fn every_resolution_case_fails_with_its_code() {
    // Every case runs before any failure is reported, so a single run shows them all.
    let skipped: BTreeSet<&str> = SKIPPED.iter().map(|(name, _)| *name).collect();
    let mut failures = Vec::new();
    for name in resolution_case_names() {
        if skipped.contains(name.as_str()) {
            continue;
        }
        let (_dir, result, expected) = resolve_case(&name);
        match result {
            Ok(_) => failures.push(format!("{name}: resolved, expected {expected}")),
            Err(error) if error.code() != expected => {
                failures.push(format!("{name}: expected {expected}, found {error:?}"));
            }
            Err(_) => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_skipped_case_exists_and_is_skipped_once() {
    let names = resolution_case_names();
    let mut seen = BTreeSet::new();
    for (name, _) in SKIPPED {
        assert!(names.iter().any(|n| n == name), "no resolution case {name}");
        assert!(seen.insert(name), "{name} is skipped twice");
    }
}

#[test]
fn the_harness_writes_a_valid_sources_file_for_every_later_step() {
    for name in resolution_case_names() {
        let (state, expected) = resolution_case(&name);
        if expected == "invalid-sources" {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        write_workspace(&state, dir.path());
        let read = read_sources_file(&sources_file(dir.path()), JsonLimits::default());
        assert!(read.is_ok(), "{name}: {read:?}");
    }
}

#[test]
fn an_invalid_sources_file_is_named_with_its_errors_as_the_source() {
    let (dir, result, _) = resolve_case("invalid-sources");
    let error = result.unwrap_err();
    let path = sources_file(dir.path());
    assert!(
        matches!(&error, ResolveError::InvalidSources { path: p, .. } if *p == path),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        format!("invalid sources file {}", path.display())
    );
    assert!(error.source().unwrap().is::<InvalidDocument>());
}

#[test]
fn a_missing_sources_file_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let error = resolve(dir.path(), ResolveLimits::default()).unwrap_err();
    let path = sources_file(dir.path());
    assert!(
        matches!(&error, ResolveError::UnreadableSources { path: p, .. } if *p == path),
        "{error:?}"
    );
    assert_eq!(error.code(), "unreadable-sources");
    assert_eq!(
        error.to_string(),
        format!("cannot read sources file {}", path.display())
    );
    let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_directory_in_place_of_the_sources_file_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(sources_file(dir.path())).unwrap();
    let error = resolve(dir.path(), ResolveLimits::default()).unwrap_err();
    assert!(
        matches!(error, ResolveError::UnreadableSources { .. }),
        "{error:?}"
    );
    assert_eq!(error.code(), "unreadable-sources");
    let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::InvalidInput);
}

// ---- Steps 2 and 3, beyond the vectors

/// The path of the description the tests below select.
const DESCRIPTION: &str = "providers/test.provider-set.json";

/// The IRI of units-library in the freshness base state, at `vendor/units-library`, version
/// `0.1.0`, with no usages.
const UNITS: &str = "https://example.invalid/syspm-experiment/units-library.kpar";

/// The SHA-256 of `bytes`, as 64 lowercase hexadecimal digits.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The digest value [`entry`] writes. [`resolve_state`] replaces it with the digest of the
/// entry's content (see [`with_entry_digests`]).
fn digest_to_fill_in() -> String {
    "0".repeat(64)
}

/// A provider-set entry for `iri`, at `origin` with `version`, and the digest
/// [`digest_to_fill_in`].
fn entry(iri: &str, origin: Value, version: &str) -> Value {
    json!({
        "digest": {
            "algorithm": "sha256",
            "format": "included-tree-v1",
            "policy": "default-v1",
            "value": digest_to_fill_in(),
        },
        "iri": iri,
        "origin": origin,
        "version": version,
    })
}

/// A `provider-set-v1` description with `entries`.
fn description_of(entries: &[Value]) -> String {
    let set = json!({"format": "provider-set-v1", "name": "Test set", "provides": entries});
    serde_json::to_string_pretty(&set).unwrap() + "\n"
}

/// A `provider-set-v1` description with one entry for units-library, at `origin` with `version`.
fn description(origin: Value, version: &str) -> String {
    description_of(&[entry(UNITS, origin, version)])
}

/// The freshness base state with `text` at [`DESCRIPTION`], selected by the workspace with
/// `sha256`.
fn selecting(text: &str, sha256: &str) -> Value {
    let mut tree = serde_json::Map::new();
    tree.insert(DESCRIPTION.to_owned(), Value::from(text));
    let edits = json!({
        "tree": tree,
        "provider_set": {"path": DESCRIPTION, "sha256": sha256},
    });
    patched(&freshness_base(), &edits)
}

/// The freshness base state with `text` at [`DESCRIPTION`], selected with its own SHA-256.
fn selecting_valid(text: &str) -> Value {
    selecting(text, &sha256_hex(text.as_bytes()))
}

/// The default limits, with `json` for the files read.
fn with_json(json: JsonLimits) -> ResolveLimits {
    ResolveLimits {
        json,
        ..ResolveLimits::default()
    }
}

/// `state` with the real digest in place of each [`digest_to_fill_in`] in a selected description,
/// and the new SHA-256 in each selection of a description that changes.
///
/// Most tests build a description before they edit the content it names, so they can't give its
/// digest themselves. A description is left as written when a selection of it has another
/// SHA-256 or it doesn't parse. An entry is left as written when its origin isn't a path or its
/// content has no digest. So a test of those failures sees exactly what it wrote.
fn with_entry_digests(state: &Value) -> Value {
    let mut state = state.clone();
    let dir = tempfile::tempdir().unwrap();
    write_workspace(&state, dir.path());
    let mut selections = vec![state["provider_set"].clone()];
    if let Some(entries) = state.get("root_provider_sets").and_then(Value::as_array) {
        selections.extend(entries.iter().map(|e| e["providerSet"].clone()));
    }
    let paths: BTreeSet<String> = selections
        .iter()
        .filter_map(|s| s.get("path")?.as_str().map(str::to_owned))
        .collect();
    for path in paths {
        let Some(text) = state["tree"][path.as_str()].as_str().map(str::to_owned) else {
            continue;
        };
        let sha256 = sha256_hex(text.as_bytes());
        let selects_it = |s: &Value| s.get("path").is_some_and(|p| *p == path.as_str());
        if selections
            .iter()
            .any(|s| selects_it(s) && s["sha256"] != sha256.as_str())
        {
            continue;
        }
        let Ok(mut set) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let Some(entries) = set.get_mut("provides").and_then(Value::as_array_mut) else {
            continue;
        };
        let mut changed = false;
        for entry in entries {
            let Some(at) = entry["origin"]["path"].as_str() else {
                continue;
            };
            if entry["digest"]["value"] != digest_to_fill_in().as_str() {
                continue;
            }
            if let Ok(tree) = read_included_tree(&dir.path().join(at), JsonLimits::default()) {
                entry["digest"]["value"] = Value::from(tree.digest.sha256);
                changed = true;
            }
        }
        if !changed {
            continue;
        }
        let text = serde_json::to_string_pretty(&set).unwrap() + "\n";
        let new_sha256 = sha256_hex(text.as_bytes());
        state["tree"][path.as_str()] = Value::from(text);
        if selects_it(&state["provider_set"]) {
            state["provider_set"]["sha256"] = Value::from(new_sha256.as_str());
        }
        if let Some(entries) = state
            .get_mut("root_provider_sets")
            .and_then(Value::as_array_mut)
        {
            for entry in entries.iter_mut().filter(|e| selects_it(&e["providerSet"])) {
                entry["providerSet"]["sha256"] = Value::from(new_sha256.as_str());
            }
        }
    }
    state
}

/// Writes `state` into a new temporary directory, with the digests of [`with_entry_digests`], and
/// resolves it with `limits`.
fn resolve_state(
    state: &Value,
    limits: ResolveLimits,
) -> (TempDir, Result<Resolution, ResolveError>) {
    let state = with_entry_digests(state);
    let dir = tempfile::tempdir().unwrap();
    write_workspace(&state, dir.path());
    let result = resolve(dir.path(), limits);
    (dir, result)
}

#[test]
fn an_entry_whose_content_has_another_version_is_a_content_mismatch() {
    let text = description(json!({"path": "vendor/units-library"}), "0.2.0");
    let (dir, result) = resolve_state(&selecting_valid(&text), ResolveLimits::default());
    let error = result.unwrap_err();
    assert_eq!(error.code(), "provider-set-content-mismatch");
    match error {
        ResolveError::ProviderSetVersionMismatch {
            path,
            iri,
            declared,
            found,
        } => {
            assert_eq!(path, dir.path().join(DESCRIPTION));
            assert_eq!(iri, UNITS);
            assert_eq!(declared, "0.2.0");
            assert_eq!(found, "0.1.0");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_directory_in_place_of_a_description_is_missing() {
    let state = selecting("", &"0".repeat(64));
    let dir = tempfile::tempdir().unwrap();
    write_workspace(&state, dir.path());
    let path = dir.path().join(DESCRIPTION);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let error = resolve(dir.path(), ResolveLimits::default()).unwrap_err();
    assert!(
        matches!(&error, ResolveError::ProviderSetMissing { path: p, .. } if *p == path),
        "{error:?}"
    );
    assert_eq!(error.code(), "provider-set-missing");
    assert_eq!(
        error.to_string(),
        format!(
            "provider-set description {} is missing or not a regular file",
            path.display()
        )
    );
    let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::InvalidInput);
}

/// The path and IRI of a `provider-set-content-unavailable` error. Panics, showing `result`, if it
/// is anything else.
fn content_unavailable(result: Result<Resolution, ResolveError>) -> (PathBuf, String) {
    match result {
        Err(ResolveError::ProviderSetContentUnavailable { path, iri, .. }) => (path, iri),
        other => panic!("not provider-set-content-unavailable: {other:?}"),
    }
}

#[test]
fn an_entry_with_a_git_or_archive_origin_is_unavailable() {
    let origins = [
        json!({"git": {
            "commit": "cc80556a19737542fbd7144be60dce1fd943e0ca",
            "subdirectory": "libs/units-library",
            "url": "https://example.invalid/upstream.git",
        }}),
        json!({"archive": {
            "sha256": "0".repeat(64),
            "url": "https://example.invalid/units-library.kpar",
        }}),
    ];
    for origin in origins {
        let text = description(origin.clone(), "0.1.0");
        let (dir, result) = resolve_state(&selecting_valid(&text), ResolveLimits::default());
        let error = result.unwrap_err();
        assert_eq!(error.code(), "provider-set-content-unavailable", "{origin}");
        let path = dir.path().join(DESCRIPTION);
        assert_eq!(
            error.to_string(),
            format!(
                "cannot obtain the content of {UNITS} in provider-set description {}",
                path.display()
            )
        );
        assert_eq!(content_unavailable(Err(error)), (path, UNITS.to_owned()));
    }
}

#[test]
fn an_entry_whose_path_holds_no_project_is_unavailable() {
    let text = description(json!({"path": "vendor/no-such-library"}), "0.1.0");
    let (dir, result) = resolve_state(&selecting_valid(&text), ResolveLimits::default());
    let expected = (dir.path().join(DESCRIPTION), UNITS.to_owned());
    assert_eq!(content_unavailable(result), expected);
}

#[test]
fn an_entry_whose_manifest_is_invalid_is_invalid_content() {
    let text = description(json!({"path": "vendor/units-library"}), "0.1.0");
    let edits = json!({"tree": {"vendor/units-library/.project.json": "not JSON\n"}});
    let state = patched(&selecting_valid(&text), &edits);
    let (dir, result) = resolve_state(&state, ResolveLimits::default());
    let error = result.unwrap_err();
    assert_eq!(error.code(), "provider-set-content-invalid");
    let description = dir.path().join(DESCRIPTION);
    assert_eq!(
        error.to_string(),
        format!(
            "invalid project manifest for {UNITS} in provider-set description {}",
            description.display()
        )
    );
    assert!(error.source().unwrap().is::<ReadManifestError>());
    match error {
        ResolveError::ProviderSetContentInvalid { path, iri, .. } => {
            assert_eq!(path, description);
            assert_eq!(iri, UNITS);
        }
        other => panic!("{other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_description_that_cannot_be_read_is_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    let text = description(json!({"path": "vendor/units-library"}), "0.1.0");
    let dir = tempfile::tempdir().unwrap();
    write_workspace(&selecting_valid(&text), dir.path());
    let path = dir.path().join(DESCRIPTION);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_ok() {
        return; // Running as root: permissions are not enforced.
    }
    let error = resolve(dir.path(), ResolveLimits::default()).unwrap_err();
    assert!(
        matches!(&error, ResolveError::UnreadableProviderSet { path: p, .. } if *p == path),
        "{error:?}"
    );
    assert_eq!(error.code(), "unreadable-provider-set");
    let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
    assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied);
}

/// A description over `maxJsonBytes` is refused for its size, whatever SHA-256 is selected. Only
/// part of it is read, so it isn't hashed. This is an assumption; see `read_description`.
#[test]
fn a_description_too_big_is_invalid_whatever_its_selected_sha256() {
    let text = description(json!({"path": "vendor/units-library"}), "0.1.0") + &" ".repeat(4096);
    for sha256 in [sha256_hex(text.as_bytes()), "0".repeat(64)] {
        let state = selecting(&text, &sha256);
        let dir = tempfile::tempdir().unwrap();
        write_workspace(&state, dir.path());
        // The sources file must fit, so the limit is set to its size. The description is larger.
        let sources = fs::metadata(sources_file(dir.path())).unwrap().len();
        let limits = JsonLimits {
            max_bytes: usize::try_from(sources).unwrap(),
            ..JsonLimits::default()
        };
        assert!(text.len() > limits.max_bytes);
        let error = resolve(dir.path(), with_json(limits)).unwrap_err();
        let ResolveError::InvalidProviderSet { source, .. } = &error else {
            panic!("{sha256}: {error:?}");
        };
        let codes: Vec<&str> = source.errors().iter().map(|e| e.code.code()).collect();
        assert_eq!(codes, ["resource-limit:maxJsonBytes"], "{sha256}");
    }
}

// ---- Step 4, beyond the vectors

/// A second root for the tests below. It is component-library's directory, which holds a
/// project.
const SECOND_ROOT: &str = "libs/component-library";

/// An IRI that nothing in the freshness base state uses.
const UNUSED: &str = "https://example.invalid/syspm-experiment/unused-library.kpar";

/// A description that provides units-library from its directory in the freshness base state.
fn units_set() -> String {
    description(json!({"path": "vendor/units-library"}), "0.1.0")
}

/// The freshness base state, whose workspace selects [`units_set`], with `edits` applied.
fn providing_units(edits: &Value) -> Value {
    patched(&selecting_valid(&units_set()), edits)
}

/// The selection of [`DESCRIPTION`] holding `text`, with its own SHA-256.
fn selection_of(text: &str) -> Value {
    json!({"path": DESCRIPTION, "sha256": sha256_hex(text.as_bytes())})
}

/// A captured binding of `iri` to units-library's directory. It is a workspace binding, or a
/// root binding of `root` if one is given.
fn units_directory_binding(iri: &str, root: Option<&str>) -> Value {
    let mut binding =
        json!({"iri": iri, "kind": "captured", "origin": {"path": "vendor/units-library"}});
    if let Some(root) = root {
        binding["root"] = Value::from(root);
    }
    binding
}

/// The freshness base state's workspace bindings, without units-library's.
fn bindings_without_units() -> Value {
    let base = freshness_base();
    let kept: Vec<Value> = base["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["iri"] != UNITS)
        .cloned()
        .collect();
    Value::from(kept)
}

/// The root and IRI of an `ambiguous-iri` error. Panics, showing `result`, if it is anything
/// else.
fn ambiguity(result: Result<Resolution, ResolveError>) -> (String, String) {
    match result {
        Err(ResolveError::AmbiguousIri { root, iri, .. }) => (root, iri),
        other => panic!("not ambiguous-iri: {other:?}"),
    }
}

/// Whether `result` is an `ambiguous-iri` error.
fn is_ambiguous(result: &Result<Resolution, ResolveError>) -> bool {
    matches!(result, Err(ResolveError::AmbiguousIri { .. }))
}

#[test]
fn an_ambiguous_iri_names_the_root_the_iri_and_the_description() {
    let (dir, result) = resolve_state(&providing_units(&json!({})), ResolveLimits::default());
    let error = result.unwrap_err();
    assert_eq!(error.code(), "ambiguous-iri");
    let description = dir.path().join(DESCRIPTION);
    assert_eq!(
        error.to_string(),
        format!(
            "{UNITS} is bound, and also provided by {} for root .",
            description.display()
        )
    );
    match error {
        ResolveError::AmbiguousIri { root, iri, path } => {
            assert_eq!(root, ".");
            assert_eq!(iri, UNITS);
            assert_eq!(path, description);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_root_binding_for_a_provided_iri_is_ambiguous() {
    let state = providing_units(&json!({
        "bindings": bindings_without_units(),
        "root_bindings": [units_directory_binding(UNITS, Some("."))],
    }));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert_eq!(ambiguity(result), (".".to_owned(), UNITS.to_owned()));
}

/// Root `.` binds units-library and selects no set. The second root selects the set and binds
/// nothing of its own. Neither root sees both.
#[test]
fn a_root_binding_of_another_root_is_not_ambiguous() {
    let state = providing_units(&json!({
        "roots": [".", SECOND_ROOT],
        "bindings": bindings_without_units(),
        "root_bindings": [units_directory_binding(UNITS, Some("."))],
        "provider_set": null,
        "root_provider_sets": [{"root": SECOND_ROOT, "providerSet": selection_of(&units_set())}],
    }));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert!(!is_ambiguous(&result), "{result:?}");
}

/// The workspace selects the set and binds units-library, and root `.` selects no set.
#[test]
fn a_null_root_selection_keeps_the_workspace_set_out_of_its_root() {
    let state = providing_units(&json!({
        "root_provider_sets": [{"root": ".", "providerSet": null}],
    }));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert!(!is_ambiguous(&result), "{result:?}");
}

/// Both roots see the workspace binding and the workspace set. The file lists the roots out of
/// order, and the reader keeps that order, so `.` is only reported first if they are sorted.
#[test]
fn the_first_ambiguous_root_in_utf8_order_is_reported() {
    let state = providing_units(&json!({"roots": [SECOND_ROOT, "."]}));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert_eq!(ambiguity(result), (".".to_owned(), UNITS.to_owned()));
}

/// The set provides units-library, which isn't bound, and [`UNUSED`], which is bound but used by
/// nothing.
#[test]
fn a_bound_and_provided_iri_is_ambiguous_when_nothing_uses_it() {
    let origin = json!({"path": "vendor/units-library"});
    let text = description_of(&[
        entry(UNITS, origin.clone(), "0.1.0"),
        entry(UNUSED, origin, "0.1.0"),
    ]);
    let mut bindings = bindings_without_units();
    bindings
        .as_array_mut()
        .unwrap()
        .push(units_directory_binding(UNUSED, None));
    let state = patched(&selecting_valid(&text), &json!({"bindings": bindings}));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert_eq!(ambiguity(result), (".".to_owned(), UNUSED.to_owned()));
}

// ---- Step 5, the walk, beyond the vectors

/// The IRI of component-library in the freshness base state. It is a live package at
/// `libs/component-library`, used by root `.`, and it uses units-library.
const COMPONENT: &str = "https://example.invalid/syspm-experiment/component-library.kpar";

/// The IRI of gauge-library in the freshness base state. It has a Git binding and is used by
/// root `.`. Its content is stored, so the harness binds it to that content as a captured path
/// instead.
const GAUGE: &str = "https://example.invalid/syspm-experiment/gauge-library.kpar";

/// The freshness base state's workspace bindings, keeping only those for `iris`.
fn bindings_only(iris: &[&str]) -> Value {
    let base = freshness_base();
    let kept: Vec<Value> = base["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| iris.iter().any(|iri| b["iri"] == *iri))
        .cloned()
        .collect();
    Value::from(kept)
}

/// The freshness base state's workspace bindings, with the one for `iri` replaced by `binding`.
fn rebinding(iri: &str, binding: Value) -> Value {
    let base = freshness_base();
    let replaced: Vec<Value> = base["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            if b["iri"] == iri {
                binding.clone()
            } else {
                b.clone()
            }
        })
        .collect();
    Value::from(replaced)
}

/// Applies `edits` to the freshness base state, then writes and resolves it with the default
/// limits.
fn resolve_edited(edits: &Value) -> (TempDir, Result<Resolution, ResolveError>) {
    resolve_state(&patched(&freshness_base(), edits), ResolveLimits::default())
}

/// The root and IRI of an `unbound-iri` error. Panics, showing `result`, if it is anything else.
fn unbound(result: Result<Resolution, ResolveError>) -> (String, String) {
    match result {
        Err(ResolveError::UnboundIri { root, iri, .. }) => (root, iri),
        other => panic!("not unbound-iri: {other:?}"),
    }
}

/// The root and IRI of an `unavailable-origin` error. Panics, showing `result`, if it is anything
/// else.
fn unavailable(result: Result<Resolution, ResolveError>) -> (String, String) {
    match result {
        Err(ResolveError::UnavailableOrigin { root, iri, .. }) => (root, iri),
        other => panic!("not unavailable-origin: {other:?}"),
    }
}

#[test]
fn the_base_state_resolves() {
    let (_dir, result) = resolve_state(&freshness_base(), ResolveLimits::default());
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn an_unbound_iri_names_the_root_and_the_iri() {
    let (_dir, result, _) = resolve_case("unbound-iri");
    let error = result.unwrap_err();
    assert_eq!(error.code(), "unbound-iri");
    assert_eq!(
        error.to_string(),
        format!("{GAUGE}, reached from root ., has no binding and no provider-set entry")
    );
    assert_eq!(unbound(Err(error)), (".".to_owned(), GAUGE.to_owned()));
}

#[test]
fn a_missing_live_package_names_the_root_the_iri_and_the_directory() {
    let (dir, result, _) = resolve_case("live-package-missing");
    let error = result.unwrap_err();
    assert_eq!(error.code(), "live-package-missing");
    let directory = dir.path().join("libs/component-library");
    assert_eq!(
        error.to_string(),
        format!(
            "{}, the live binding of {COMPONENT}, reached from root ., holds no project",
            directory.display()
        )
    );
    match error {
        ResolveError::LivePackageMissing {
            root,
            iri,
            via,
            path,
        } => {
            assert_eq!(root, ".");
            assert_eq!(iri, COMPONENT);
            assert!(via.is_empty());
            assert_eq!(path, directory);
        }
        other => panic!("{other:?}"),
    }
}

/// Root `.` uses component-library, then gauge-library, and component-library uses
/// units-library. With only component-library bound, a first-in, first-out walk reaches
/// gauge-library before units-library, whereas depth first would reach units-library first. With
/// nothing bound, it reaches component-library first, whereas last in, first out would reach
/// gauge-library.
#[test]
fn the_walk_is_breadth_first_in_usage_order() {
    let (_dir, result) = resolve_edited(&json!({"bindings": bindings_only(&[COMPONENT])}));
    assert_eq!(unbound(result), (".".to_owned(), GAUGE.to_owned()));
    let (_dir, result) = resolve_edited(&json!({"bindings": []}));
    assert_eq!(unbound(result), (".".to_owned(), COMPONENT.to_owned()));
}

/// Root `.` reaches gauge-library, which is unbound, and the second root (component-library)
/// reaches units-library, also unbound. The file lists the roots out of order, so `.` is only
/// reported first if they are sorted.
#[test]
fn roots_are_walked_in_utf8_order() {
    let (_dir, result) = resolve_edited(&json!({
        "roots": [SECOND_ROOT, "."],
        "bindings": bindings_only(&[COMPONENT]),
    }));
    assert_eq!(unbound(result), (".".to_owned(), GAUGE.to_owned()));
}

#[test]
fn a_git_binding_is_unavailable() {
    // With no stored content, the harness keeps the Git binding.
    let (_dir, result) = resolve_edited(&json!({"objects": {GAUGE: null}}));
    let error = result.unwrap_err();
    assert_eq!(error.code(), "unavailable-origin");
    assert_eq!(
        error.to_string(),
        format!("cannot obtain the content of {GAUGE}, reached from root .")
    );
    assert_eq!(unavailable(Err(error)), (".".to_owned(), GAUGE.to_owned()));
}

#[test]
fn an_archive_binding_is_unavailable() {
    let archive = json!({
        "iri": GAUGE,
        "origin": {"archive": {
            "sha256": "0".repeat(64),
            "url": "https://example.invalid/gauge-library.kpar",
        }},
    });
    let (_dir, result) = resolve_edited(&json!({"bindings": rebinding(GAUGE, archive)}));
    assert_eq!(unavailable(result), (".".to_owned(), GAUGE.to_owned()));
}

#[test]
fn a_captured_path_binding_with_no_project_is_unavailable() {
    let binding =
        json!({"iri": UNITS, "kind": "captured", "origin": {"path": "vendor/no-such-library"}});
    let (_dir, result) = resolve_edited(&json!({"bindings": rebinding(UNITS, binding)}));
    assert_eq!(unavailable(result), (".".to_owned(), UNITS.to_owned()));
}

#[test]
fn a_package_with_an_invalid_manifest_names_the_root_and_the_iri() {
    // Each entry is the manifest, its package, and the path to it from root `.`.
    let packages: [(&str, &str, &[&str]); 2] = [
        ("libs/component-library/.project.json", COMPONENT, &[]),
        ("vendor/units-library/.project.json", UNITS, &[COMPONENT]),
    ];
    for (manifest, expected, path) in packages {
        let (_dir, result) = resolve_edited(&json!({"tree": {manifest: "not JSON\n"}}));
        let error = result.unwrap_err();
        assert_eq!(error.code(), "invalid-package-manifest", "{manifest}");
        let through = if path.is_empty() {
            String::new()
        } else {
            format!(" through {}", path.join(" -> "))
        };
        assert_eq!(
            error.to_string(),
            format!("invalid project manifest for {expected}, reached from root .{through}")
        );
        assert!(error.source().unwrap().is::<ReadManifestError>());
        match error {
            ResolveError::InvalidPackageManifest { root, iri, via, .. } => {
                assert_eq!(root, ".");
                assert_eq!(iri, expected);
                assert_eq!(via, path);
            }
            other => panic!("{manifest}: {other:?}"),
        }
    }
}

#[test]
fn a_root_with_no_manifest_or_an_invalid_one_is_an_invalid_root_manifest() {
    for manifest in [Value::Null, Value::from("not JSON\n")] {
        let (_dir, result) = resolve_edited(&json!({"tree": {".project.json": manifest}}));
        let error = result.unwrap_err();
        assert!(
            matches!(&error, ResolveError::InvalidRootManifest { root, .. } if root == "."),
            "{manifest}: {error:?}"
        );
        assert_eq!(error.code(), "invalid-root-manifest");
        assert_eq!(error.to_string(), "invalid project manifest for root .");
        assert!(error.source().unwrap().is::<ReadManifestError>());
    }
}

/// A live binding to a directory with no project would be `live-package-missing`, but nothing
/// uses its IRI, so it is never read.
#[test]
fn a_binding_nothing_reaches_is_never_read() {
    let mut bindings = freshness_base()["bindings"].clone();
    bindings.as_array_mut().unwrap().push(json!({
        "iri": UNUSED,
        "kind": "live",
        "origin": {"path": "libs/no-such-library"},
    }));
    let (_dir, result) = resolve_edited(&json!({"bindings": bindings}));
    assert!(result.is_ok(), "{result:?}");
}

/// units-library comes from the provider set and has no binding.
#[test]
fn a_provided_iri_needs_no_binding() {
    let state = providing_units(&json!({"bindings": bindings_without_units()}));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert!(result.is_ok(), "{result:?}");
}

// ---- Step 6, results, beyond the vectors

/// A `.project.json` for a state's `tree`, with `name`, `version` and `usages`. Each usage is a
/// resource and an optional constraint.
fn manifest(name: &str, version: &str, usages: &[(&str, Option<&str>)]) -> Value {
    let usage: Vec<Value> = usages
        .iter()
        .map(|(resource, constraint)| match constraint {
            Some(c) => json!({"resource": resource, "versionConstraint": c}),
            None => json!({"resource": resource}),
        })
        .collect();
    json!({"json": {"name": name, "version": version, "usage": usage}})
}

/// Edits giving root `.` the usages `usages`.
fn root_using(usages: &[(&str, Option<&str>)]) -> Value {
    json!({"tree": {".project.json": manifest("vehicle-model", "0.1.0", usages)}})
}

/// The base usages of root `.`, with gauge-library at `constraint`.
fn root_using_gauge_at(constraint: &str) -> Value {
    root_using(&[(COMPONENT, Some("0.1.0")), (GAUGE, Some(constraint))])
}

/// An override in the sources file's shape.
fn override_json(used_by: &str, iri: &str, constraint: &str, accept: &str) -> Value {
    json!({
        "usedBy": used_by,
        "iri": iri,
        "constraint": constraint,
        "accept": accept,
        "reason": "Testing",
    })
}

/// The override that [`override_json`] writes, as the reader returns it.
fn override_of(used_by: UsedBy, iri: &str, constraint: &str, accept: &str) -> Override {
    Override {
        used_by,
        iri: iri.to_owned(),
        constraint: constraint.to_owned(),
        accept: accept.to_owned(),
        reason: "Testing".to_owned(),
    }
}

/// A usage of `resource` at `constraint`, with `result`.
fn usage(resource: &str, constraint: Option<&str>, result: UsageResult) -> Usage {
    Usage {
        resource: resource.to_owned(),
        version_constraint: constraint.map(str::to_owned),
        result,
    }
}

/// A path binding of `iri` to `path`, as the reader returns it.
fn path_binding(iri: &str, path: &str, kind: PathKind) -> Binding {
    Binding {
        iri: iri.to_owned(),
        origin: BindingOrigin::Path {
            path: path.to_owned(),
            kind,
        },
    }
}

/// A captured package at the workspace path `path` in `workspace`, with `version` and `usages`.
/// Its digest is that of the directory's included tree, which tests/included_tree.rs covers.
fn captured(workspace: &Path, path: &str, version: &str, usages: Vec<Usage>) -> Package {
    let tree = read_included_tree(&workspace.join(path), JsonLimits::default()).unwrap();
    Package::Captured {
        origin: ResolvedOrigin::Path(path.to_owned()),
        version: version.to_owned(),
        usages,
        digest: tree.digest,
    }
}

/// The closures of a resolution that must succeed.
fn closures(result: Result<Resolution, ResolveError>) -> BTreeMap<String, Closure> {
    match result {
        Ok(resolution) => resolution.closures().clone(),
        Err(error) => panic!("resolution failed: {error:?}"),
    }
}

/// The closure of root `.` after resolving the base state with `edits`. The resolution must
/// succeed.
fn root_closure(edits: &Value) -> Closure {
    let (_dir, result) = resolve_edited(edits);
    closures(result).remove(".").unwrap()
}

/// The fields of a `version-mismatch` error: root, owner, IRI, constraint and bound version.
fn mismatch(result: Result<Resolution, ResolveError>) -> [String; 5] {
    match result {
        Err(ResolveError::VersionMismatch(details)) => {
            let VersionMismatch {
                root,
                owner,
                iri,
                constraint,
                bound,
                ..
            } = *details;
            [root, owner, iri, constraint, bound]
        }
        other => panic!("not version-mismatch: {other:?}"),
    }
}

/// The text of each of `items`, for comparing with a mismatch's fields.
fn strings<const N: usize>(items: [&str; N]) -> [String; N] {
    items.map(str::to_owned)
}

#[test]
fn the_base_state_resolves_to_its_closure() {
    let (dir, result) = resolve_state(&freshness_base(), ResolveLimits::default());
    let closures = closures(result);
    assert_eq!(closures.keys().collect::<Vec<_>>(), ["."]);

    let satisfied = |iri| usage(iri, Some("0.1.0"), UsageResult::Satisfied);
    let trees = BTreeMap::from([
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
    ]);
    let packages = BTreeMap::from([
        (
            COMPONENT.to_owned(),
            Package::Live {
                path: "libs/component-library".to_owned(),
            },
        ),
        // The harness binds gauge-library to its stored content (see `write_workspace`).
        (
            GAUGE.to_owned(),
            captured(dir.path(), "objects/gauge-library", "0.1.0", vec![]),
        ),
        (
            UNITS.to_owned(),
            captured(dir.path(), "vendor/units-library", "0.1.0", vec![]),
        ),
    ]);
    let expected = Closure {
        trees,
        packages,
        bindings: vec![
            path_binding(COMPONENT, "libs/component-library", PathKind::Live),
            path_binding(GAUGE, "objects/gauge-library", PathKind::Captured),
            path_binding(UNITS, "vendor/units-library", PathKind::Captured),
        ],
        overrides: vec![],
        provider_set: Some(ProviderSetSelection {
            path: "providers/example-set-a.provider-set.json".to_owned(),
            sha256: "3fd8746fb08d4338ea84b07e6e8ca77c52f3500e226377b82acc330dad4cc31d".to_owned(),
        }),
    };
    assert_eq!(closures["."], expected);
}

/// gauge-library's stored content declares `0.1.0+b`. The exact rule rejects that as a
/// constraint because of its build metadata, so even the identical string is unsupported.
#[test]
fn each_constraint_gets_its_result() {
    let mut edits = root_using(&[
        (COMPONENT, None),
        (GAUGE, Some("^0.1.0")),
        (GAUGE, Some("")),
        (GAUGE, Some("0.1.0+b")),
        (UNITS, Some("0.1.0")),
    ]);
    edits["objects"] = json!({GAUGE: {".project.json": manifest("gauge-library", "0.1.0+b", &[])}});
    let closure = root_closure(&edits);
    let expected = vec![
        usage(COMPONENT, None, UsageResult::Unconstrained),
        usage(GAUGE, Some("^0.1.0"), UsageResult::Unsupported),
        usage(GAUGE, Some(""), UsageResult::Unsupported),
        usage(GAUGE, Some("0.1.0+b"), UsageResult::Unsupported),
        usage(UNITS, Some("0.1.0"), UsageResult::Satisfied),
    ];
    assert_eq!(closure.trees["."].usages, expected);
}

#[test]
fn an_override_by_the_root_makes_its_mismatch_overridden() {
    let mut edits = root_using_gauge_at("0.2.0");
    edits["overrides"] = json!([override_json(".", GAUGE, "0.2.0", "0.1.0")]);
    let closure = root_closure(&edits);
    assert_eq!(
        closure.trees["."].usages[1],
        usage(GAUGE, Some("0.2.0"), UsageResult::Overridden)
    );
    let applied = override_of(UsedBy::Root(".".to_owned()), GAUGE, "0.2.0", "0.1.0");
    assert_eq!(closure.overrides, [applied]);
}

/// component-library, a live package, uses units-library at `0.2.0`, but `0.1.0` is bound.
#[test]
fn an_override_by_a_live_package_applies_to_its_tree() {
    let edits = json!({
        "tree": {
            "libs/component-library/.project.json":
                manifest("component-library", "0.1.0", &[(UNITS, Some("0.2.0"))]),
        },
        "overrides": [override_json(COMPONENT, UNITS, "0.2.0", "0.1.0")],
    });
    let closure = root_closure(&edits);
    assert_eq!(
        closure.trees["libs/component-library"].usages,
        [usage(UNITS, Some("0.2.0"), UsageResult::Overridden)]
    );
}

/// units-library, a captured package, uses gauge-library at `0.2.0`, but `0.1.0` is bound.
#[test]
fn an_override_by_a_captured_package_applies_to_its_usages() {
    let edits = json!({
        "tree": {
            "vendor/units-library/.project.json":
                manifest("units-library", "0.1.0", &[(GAUGE, Some("0.2.0"))]),
        },
        "overrides": [override_json(UNITS, GAUGE, "0.2.0", "0.1.0")],
    });
    let (dir, result) = resolve_edited(&edits);
    let closure = &closures(result)["."];
    let usages = vec![usage(GAUGE, Some("0.2.0"), UsageResult::Overridden)];
    assert_eq!(
        closure.packages[UNITS],
        captured(dir.path(), "vendor/units-library", "0.1.0", usages)
    );
}

/// Root `.` uses gauge-library at `0.2.0`, with `0.1.0` bound. Each override differs in just one
/// part from the one that would apply.
#[test]
fn an_override_that_differs_in_any_part_leaves_the_mismatch() {
    let overrides = [
        override_json(COMPONENT, GAUGE, "0.2.0", "0.1.0"), // another owner
        override_json(".", UNITS, "0.2.0", "0.1.0"),       // another IRI
        override_json(".", GAUGE, "0.3.0", "0.1.0"),       // another constraint
        override_json(".", GAUGE, "0.2.0", "0.9.0"),       // another accepted version
    ];
    for entry in overrides {
        let mut edits = root_using_gauge_at("0.2.0");
        edits["overrides"] = json!([entry]);
        let (_dir, result) = resolve_edited(&edits);
        let [.., iri, _, _] = mismatch(result);
        assert_eq!(iri, GAUGE, "{entry}");
    }
}

/// The second root is component-library's directory. In its own closure the tree belongs to that
/// root, but in the closure of `.` it belongs to the live package component-library. So each
/// closure needs its own override, and records only that one.
#[test]
fn a_tree_is_owned_by_its_root_in_its_closure_and_by_its_package_in_others() {
    let by_component = override_json(COMPONENT, UNITS, "0.2.0", "0.1.0");
    let by_root = override_json(SECOND_ROOT, UNITS, "0.2.0", "0.1.0");
    let edits = json!({
        "roots": [".", SECOND_ROOT],
        "tree": {
            "libs/component-library/.project.json":
                manifest("component-library", "0.1.0", &[(UNITS, Some("0.2.0"))]),
        },
        "overrides": [by_component, by_root],
    });
    let (_dir, result) = resolve_edited(&edits);
    let closures = closures(result);

    let overridden = [usage(UNITS, Some("0.2.0"), UsageResult::Overridden)];
    for root in [".", SECOND_ROOT] {
        assert_eq!(
            closures[root].trees[SECOND_ROOT].usages, overridden,
            "{root}"
        );
    }
    let component = UsedBy::Package(COMPONENT.to_owned());
    assert_eq!(
        closures["."].overrides,
        [override_of(component, UNITS, "0.2.0", "0.1.0")]
    );
    let root = UsedBy::Root(SECOND_ROOT.to_owned());
    assert_eq!(
        closures[SECOND_ROOT].overrides,
        [override_of(root, UNITS, "0.2.0", "0.1.0")]
    );
    assert_eq!(closures[SECOND_ROOT].trees[SECOND_ROOT].version, None);
}

/// units-library comes from the provider set at `0.1.0` and has no binding, so `bindings`
/// doesn't record it.
#[test]
fn a_provided_package_is_bound_at_its_entry_version_and_records_no_binding() {
    let state = providing_units(&json!({"bindings": bindings_without_units()}));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    let closure = closures(result).remove(".").unwrap();
    assert_eq!(
        closure.trees["libs/component-library"].usages,
        [usage(UNITS, Some("0.1.0"), UsageResult::Satisfied)]
    );
    assert!(matches!(closure.packages[UNITS], Package::Provided { .. }));
    let bound: Vec<&str> = closure.bindings.iter().map(|b| b.iri.as_str()).collect();
    assert_eq!(bound, [COMPONENT, GAUGE]);
}

/// units-library is bound by a root binding of `.`, and [`UNUSED`] by a workspace binding that
/// nothing uses.
#[test]
fn bindings_record_each_used_effective_binding_without_its_root() {
    let mut bindings = bindings_without_units();
    bindings
        .as_array_mut()
        .unwrap()
        .push(units_directory_binding(UNUSED, None));
    let edits = json!({
        "bindings": bindings,
        "root_bindings": [units_directory_binding(UNITS, Some("."))],
    });
    let closure = root_closure(&edits);
    assert_eq!(
        closure.bindings,
        [
            path_binding(COMPONENT, "libs/component-library", PathKind::Live),
            path_binding(GAUGE, "objects/gauge-library", PathKind::Captured),
            path_binding(UNITS, "vendor/units-library", PathKind::Captured),
        ]
    );
}

/// The workspace selects example-set-a, and the second root selects nothing.
#[test]
fn provider_set_is_each_roots_effective_selection() {
    let edits = json!({
        "roots": [".", SECOND_ROOT],
        "root_provider_sets": [{"root": SECOND_ROOT, "providerSet": null}],
    });
    let (_dir, result) = resolve_edited(&edits);
    let closures = closures(result);
    let workspace: ProviderSetSelection = {
        let base = freshness_base();
        ProviderSetSelection {
            path: base["provider_set"]["path"].as_str().unwrap().to_owned(),
            sha256: base["provider_set"]["sha256"].as_str().unwrap().to_owned(),
        }
    };
    assert_eq!(closures["."].provider_set, Some(workspace));
    assert_eq!(closures[SECOND_ROOT].provider_set, None);
}

#[test]
fn a_version_mismatch_names_the_root_the_list_the_iri_and_both_versions() {
    let (_dir, result, _) = resolve_case("version-mismatch");
    let error = result.unwrap_err();
    assert_eq!(error.code(), "version-mismatch");
    assert_eq!(
        error.to_string(),
        format!(". uses {GAUGE} at 0.2.0, and root . binds 0.1.0")
    );
    assert_eq!(
        mismatch(Err(error)),
        strings([".", ".", GAUGE, "0.2.0", "0.1.0"])
    );
}

/// Both roots have a mismatch. The file lists them out of order, so `.` is only reported if
/// they are sorted.
#[test]
fn the_first_mismatch_is_in_the_first_root_in_utf8_order() {
    let mut edits = root_using_gauge_at("0.2.0");
    edits["roots"] = json!(["apps/test-rig", "."]);
    edits["tree"]["apps/test-rig/.project.json"] =
        manifest("test-rig", "0.1.0", &[(GAUGE, Some("0.3.0"))]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        mismatch(result),
        strings([".", ".", GAUGE, "0.2.0", "0.1.0"])
    );
}

/// component-library's tree and the captured units-library both have a mismatch. Trees are
/// checked first, in path order, then captured packages in IRI order. That order is an
/// assumption, since the specification only orders the steps and the roots.
#[test]
fn within_a_root_trees_are_checked_before_captured_packages() {
    let edits = json!({
        "tree": {
            "libs/component-library/.project.json":
                manifest("component-library", "0.1.0", &[(UNITS, Some("0.2.0"))]),
            "vendor/units-library/.project.json":
                manifest("units-library", "0.1.0", &[(GAUGE, Some("0.2.0"))]),
        },
    });
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        mismatch(result),
        strings([".", "libs/component-library", UNITS, "0.2.0", "0.1.0"])
    );
}

/// An override by root `.` only covers the root's own tree. It doesn't cover the tree of the live
/// package component-library or the usages of the captured units-library, since each of those
/// belongs to that package's IRI.
#[test]
fn an_override_by_the_root_does_not_reach_other_usage_lists() {
    // Each entry is the directory whose manifest changes, the IRI it then uses at `0.2.0`, and
    // the owner of its usage list, which the mismatch reports.
    let lists = [
        ("libs/component-library", UNITS, "libs/component-library"),
        ("vendor/units-library", GAUGE, UNITS),
    ];
    for (directory, iri, owner) in lists {
        let mut tree = serde_json::Map::new();
        tree.insert(
            format!("{directory}/.project.json"),
            manifest(directory, "0.1.0", &[(iri, Some("0.2.0"))]),
        );
        let edits = json!({
            "tree": tree,
            "overrides": [override_json(".", iri, "0.2.0", "0.1.0")],
        });
        let (_dir, result) = resolve_edited(&edits);
        let [_, reported, ..] = mismatch(result);
        assert_eq!(reported, owner, "{directory}");
    }
}

// ---- Step 7, cycles, beyond the vectors

/// An IRI for a library the freshness base state doesn't have, at [`METER_DIRECTORY`].
const METER: &str = "https://example.invalid/syspm-experiment/meter-library.kpar";

/// The directory of [`METER`] in the tests below.
const METER_DIRECTORY: &str = "vendor/meter-library";

/// The root and packages of a `package-cycle` error. Panics, showing `result`, if it is anything
/// else.
fn cycle(result: Result<Resolution, ResolveError>) -> (String, Vec<String>) {
    match result {
        Err(ResolveError::PackageCycle { root, packages, .. }) => (root, packages),
        other => panic!("not package-cycle: {other:?}"),
    }
}

/// The text of each of `items`, as a list, for comparing with a cycle's packages.
fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// Edits giving units-library the usages `usages`, each without a constraint.
fn units_using(usages: &[&str]) -> Value {
    let usages: Vec<(&str, Option<&str>)> = usages.iter().map(|iri| (*iri, None)).collect();
    json!({
        "tree": {
            "vendor/units-library/.project.json": manifest("units-library", "0.1.0", &usages),
        },
    })
}

/// The stored gauge-library, which the harness binds as a captured path, using
/// `usages`, each without a constraint.
fn gauge_using(usages: &[&str]) -> Value {
    let usages: Vec<(&str, Option<&str>)> = usages.iter().map(|iri| (*iri, None)).collect();
    json!({GAUGE: {".project.json": manifest("gauge-library", "0.1.0", &usages)}})
}

/// units-library uses component-library at `0.1.0`, and component-library uses units-library.
#[test]
fn a_package_cycle_names_the_root_and_every_package_on_it() {
    let (_dir, result, _) = resolve_case("package-cycle");
    let error = result.unwrap_err();
    assert_eq!(error.code(), "package-cycle");
    assert_eq!(
        error.to_string(),
        format!(
            "packages {COMPONENT}, {UNITS} of root . form a cycle: \
             {COMPONENT} -> {UNITS} -> {COMPONENT}"
        )
    );
    assert_eq!(
        cycle(Err(error)),
        (".".to_owned(), owned(&[COMPONENT, UNITS]))
    );
}

#[test]
fn a_captured_package_that_uses_itself_is_a_cycle() {
    let (_dir, result) = resolve_edited(&units_using(&[UNITS]));
    assert_eq!(cycle(result), (".".to_owned(), owned(&[UNITS])));
}

/// component-library's tree uses component-library, so the live package uses itself.
#[test]
fn a_live_package_that_uses_itself_is_a_cycle() {
    let edits = json!({
        "tree": {
            "libs/component-library/.project.json":
                manifest("component-library", "0.1.0", &[(COMPONENT, None), (UNITS, None)]),
        },
    });
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycle(result), (".".to_owned(), owned(&[COMPONENT])));
}

/// The only root is component-library's directory, and units-library uses component-library.
/// So the root's tree is also the live package's tree, and the package is on a cycle. This is
/// why step 6 can't show a tree with two owners end to end.
#[test]
fn a_root_that_is_a_live_package_of_its_own_closure_is_on_a_cycle() {
    let mut edits = units_using(&[COMPONENT]);
    edits["roots"] = json!([SECOND_ROOT]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        cycle(result),
        (SECOND_ROOT.to_owned(), owned(&[COMPONENT, UNITS]))
    );
}

/// The provider set provides units-library and meter-library, which use each other. The set
/// counts as one unit and its usages aren't followed, so this isn't a package cycle.
#[test]
fn provided_packages_that_use_each_other_are_not_a_cycle() {
    let text = description_of(&[
        entry(UNITS, json!({"path": "vendor/units-library"}), "0.1.0"),
        entry(METER, json!({"path": METER_DIRECTORY}), "0.1.0"),
    ]);
    let mut tree = units_using(&[METER])["tree"].clone();
    tree[format!("{METER_DIRECTORY}/.project.json")] =
        manifest("meter-library", "0.1.0", &[(UNITS, None)]);
    let edits = json!({"tree": tree, "bindings": bindings_without_units()});
    let (_dir, result) = resolve_state(
        &patched(&selecting_valid(&text), &edits),
        ResolveLimits::default(),
    );
    let closure = closures(result).remove(".").unwrap();
    assert!(matches!(closure.packages[UNITS], Package::Provided { .. }));
}

/// component-library leads into the cycle of units-library and gauge-library, but isn't on it.
#[test]
fn a_package_that_only_leads_into_a_cycle_is_not_reported() {
    let mut edits = units_using(&[GAUGE]);
    edits["objects"] = gauge_using(&[UNITS]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycle(result), (".".to_owned(), owned(&[GAUGE, UNITS])));
}

/// component-library uses itself, and units-library and gauge-library use each other. The two
/// cycles are separate, since nothing on the second reaches component-library.
#[test]
fn every_package_on_every_cycle_of_the_root_is_reported() {
    let mut edits = units_using(&[GAUGE]);
    edits["objects"] = gauge_using(&[UNITS]);
    edits["tree"]["libs/component-library/.project.json"] = manifest(
        "component-library",
        "0.1.0",
        &[(COMPONENT, None), (UNITS, None)],
    );
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        cycle(result),
        (".".to_owned(), owned(&[COMPONENT, GAUGE, UNITS]))
    );
}

/// Both roots reach the vector's cycle. The file lists them out of order, so `.` is only reported
/// if they are sorted.
#[test]
fn the_first_cycle_is_in_the_first_root_in_utf8_order() {
    let (state, _) = resolution_case("package-cycle");
    let state = patched(&state, &json!({"roots": [SECOND_ROOT, "."]}));
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert_eq!(cycle(result), (".".to_owned(), owned(&[COMPONENT, UNITS])));
}

/// Root `.` has the vector's cycle, and the later root apps/test-rig has a version mismatch.
/// Step 6 runs for every root before step 7, so the mismatch is what gets reported.
#[test]
fn results_are_checked_in_every_root_before_cycles() {
    let (state, _) = resolution_case("package-cycle");
    let edits = json!({
        "roots": [".", "apps/test-rig"],
        "tree": {
            "apps/test-rig/.project.json": manifest("test-rig", "0.1.0", &[(GAUGE, Some("0.3.0"))]),
        },
    });
    let (_dir, result) = resolve_state(&patched(&state, &edits), ResolveLimits::default());
    assert_eq!(
        mismatch(result),
        strings(["apps/test-rig", "apps/test-rig", GAUGE, "0.3.0", "0.1.0"])
    );
}

/// Root `.` reaches units-library through both component-library and gauge-library. A package
/// reached twice isn't on a cycle.
#[test]
fn a_diamond_is_not_a_cycle() {
    let closure = root_closure(&json!({"objects": gauge_using(&[UNITS])}));
    assert_eq!(
        closure.packages.keys().collect::<Vec<_>>(),
        [COMPONENT, GAUGE, UNITS]
    );
}

// ---- Step 8, unused inputs, beyond the vectors

/// The IRI that the `unused-root-binding` vector's root binding names. Nothing uses it.
const EXTRA: &str = "https://example.invalid/syspm-experiment/extra-library.kpar";

/// A second root for the tests below, using only gauge-library at `0.1.0`.
const TEST_RIG: &str = "apps/test-rig";

/// Edits adding [`TEST_RIG`] as a second root, using gauge-library at `constraint`.
fn with_test_rig(constraint: &str) -> Value {
    json!({
        "roots": [".", TEST_RIG],
        "tree": {
            "apps/test-rig/.project.json": manifest("test-rig", "0.1.0", &[(GAUGE, Some(constraint))]),
        },
    })
}

/// The overrides of an `unused-override` error. Panics, showing `result`, if it is anything else.
fn unused_overrides(result: Result<Resolution, ResolveError>) -> Vec<Override> {
    match result {
        Err(ResolveError::UnusedOverride { overrides }) => overrides,
        other => panic!("not unused-override: {other:?}"),
    }
}

/// The root bindings of an `unused-root-binding` error. Panics, showing `result`, if it is
/// anything else.
fn unused_root_bindings(result: Result<Resolution, ResolveError>) -> Vec<RootBinding> {
    match result {
        Err(ResolveError::UnusedRootBinding { bindings }) => bindings,
        other => panic!("not unused-root-binding: {other:?}"),
    }
}

/// A root binding of `iri` for `root` to units-library's directory, as the reader returns it.
fn units_root_binding(iri: &str, root: &str) -> RootBinding {
    RootBinding {
        root: root.to_owned(),
        binding: path_binding(iri, "vendor/units-library", PathKind::Captured),
    }
}

/// Root `.` uses gauge-library at `0.1.0`, and `0.1.0` is bound, so an override accepting
/// `0.1.1` never applies.
#[test]
fn an_unused_override_is_named_in_the_error() {
    let (_dir, result, _) = resolve_case("unused-override");
    let error = result.unwrap_err();
    assert_eq!(error.code(), "unused-override");
    assert_eq!(
        error.to_string(),
        format!("overrides that apply in no closure: {GAUGE} for .")
    );
    let expected = Override {
        used_by: UsedBy::Root(".".to_owned()),
        iri: GAUGE.to_owned(),
        constraint: "0.1.0".to_owned(),
        accept: "0.1.1".to_owned(),
        reason: "Not needed".to_owned(),
    };
    assert_eq!(unused_overrides(Err(error)), [expected]);
}

/// Root `.` uses gauge-library at `0.2.0`, with `0.1.0` bound. The second override applies; the
/// first and third name usages that don't exist.
#[test]
fn every_unused_override_is_listed_in_file_order() {
    let mut edits = root_using_gauge_at("0.2.0");
    edits["overrides"] = json!([
        override_json(".", UNITS, "0.3.0", "0.1.0"),
        override_json(".", GAUGE, "0.2.0", "0.1.0"),
        override_json(COMPONENT, GAUGE, "0.2.0", "0.1.0"),
    ]);
    let (_dir, result) = resolve_edited(&edits);
    let root = UsedBy::Root(".".to_owned());
    let component = UsedBy::Package(COMPONENT.to_owned());
    assert_eq!(
        unused_overrides(result),
        [
            override_of(root, UNITS, "0.3.0", "0.1.0"),
            override_of(component, GAUGE, "0.2.0", "0.1.0"),
        ]
    );
}

/// The override applies in the closure of [`TEST_RIG`] only, which is enough.
#[test]
fn an_override_that_applies_in_one_closure_is_used() {
    let mut edits = with_test_rig("0.2.0");
    edits["overrides"] = json!([override_json(TEST_RIG, GAUGE, "0.2.0", "0.1.0")]);
    let (_dir, result) = resolve_edited(&edits);
    let closures = closures(result);
    assert!(closures["."].overrides.is_empty());
    assert_eq!(closures[TEST_RIG].overrides.len(), 1);
}

/// The override names root `.`'s usage of gauge-library at `0.1.0` and accepts `0.1.0`, the
/// bound version. The usage is satisfied without it, so it never applies.
#[test]
fn an_override_of_a_satisfied_usage_is_unused() {
    let edits = json!({"overrides": [override_json(".", GAUGE, "0.1.0", "0.1.0")]});
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(unused_overrides(result).len(), 1);
}

/// The sources file has both an unused override and an unused root binding.
#[test]
fn unused_overrides_are_reported_before_unused_root_bindings() {
    let edits = json!({
        "overrides": [override_json(".", GAUGE, "0.1.0", "0.1.1")],
        "root_bindings": [units_directory_binding(EXTRA, Some("."))],
    });
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(unused_overrides(result).len(), 1);
}

/// The vector's cycle, and an unused override as well. Step 7 comes before step 8.
#[test]
fn cycles_are_reported_before_unused_inputs() {
    let (state, _) = resolution_case("package-cycle");
    let edits = json!({"overrides": [override_json(".", GAUGE, "0.1.0", "0.1.1")]});
    let (_dir, result) = resolve_state(&patched(&state, &edits), ResolveLimits::default());
    assert_eq!(cycle(result), (".".to_owned(), owned(&[COMPONENT, UNITS])));
}

/// Root `.` binds extra-library, which nothing in its closure uses.
#[test]
fn an_unused_root_binding_is_named_in_the_error() {
    let (_dir, result, _) = resolve_case("unused-root-binding");
    let error = result.unwrap_err();
    assert_eq!(error.code(), "unused-root-binding");
    assert_eq!(
        error.to_string(),
        format!("root bindings nothing in their root's closure uses: {EXTRA} for root .")
    );
    let expected = RootBinding {
        root: ".".to_owned(),
        binding: path_binding(EXTRA, "libs/component-library", PathKind::Live),
    };
    assert_eq!(unused_root_bindings(Err(error)), [expected]);
}

/// Root `.` binds extra-library, units-library and [`UNUSED`]. Only units-library is reached.
#[test]
fn every_unused_root_binding_is_listed_in_file_order() {
    let edits = json!({
        "root_bindings": [
            units_directory_binding(EXTRA, Some(".")),
            units_directory_binding(UNITS, Some(".")),
            units_directory_binding(UNUSED, Some(".")),
        ],
    });
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        unused_root_bindings(result),
        [
            units_root_binding(EXTRA, "."),
            units_root_binding(UNUSED, ".")
        ]
    );
}

/// Root `.` reaches units-library, but [`TEST_RIG`] doesn't, so a root binding of units-library
/// for [`TEST_RIG`] is unused. A root binding is scoped to its own root's closure.
#[test]
fn a_root_binding_reached_only_in_another_roots_closure_is_unused() {
    let mut edits = with_test_rig("0.1.0");
    edits["root_bindings"] = json!([units_directory_binding(UNITS, Some(TEST_RIG))]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        unused_root_bindings(result),
        [units_root_binding(UNITS, TEST_RIG)]
    );
}

/// Root `.` binds units-library, which its closure reaches through component-library.
#[test]
fn a_root_binding_its_root_reaches_is_used() {
    let edits = json!({"root_bindings": [units_directory_binding(UNITS, Some("."))]});
    let (_dir, result) = resolve_edited(&edits);
    assert!(result.is_ok(), "{result:?}");
}

// ---- Paths from the root to a failure

/// The path of an `unbound-iri` error. Panics, showing `result`, if it is anything else.
fn unbound_via(result: Result<Resolution, ResolveError>) -> Vec<String> {
    match result {
        Err(ResolveError::UnboundIri { via, .. }) => via,
        other => panic!("not unbound-iri: {other:?}"),
    }
}

/// The owner and path of a `version-mismatch` error. Panics, showing `result`, if it is
/// anything else.
fn mismatch_via(result: Result<Resolution, ResolveError>) -> (String, Vec<String>) {
    match result {
        Err(ResolveError::VersionMismatch(details)) => (details.owner, details.via),
        other => panic!("not version-mismatch: {other:?}"),
    }
}

/// Root `.` uses component-library, which uses units-library, which uses the unbound
/// meter-library.
#[test]
fn an_unbound_iri_names_the_packages_between_the_root_and_it() {
    let (_dir, result) = resolve_edited(&units_using(&[METER]));
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "{METER}, reached from root . through {COMPONENT} -> {UNITS}, has no binding and no \
             provider-set entry"
        )
    );
    assert_eq!(unbound_via(Err(error)), owned(&[COMPONENT, UNITS]));
}

/// meter-library is reached through component-library and units-library, and through
/// gauge-library alone. The walk is breadth first, so it reaches it the short way first, though
/// the long way starts with the root's first usage.
#[test]
fn the_path_to_a_failure_is_the_shortest_one() {
    let mut edits = units_using(&[METER]);
    edits["objects"] = gauge_using(&[METER]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(unbound_via(result), owned(&[GAUGE]));
}

#[test]
fn every_walk_error_has_the_path() {
    // The Git binding of gauge-library, with no stored content, used by units-library.
    let mut edits = units_using(&[GAUGE]);
    edits["objects"] = json!({GAUGE: null});
    edits["tree"][".project.json"] = manifest("vehicle-model", "0.1.0", &[(COMPONENT, None)]);
    let (_dir, result) = resolve_edited(&edits);
    match result {
        Err(ResolveError::UnavailableOrigin { iri, via, .. }) => {
            assert_eq!(iri, GAUGE);
            assert_eq!(via, owned(&[COMPONENT, UNITS]));
        }
        other => panic!("not unavailable-origin: {other:?}"),
    }

    // A live binding of meter-library, used by units-library, to a directory with no project.
    let mut edits = units_using(&[METER]);
    let mut bindings = freshness_base()["bindings"].clone();
    bindings.as_array_mut().unwrap().push(json!({
        "iri": METER,
        "kind": "live",
        "origin": {"path": METER_DIRECTORY},
    }));
    edits["bindings"] = bindings;
    let (_dir, result) = resolve_edited(&edits);
    let error = result.unwrap_err();
    assert!(
        error.to_string().contains(&format!(
            "reached from root . through {COMPONENT} -> {UNITS}, holds no project"
        )),
        "{error}"
    );
    match error {
        ResolveError::LivePackageMissing { via, .. } => {
            assert_eq!(via, owned(&[COMPONENT, UNITS]));
        }
        other => panic!("not live-package-missing: {other:?}"),
    }
}

/// The mismatch in component-library's tree is reached through the live package, and the one in
/// the captured units-library through component-library and then units-library itself.
#[test]
fn a_version_mismatch_has_the_path_to_the_owner_of_its_list() {
    let edits = json!({
        "tree": {
            "libs/component-library/.project.json":
                manifest("component-library", "0.1.0", &[(UNITS, Some("0.2.0"))]),
        },
    });
    let (_dir, result) = resolve_edited(&edits);
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "libs/component-library uses {UNITS} at 0.2.0, and root . binds 0.1.0 (root . \
             reaches it through {COMPONENT})"
        )
    );
    assert_eq!(
        mismatch_via(Err(error)),
        ("libs/component-library".to_owned(), owned(&[COMPONENT]))
    );

    let edits = json!({
        "tree": {
            "vendor/units-library/.project.json":
                manifest("units-library", "0.1.0", &[(GAUGE, Some("0.2.0"))]),
        },
    });
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        mismatch_via(result),
        (UNITS.to_owned(), owned(&[COMPONENT, UNITS]))
    );
}

/// The root's own tree has no path, even when the root is also a live package that a longer
/// path reaches.
#[test]
fn a_version_mismatch_in_the_roots_tree_has_no_path() {
    let mut edits = root_using_gauge_at("0.2.0");
    edits["roots"] = json!([SECOND_ROOT]);
    edits["tree"]["libs/component-library/.project.json"] =
        manifest("component-library", "0.1.0", &[(GAUGE, Some("0.2.0"))]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(mismatch_via(result), (SECOND_ROOT.to_owned(), vec![]));
}

/// extra-library is a second live binding of component-library's directory, so two packages own
/// its tree. The path goes through the one with the shorter path, and between equals, the first
/// by IRI, whatever the order of the root's usages.
#[test]
fn a_tree_with_two_owners_has_the_shortest_path_first_by_iri() {
    let mut bindings = freshness_base()["bindings"].clone();
    bindings.as_array_mut().unwrap().push(json!({
        "iri": EXTRA,
        "kind": "live",
        "origin": {"path": "libs/component-library"},
    }));
    let component = manifest("component-library", "0.1.0", &[(UNITS, Some("0.2.0"))]);
    // Each entry is the root's usages, and the path to the tree the mismatch reports.
    let cases: [(&[&str], &[&str]); 2] = [
        (&[EXTRA, COMPONENT], &[COMPONENT]),
        (&[GAUGE, EXTRA], &[EXTRA]),
    ];
    for (usages, expected) in cases {
        let usages: Vec<(&str, Option<&str>)> = usages.iter().map(|iri| (*iri, None)).collect();
        let mut edits = root_using(&usages);
        edits["tree"]["libs/component-library/.project.json"] = component.clone();
        edits["bindings"] = bindings.clone();
        // gauge-library uses component-library, so that path is longer.
        edits["objects"] = gauge_using(&[COMPONENT]);
        let (_dir, result) = resolve_edited(&edits);
        let (owner, via) = mismatch_via(result);
        assert_eq!(owner, "libs/component-library");
        assert_eq!(via, owned(expected), "{usages:?}");
    }
}

// ---- Differences between closures

/// The differences of a resolution that must succeed.
fn differences(result: Result<Resolution, ResolveError>) -> Vec<Difference> {
    match result {
        Ok(resolution) => resolution.differences().to_vec(),
        Err(error) => panic!("resolution failed: {error:?}"),
    }
}

/// A captured copy of gauge-library at `vendor/gauge-copy`, for a root binding of
/// [`TEST_RIG`].
fn with_gauge_copy(edits: &mut Value) {
    edits["tree"]["vendor/gauge-copy/.project.json"] = manifest("gauge-library", "0.1.0", &[]);
    edits["root_bindings"] = json!([{
        "root": TEST_RIG,
        "iri": GAUGE,
        "kind": "captured",
        "origin": {"path": "vendor/gauge-copy"},
    }]);
}

#[test]
fn a_single_root_has_no_differences() {
    let (_dir, result) = resolve_state(&freshness_base(), ResolveLimits::default());
    assert!(differences(result).is_empty());
}

/// [`TEST_RIG`] binds gauge-library to a copy, and `.` keeps the workspace binding.
#[test]
fn a_root_binding_to_another_package_is_a_difference() {
    let mut edits = with_test_rig("0.1.0");
    with_gauge_copy(&mut edits);
    let (dir, result) = resolve_edited(&edits);
    let expected = Difference {
        iri: GAUGE.to_owned(),
        variants: vec![
            Variant {
                package: captured(dir.path(), "objects/gauge-library", "0.1.0", vec![]),
                roots: BTreeMap::from([(".".to_owned(), Choice::WorkspaceBinding)]),
            },
            Variant {
                package: captured(dir.path(), "vendor/gauge-copy", "0.1.0", vec![]),
                roots: BTreeMap::from([(TEST_RIG.to_owned(), Choice::RootBinding)]),
            },
        ],
    };
    assert_eq!(differences(result), [expected]);
}

/// [`TEST_RIG`]'s root binding names the same directory as the workspace binding, so both
/// closures record the same package.
#[test]
fn a_root_binding_to_the_same_package_is_no_difference() {
    let mut edits = with_test_rig("0.1.0");
    edits["root_bindings"] = json!([{
        "root": TEST_RIG,
        "iri": GAUGE,
        "kind": "captured",
        "origin": {"path": "objects/gauge-library"},
    }]);
    let (_dir, result) = resolve_edited(&edits);
    assert!(differences(result).is_empty());
}

/// Root `.` gets units-library from the workspace's provider set. [`TEST_RIG`] selects no set and
/// binds it to its directory instead.
#[test]
fn a_root_selection_and_a_root_binding_cause_a_difference() {
    let edits = json!({
        "roots": [".", TEST_RIG],
        "bindings": bindings_without_units(),
        "tree": {
            "apps/test-rig/.project.json": manifest("test-rig", "0.1.0", &[(UNITS, Some("0.1.0"))]),
        },
        "root_bindings": [units_directory_binding(UNITS, Some(TEST_RIG))],
        "root_provider_sets": [{"root": TEST_RIG, "providerSet": null}],
    });
    let (_dir, result) = resolve_state(&providing_units(&edits), ResolveLimits::default());
    let differences = differences(result);
    assert_eq!(differences.len(), 1, "{differences:?}");
    assert_eq!(differences[0].iri, UNITS);
    let variants = &differences[0].variants;
    assert!(matches!(variants[0].package, Package::Provided { .. }));
    assert_eq!(
        variants[0].roots,
        BTreeMap::from([(".".to_owned(), Choice::WorkspaceSelection)])
    );
    assert_eq!(
        variants[1].roots,
        BTreeMap::from([(TEST_RIG.to_owned(), Choice::RootBinding)])
    );
}

/// Three roots: two keep the workspace binding of gauge-library and [`TEST_RIG`] binds a copy.
/// Each variant lists every root that records it.
#[test]
fn a_variant_lists_every_root_that_records_it() {
    let mut edits = with_test_rig("0.1.0");
    with_gauge_copy(&mut edits);
    edits["roots"] = json!([".", "apps/bench", TEST_RIG]);
    edits["tree"]["apps/bench/.project.json"] =
        manifest("bench", "0.1.0", &[(GAUGE, Some("0.1.0"))]);
    let (_dir, result) = resolve_edited(&edits);
    let differences = differences(result);
    let roots: Vec<Vec<&str>> = differences[0]
        .variants
        .iter()
        .map(|v| v.roots.keys().map(String::as_str).collect())
        .collect();
    assert_eq!(roots, [vec![".", "apps/bench"], vec![TEST_RIG]]);
}

/// units-library uses gauge-library at `0.1.0`. [`TEST_RIG`] binds gauge-library to a copy at
/// `0.2.0` and overrides the usage. units-library's usage then has another result in each
/// closure, but it is the same package, so only gauge-library differs.
#[test]
fn a_package_whose_usage_results_differ_is_no_difference() {
    let mut edits = units_using(&[]);
    edits["tree"]["vendor/units-library/.project.json"] =
        manifest("units-library", "0.1.0", &[(GAUGE, Some("0.1.0"))]);
    edits["roots"] = json!([".", TEST_RIG]);
    edits["tree"]["apps/test-rig/.project.json"] = manifest(
        "test-rig",
        "0.1.0",
        &[(UNITS, Some("0.1.0")), (GAUGE, Some("0.2.0"))],
    );
    edits["tree"]["vendor/gauge-copy/.project.json"] = manifest("gauge-library", "0.2.0", &[]);
    edits["root_bindings"] = json!([{
        "root": TEST_RIG,
        "iri": GAUGE,
        "kind": "captured",
        "origin": {"path": "vendor/gauge-copy"},
    }]);
    edits["overrides"] = json!([override_json(UNITS, GAUGE, "0.1.0", "0.2.0")]);
    let (_dir, result) = resolve_edited(&edits);
    let differences = differences(result);
    let iris: Vec<&str> = differences.iter().map(|d| d.iri.as_str()).collect();
    assert_eq!(iris, [GAUGE]);
}

// ---- Version mismatches: every requirement (sources.md section 6, Diagnostics)

/// The details of a `version-mismatch` error. Panics, showing `result`, if it is anything else.
fn mismatch_details(result: Result<Resolution, ResolveError>) -> VersionMismatch {
    match result {
        Err(ResolveError::VersionMismatch(details)) => *details,
        other => panic!("not version-mismatch: {other:?}"),
    }
}

/// A requirement owned by `owner`, reached through `via`, at `constraint`, with `result`. A
/// result of `None` is a mismatch.
fn requirement(
    owner: &str,
    via: &[&str],
    constraint: Option<&str>,
    result: Option<UsageResult>,
) -> UsageRequirement {
    UsageRequirement {
        owner: owner.to_owned(),
        via: owned(via),
        version_constraint: constraint.map(str::to_owned),
        result,
    }
}

/// Edits making component-library's tree use units-library at `constraint`.
fn component_using_units_at(constraint: &str) -> Value {
    json!({
        "tree": {
            "libs/component-library/.project.json":
                manifest("component-library", "0.1.0", &[(UNITS, Some(constraint))]),
        },
    })
}

/// The stored gauge-library, using `usages`. The harness binds it as a captured path (decision
/// D2).
fn gauge_with(usages: &[(&str, Option<&str>)]) -> Value {
    json!({GAUGE: {".project.json": manifest("gauge-library", "0.1.0", usages)}})
}

/// A diamond: component-library uses units-library at `0.2.0` and gauge-library at `0.1.0`, and
/// `0.1.0` is bound. Both sides are named, each with the package the root reaches it through.
/// component-library's tree comes before the captured gauge-library, so its usage is the first
/// that fails.
#[test]
fn a_version_mismatch_names_both_sides_of_a_conflict() {
    let mut edits = component_using_units_at("0.2.0");
    edits["objects"] = gauge_with(&[(UNITS, Some("0.1.0"))]);
    let (_dir, result) = resolve_edited(&edits);
    let details = mismatch_details(result);
    assert_eq!(details.owner, "libs/component-library");
    assert_eq!(details.via, owned(&[COMPONENT]));
    assert_eq!(details.iri, UNITS);
    assert_eq!(details.chosen_by, Choice::WorkspaceBinding);
    assert_eq!(
        details.requirements,
        [
            requirement("libs/component-library", &[COMPONENT], Some("0.2.0"), None),
            requirement(GAUGE, &[GAUGE], Some("0.1.0"), Some(UsageResult::Satisfied)),
        ]
    );
}

/// Here the captured gauge-library's usage fails and component-library's tree is satisfied. Trees
/// still come first, so the failing usage isn't the first requirement.
#[test]
fn requirements_list_trees_before_captured_packages() {
    let edits = json!({"objects": gauge_with(&[(UNITS, Some("0.2.0"))])});
    let (_dir, result) = resolve_edited(&edits);
    let details = mismatch_details(result);
    assert_eq!(details.owner, GAUGE);
    assert_eq!(details.via, owned(&[GAUGE]));
    assert_eq!(
        details.requirements,
        [
            requirement(
                "libs/component-library",
                &[COMPONENT],
                Some("0.1.0"),
                Some(UsageResult::Satisfied)
            ),
            requirement(GAUGE, &[GAUGE], Some("0.2.0"), None),
        ]
    );
}

/// Root `.` uses units-library with a constraint that isn't exact and with none, gauge-library's
/// mismatch is overridden, and component-library's tree mismatches. Every usage of
/// units-library is listed with its result, the root's tree first in path order.
#[test]
fn every_requirement_has_its_result() {
    let mut edits = root_using(&[
        (COMPONENT, Some("0.1.0")),
        (GAUGE, Some("0.1.0")),
        (UNITS, Some("^0.1.0")),
        (UNITS, None),
    ]);
    edits["tree"]["libs/component-library/.project.json"] =
        manifest("component-library", "0.1.0", &[(UNITS, Some("0.2.0"))]);
    edits["objects"] = gauge_with(&[(UNITS, Some("0.3.0"))]);
    edits["overrides"] = json!([override_json(GAUGE, UNITS, "0.3.0", "0.1.0")]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        mismatch_details(result).requirements,
        [
            requirement(".", &[], Some("^0.1.0"), Some(UsageResult::Unsupported)),
            requirement(".", &[], None, Some(UsageResult::Unconstrained)),
            requirement("libs/component-library", &[COMPONENT], Some("0.2.0"), None),
            requirement(
                GAUGE,
                &[GAUGE],
                Some("0.3.0"),
                Some(UsageResult::Overridden)
            ),
        ]
    );
}

/// component-library and gauge-library both use units-library at versions other than the bound
/// `0.1.0`. The mismatch is reported at the first, and both are listed as mismatches.
#[test]
fn every_mismatch_of_the_iri_is_listed() {
    let mut edits = component_using_units_at("0.2.0");
    edits["objects"] = gauge_with(&[(UNITS, Some("0.3.0"))]);
    let (_dir, result) = resolve_edited(&edits);
    let details = mismatch_details(result);
    assert_eq!(details.owner, "libs/component-library");
    assert_eq!(
        details.requirements,
        [
            requirement("libs/component-library", &[COMPONENT], Some("0.2.0"), None),
            requirement(GAUGE, &[GAUGE], Some("0.3.0"), None),
        ]
    );
}

/// A usage of another IRI in the same lists isn't a requirement of units-library.
#[test]
fn requirements_name_only_the_mismatched_iri() {
    let mut edits = component_using_units_at("0.2.0");
    edits["tree"]["libs/component-library/.project.json"] = manifest(
        "component-library",
        "0.1.0",
        &[(GAUGE, Some("0.1.0")), (UNITS, Some("0.2.0"))],
    );
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(
        mismatch_details(result).requirements,
        [requirement(
            "libs/component-library",
            &[COMPONENT],
            Some("0.2.0"),
            None
        )]
    );
}

/// Root `.` binds units-library itself, so a root binding chose the version.
#[test]
fn a_root_binding_behind_the_bound_version_is_named() {
    let mut edits = component_using_units_at("0.2.0");
    edits["root_bindings"] = json!([units_directory_binding(UNITS, Some("."))]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(mismatch_details(result).chosen_by, Choice::RootBinding);
}

/// units-library comes from the workspace's provider set at `0.1.0`, then from the same set
/// selected by root `.` itself.
#[test]
fn a_provider_set_behind_the_bound_version_is_named() {
    let mut edits = component_using_units_at("0.2.0");
    edits["bindings"] = bindings_without_units();
    let (_dir, result) = resolve_state(&providing_units(&edits), ResolveLimits::default());
    assert_eq!(
        mismatch_details(result).chosen_by,
        Choice::WorkspaceSelection
    );

    edits["root_provider_sets"] = json!([{"root": ".", "providerSet": selection_of(&units_set())}]);
    let (_dir, result) = resolve_state(&providing_units(&edits), ResolveLimits::default());
    assert_eq!(mismatch_details(result).chosen_by, Choice::RootSelection);
}

// ---- Package cycles: the entry and the way around (sources.md section 6, Diagnostics)

/// The cycles of a `package-cycle` error. Panics, showing `result`, if it is anything else.
fn cycles(result: Result<Resolution, ResolveError>) -> Vec<Cycle> {
    match result {
        Err(ResolveError::PackageCycle { cycles, .. }) => cycles,
        other => panic!("not package-cycle: {other:?}"),
    }
}

/// A cycle whose entry the root reaches through `via`, going around `path` from the entry.
fn way(via: &[&str], path: &[&str]) -> Cycle {
    Cycle {
        via: owned(via),
        path: owned(path),
    }
}

/// The IRIs of `usages`, each without a constraint, for [`manifest`].
fn unconstrained<'a>(usages: &[&'a str]) -> Vec<(&'a str, Option<&'a str>)> {
    usages.iter().map(|iri| (*iri, None)).collect()
}

/// Edits giving root `.` and each library the usages listed for it, each without a constraint.
/// component-library is live and units-library a captured path, as in the freshness base state.
/// gauge-library is the stored captured package, and meter-library a captured path at
/// [`METER_DIRECTORY`].
fn graph(
    root: &[&str],
    component: &[&str],
    units: &[&str],
    gauge: &[&str],
    meter: &[&str],
) -> Value {
    let mut bindings = freshness_base()["bindings"].clone();
    bindings.as_array_mut().unwrap().push(json!({
        "iri": METER,
        "kind": "captured",
        "origin": {"path": METER_DIRECTORY},
    }));
    let mut edits = root_using(&unconstrained(root));
    let tree = &mut edits["tree"];
    tree["libs/component-library/.project.json"] =
        manifest("component-library", "0.1.0", &unconstrained(component));
    tree["vendor/units-library/.project.json"] =
        manifest("units-library", "0.1.0", &unconstrained(units));
    tree[format!("{METER_DIRECTORY}/.project.json")] =
        manifest("meter-library", "0.1.0", &unconstrained(meter));
    edits["objects"] = gauge_using(gauge);
    edits["bindings"] = bindings;
    edits
}

/// The vector's cycle. Root `.` uses component-library, which uses units-library, which uses
/// component-library again.
#[test]
fn a_package_cycle_names_its_cycle_from_the_entry() {
    let (_dir, result, _) = resolve_case("package-cycle");
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "packages {COMPONENT}, {UNITS} of root . form a cycle: \
             {COMPONENT} -> {UNITS} -> {COMPONENT}"
        )
    );
    assert_eq!(cycles(Err(error)), [way(&[], &[COMPONENT, UNITS])]);
}

/// The root uses only units-library, so it is nearer than component-library, whose IRI comes
/// first.
#[test]
fn the_entry_is_the_member_nearest_the_root() {
    let edits = graph(&[UNITS], &[UNITS], &[COMPONENT], &[], &[]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycles(result), [way(&[], &[UNITS, COMPONENT])]);
}

/// The root uses gauge-library before component-library, so both are as near and the walk
/// reaches gauge-library first. The entry is still the first by IRI.
#[test]
fn among_members_as_near_the_entry_is_the_first_by_iri() {
    let edits = graph(&[GAUGE, COMPONENT], &[GAUGE], &[], &[COMPONENT], &[]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycles(result), [way(&[], &[COMPONENT, GAUGE])]);
}

/// The root of `libs/component-library` is the live package component-library, which the walk
/// reaches through units-library. So units-library is nearer, and is the entry.
#[test]
fn a_root_that_is_on_its_own_cycle_is_entered_from_the_root() {
    let mut edits = units_using(&[COMPONENT]);
    edits["roots"] = json!([SECOND_ROOT]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycles(result), [way(&[], &[UNITS, COMPONENT])]);
}

#[test]
fn a_package_that_uses_itself_has_a_way_around_of_one() {
    let captured = graph(&[COMPONENT], &[UNITS], &[UNITS], &[], &[]);
    let (_dir, result) = resolve_edited(&captured);
    assert_eq!(cycles(result), [way(&[COMPONENT], &[UNITS])]);

    let live = graph(&[COMPONENT], &[COMPONENT], &[], &[], &[]);
    let (_dir, result) = resolve_edited(&live);
    assert_eq!(cycles(result), [way(&[], &[COMPONENT])]);
}

/// The root reaches gauge-library through component-library and units-library, and
/// gauge-library and meter-library use each other.
#[test]
fn a_cycle_reached_through_a_chain_names_the_path_to_its_entry() {
    let edits = graph(&[COMPONENT], &[UNITS], &[GAUGE], &[METER], &[GAUGE]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycles(result), [way(&[COMPONENT, UNITS], &[GAUGE, METER])]);
}

/// units-library uses gauge-library, which uses meter-library, which uses units-library.
#[test]
fn a_three_package_cycle_goes_all_the_way_around() {
    let edits = graph(&[COMPONENT], &[UNITS], &[GAUGE], &[METER], &[UNITS]);
    let (_dir, result) = resolve_edited(&edits);
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "packages {GAUGE}, {METER}, {UNITS} of root . form a cycle: \
             {UNITS} -> {GAUGE} -> {METER} -> {UNITS}"
        )
    );
    assert_eq!(
        cycles(Err(error)),
        [way(&[COMPONENT], &[UNITS, GAUGE, METER])]
    );
}

/// From units-library, the way through gauge-library comes first in usage order but is longer
/// than the way through meter-library alone.
#[test]
fn the_way_around_is_the_shortest_in_the_component() {
    let edits = graph(&[COMPONENT], &[UNITS], &[GAUGE, METER], &[METER], &[UNITS]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycles(result), [way(&[COMPONENT], &[UNITS, METER])]);
}

/// units-library uses meter-library before gauge-library, and both use units-library. The two
/// ways around are as short, so the first in usage order is named, not the first by IRI.
#[test]
fn among_ways_as_short_the_first_in_usage_order_is_named() {
    let edits = graph(&[COMPONENT], &[UNITS], &[METER, GAUGE], &[UNITS], &[UNITS]);
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(cycles(result), [way(&[COMPONENT], &[UNITS, METER])]);
}

/// component-library uses itself, and gauge-library and units-library use each other. The root
/// uses gauge-library first, but the cycles are in the order of their entries' IRIs.
#[test]
fn each_component_names_one_cycle_in_order_of_its_entry() {
    let edits = graph(
        &[GAUGE, COMPONENT],
        &[COMPONENT, UNITS],
        &[GAUGE],
        &[UNITS],
        &[],
    );
    let (_dir, result) = resolve_edited(&edits);
    let error = result.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "packages {COMPONENT}, {GAUGE}, {UNITS} of root . form a cycle: \
             {COMPONENT} -> {COMPONENT}; {GAUGE} -> {UNITS} -> {GAUGE}"
        )
    );
    assert_eq!(
        cycles(Err(error)),
        [way(&[], &[COMPONENT]), way(&[], &[GAUGE, UNITS])]
    );
}

// ---- JSON limits on manifests (sources.md section 6, Links and limits)

/// Limits small enough for a padded manifest to exceed, and large enough for every other file
/// of the freshness base state.
const SMALL_JSON: JsonLimits = JsonLimits {
    max_bytes: 8192,
    max_depth: 64,
};

/// Edits making the base state's `.project.json` at `path` one byte longer than
/// [`SMALL_JSON`] allows, by padding it with spaces. It is still a valid manifest.
fn oversized_manifest(path: &str) -> Value {
    let mut text = serde_json::to_string_pretty(&freshness_base()["tree"][path]["json"]).unwrap();
    text.push_str(&" ".repeat(SMALL_JSON.max_bytes + 1 - text.len()));
    json!({"tree": {path: text}})
}

/// Whether `source` is the error of a manifest over `maxJsonBytes`.
fn over_max_json_bytes(source: &ReadManifestError) -> bool {
    matches!(
        source,
        ReadManifestError::Limit {
            source: ReadError::MaxJsonBytes,
            ..
        }
    )
}

#[test]
fn the_base_state_resolves_within_the_small_limits() {
    let (_dir, result) = resolve_state(&freshness_base(), with_json(SMALL_JSON));
    assert!(result.is_ok(), "{result:?}");
}

#[test]
fn a_root_manifest_over_a_limit_is_an_invalid_root_manifest() {
    let state = patched(&freshness_base(), &oversized_manifest(".project.json"));
    let (_dir, result) = resolve_state(&state, with_json(SMALL_JSON));
    match result {
        Err(ResolveError::InvalidRootManifest { root, source }) => {
            assert_eq!(root, ".");
            assert!(over_max_json_bytes(&source), "{source:?}");
        }
        other => panic!("not invalid-root-manifest: {other:?}"),
    }
}

#[test]
fn a_package_manifest_over_a_limit_is_an_invalid_package_manifest() {
    let edits = oversized_manifest("libs/component-library/.project.json");
    let state = patched(&freshness_base(), &edits);
    let (_dir, result) = resolve_state(&state, with_json(SMALL_JSON));
    match result {
        Err(ResolveError::InvalidPackageManifest { iri, source, .. }) => {
            assert_eq!(iri, COMPONENT);
            assert!(over_max_json_bytes(&source), "{source:?}");
        }
        other => panic!("not invalid-package-manifest: {other:?}"),
    }
}

/// units-library is provided by the selected set, and its manifest is over the limit.
#[test]
fn an_entry_manifest_over_a_limit_is_invalid_provider_set_content() {
    let state = providing_units(&oversized_manifest("vendor/units-library/.project.json"));
    let (_dir, result) = resolve_state(&state, with_json(SMALL_JSON));
    match result {
        Err(ResolveError::ProviderSetContentInvalid { iri, source, .. }) => {
            assert_eq!(iri, UNITS);
            assert!(over_max_json_bytes(&source), "{source:?}");
        }
        other => panic!("not provider-set-content-invalid: {other:?}"),
    }
}

/// The resolver passes its limits to every manifest it reads, not the defaults. Depth is the
/// other limit, so it is checked too.
#[test]
fn a_manifest_nested_too_deep_for_the_given_limits_is_refused() {
    let limits = JsonLimits {
        max_depth: 8,
        ..JsonLimits::default()
    };
    let edits = json!({
        "tree": {
            "libs/component-library/.project.json":
                r#"{"name": "component-library", "version": "0.1.0", "x": [[[[[[[[]]]]]]]]}"#,
        },
    });
    let (_dir, result) = resolve_state(&patched(&freshness_base(), &edits), with_json(limits));
    match result {
        Err(ResolveError::InvalidPackageManifest { source, .. }) => assert!(
            matches!(
                source,
                ReadManifestError::Limit {
                    source: ReadError::MaxJsonDepth,
                    ..
                }
            ),
            "{source:?}"
        ),
        other => panic!("not invalid-package-manifest: {other:?}"),
    }
}

// ---- maxPackages (sources.md section 6, Links and limits; safety.md section 6)

/// The default limits, with `max_packages` packages allowed in each closure.
fn max_packages(max_packages: usize) -> ResolveLimits {
    ResolveLimits {
        max_packages,
        ..ResolveLimits::default()
    }
}

/// The root and limit of a `resource-limit:maxPackages` error. Panics, showing `result`, if it
/// is anything else.
fn over_max_packages(result: Result<Resolution, ResolveError>) -> (String, usize) {
    match result {
        Err(ResolveError::MaxPackages { root, limit }) => (root, limit),
        other => panic!("not resource-limit:maxPackages: {other:?}"),
    }
}

#[test]
fn the_default_limits_are_the_provisional_defaults() {
    let limits = ResolveLimits::default();
    let json = JsonLimits::default();
    assert_eq!(limits.json.max_bytes, json.max_bytes);
    assert_eq!(limits.json.max_depth, json.max_depth);
    assert_eq!(limits.max_packages, 10_000);
}

/// Root `.` of the base state records three packages: component-library, gauge-library and
/// units-library.
#[test]
fn a_closure_of_exactly_max_packages_resolves() {
    let (_dir, result) = resolve_state(&freshness_base(), max_packages(3));
    assert_eq!(closures(result)["."].packages.len(), 3);
}

#[test]
fn a_closure_over_max_packages_names_the_root_and_the_limit() {
    let (_dir, result) = resolve_state(&freshness_base(), max_packages(2));
    let error = result.unwrap_err();
    assert_eq!(error.code(), "resource-limit:maxPackages");
    let message = error.to_string();
    assert!(message.contains("root ."), "{message}");
    assert!(message.contains('2'), "{message}");
    assert!(error.source().is_none(), "{error:?}");
    assert_eq!(over_max_packages(Err(error)), (".".to_owned(), 2));
}

/// units-library comes from the provider set instead of a binding. Only two packages are bound,
/// so the closure is over a limit of two only if the provided one counts.
#[test]
fn provided_packages_count() {
    let state = providing_units(&json!({"bindings": bindings_without_units()}));
    let (_dir, result) = resolve_state(&state, max_packages(3));
    let closure = closures(result).remove(".").unwrap();
    assert!(matches!(closure.packages[UNITS], Package::Provided { .. }));

    let (_dir, result) = resolve_state(&state, max_packages(2));
    assert_eq!(over_max_packages(result), (".".to_owned(), 2));
}

/// Root `.` records three packages, the second root one (units-library), and a third root one
/// that no other closure has. Summed, or counted once across closures, that's five or four, but
/// each closure is within a limit of three.
#[test]
fn the_limit_applies_to_each_closure_on_its_own() {
    let mut bindings = freshness_base()["bindings"].clone();
    bindings
        .as_array_mut()
        .unwrap()
        .push(units_directory_binding(UNUSED, None));
    let edits = json!({
        "roots": [".", SECOND_ROOT, "other"],
        "bindings": bindings,
        "tree": {"other/.project.json": manifest("other", "1.0.0", &[(UNUSED, None)])},
    });
    let (_dir, result) = resolve_state(&patched(&freshness_base(), &edits), max_packages(3));
    let closures = closures(result);
    let sizes: Vec<usize> = closures.values().map(|c| c.packages.len()).collect();
    assert_eq!(sizes, [3, 1, 1]);
}

/// Both roots are over a limit of zero. The file lists them out of order, and `.` is reported
/// because roots are walked in UTF-8 order.
#[test]
fn the_first_root_over_max_packages_in_utf8_order_is_reported() {
    let edits = json!({"roots": [SECOND_ROOT, "."]});
    let (_dir, result) = resolve_state(&patched(&freshness_base(), &edits), max_packages(0));
    assert_eq!(over_max_packages(result), (".".to_owned(), 0));
}

/// units-library's version no longer meets component-library's constraint, which step 6 would
/// report. The limit is a step 5 failure, so it comes first.
#[test]
fn max_packages_is_reported_before_a_version_mismatch() {
    let edits = json!({
        "tree": {"vendor/units-library/.project.json": manifest("units-library", "0.2.0", &[])},
    });
    let state = patched(&freshness_base(), &edits);
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert_eq!(result.unwrap_err().code(), "version-mismatch");

    let (_dir, result) = resolve_state(&state, max_packages(2));
    assert_eq!(over_max_packages(result), (".".to_owned(), 2));
}

/// A root with no usages records no packages, so even a limit of zero allows it.
#[test]
fn a_root_without_packages_resolves_with_a_limit_of_zero() {
    let edits = json!({
        "bindings": [],
        "provider_set": null,
        "tree": {".project.json": manifest("vehicle-model", "0.1.0", &[])},
    });
    let (_dir, result) = resolve_state(&patched(&freshness_base(), &edits), max_packages(0));
    assert!(closures(result)["."].packages.is_empty());
}

// ---- Included trees of captured content (sources.md section 6)

/// A member of units-library whose path holds a backslash, which included-tree.md forbids (P3).
const BACKSLASH_MEMBER: &str = "vendor/units-library/model/Units\\Notes.sysml";

/// The tree errors `error` carries as its source, each as its code and paths. Panics if its source
/// isn't an [`IncludedTreeError::Invalid`].
fn tree_errors(error: &ResolveError) -> Vec<(String, Vec<String>)> {
    let source = error
        .source()
        .unwrap_or_else(|| panic!("no source: {error:?}"));
    match source.downcast_ref::<IncludedTreeError>() {
        Some(IncludedTreeError::Invalid { errors, .. }) => errors
            .iter()
            .map(|e| {
                let paths = e.paths().into_iter().map(str::to_owned).collect();
                (e.code().to_owned(), paths)
            })
            .collect(),
        other => panic!("source is not a tree error: {other:?}"),
    }
}

/// The tree error both vectors give: the backslash member, relative to the package root.
fn backslash_error() -> Vec<(String, Vec<String>)> {
    vec![(
        "backslash".to_owned(),
        vec!["model/Units\\Notes.sysml".to_owned()],
    )]
}

#[test]
fn a_captured_tree_with_an_error_is_unavailable_with_the_tree_error_as_its_source() {
    let (_dir, result, _) = resolve_case("captured-tree-error");
    let error = result.unwrap_err();
    assert!(
        matches!(&error, ResolveError::UnavailableOrigin { root, iri, via, .. }
            if root == "." && iri == UNITS && via == &[COMPONENT]),
        "{error:?}"
    );
    assert_eq!(tree_errors(&error), backslash_error());
}

#[test]
fn a_provided_tree_with_an_error_is_unavailable_with_the_tree_error_as_its_source() {
    let (dir, result, _) = resolve_case("provider-set-content-tree-error");
    let error = result.unwrap_err();
    let description = dir.path().join("providers/units-set.provider-set.json");
    assert!(
        matches!(&error, ResolveError::ProviderSetContentUnavailable { path, iri, .. }
            if *path == description && iri == UNITS),
        "{error:?}"
    );
    assert_eq!(tree_errors(&error), backslash_error());
}

#[test]
fn a_captured_package_with_no_project_has_no_tree_error() {
    // The project is looked for first, so the backslash member is never checked.
    let edits = json!({"tree": {
        "vendor/units-library/.project.json": null,
        BACKSLASH_MEMBER: "x\n",
    }});
    let (_dir, result) = resolve_edited(&edits);
    let error = result.unwrap_err();
    assert!(
        matches!(&error, ResolveError::UnavailableOrigin { iri, .. } if iri == UNITS),
        "{error:?}"
    );
    assert!(error.source().is_none(), "{error:?}");
}

#[test]
fn a_captured_manifest_is_checked_before_the_tree() {
    let edits = json!({"tree": {
        "vendor/units-library/.project.json": "{not json\n",
        BACKSLASH_MEMBER: "x\n",
    }});
    let (_dir, result) = resolve_edited(&edits);
    assert_eq!(result.unwrap_err().code(), "invalid-package-manifest");
}

#[test]
fn a_provided_manifest_is_checked_before_the_tree() {
    let (state, _) = resolution_case("provider-set-content-tree-error");
    let edits = json!({"tree": {"vendor/units-library/.project.json": "{not json\n"}});
    let (_dir, result) = resolve_state(&patched(&state, &edits), ResolveLimits::default());
    assert_eq!(result.unwrap_err().code(), "provider-set-content-invalid");
}

#[test]
fn a_provided_tree_is_checked_before_its_digest() {
    // The entry declares a digest that matches nothing, and the tree has an error. The tree error
    // comes first: content with a tree error has no digest to compare.
    let text = description(json!({"path": "vendor/units-library"}), "0.1.0")
        .replace(&digest_to_fill_in(), &"f".repeat(64));
    let edits = json!({"tree": {BACKSLASH_MEMBER: "x\n"}});
    let state = patched(&selecting_valid(&text), &edits);
    let (_dir, result) = resolve_state(&state, ResolveLimits::default());
    assert_eq!(
        result.unwrap_err().code(),
        "provider-set-content-unavailable"
    );
}

#[test]
fn an_entry_with_another_digest_is_a_content_mismatch() {
    // The version agrees, so only the digest differs.
    let text = description(json!({"path": "vendor/units-library"}), "0.1.0")
        .replace(&digest_to_fill_in(), &"f".repeat(64));
    let (_dir, result) = resolve_state(&selecting_valid(&text), ResolveLimits::default());
    assert_eq!(result.unwrap_err().code(), "provider-set-content-mismatch");
}

#[test]
fn a_provided_package_records_the_digest_its_entry_declares() {
    let state = providing_units(&json!({"bindings": bindings_without_units()}));
    let (dir, result) = resolve_state(&state, ResolveLimits::default());
    let closures = closures(result);
    let tree = read_included_tree(
        &dir.path().join("vendor/units-library"),
        JsonLimits::default(),
    )
    .unwrap();
    match &closures["."].packages[UNITS] {
        Package::Provided { digest, .. } => assert_eq!(*digest, tree.digest),
        other => panic!("{other:?}"),
    }
}

// ---- Links (sources.md section 6, Links and limits; safety.md section 4)

/// Tests of `path-through-link`. They make real symbolic links, so they run only on Unix.
#[cfg(unix)]
mod links {
    use super::*;
    use crate::common::{fixture, write_file};
    use std::os::unix::fs::symlink;

    /// The IRI that a `links` case binds to its path.
    const PKG: &str = "https://example.invalid/links/pkg.kpar";

    /// The path and the link of a `path-through-link` error. Panics, showing `result`, if it is
    /// anything else.
    fn through_link(result: Result<Resolution, ResolveError>) -> (String, String) {
        match result {
            Err(ResolveError::PathThroughLink { path, link }) => (path, link),
            other => panic!("not path-through-link: {other:?}"),
        }
    }

    /// Writes each file of `files`, a path mapped to its text, below `base`. `null` is no files.
    fn write_files(base: &Path, files: &Value) {
        let Some(files) = files.as_object() else {
            return;
        };
        for (path, text) in files {
            write_file(&base.join(path), text.as_str().unwrap());
        }
    }

    /// Makes a symbolic link at `link` in `workspace` to `target`, creating its parents.
    fn link_to(workspace: &Path, link: &str, target: &Path) {
        let link = workspace.join(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(target, link).unwrap();
    }

    /// Everything below `dir`, keyed by its path relative to `dir`. A file maps to its bytes, a
    /// link to its target, and a directory to nothing. Links are not followed.
    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut entries = BTreeMap::new();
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
                entries.insert(path.strip_prefix(dir).unwrap().to_path_buf(), contents);
            }
        }
        entries
    }

    /// The link of a `links` case that `path` passes through: the link at `path` itself or at
    /// one of the directories leading to it.
    fn link_on(case: &Value, path: &str) -> String {
        case["links"]
            .as_object()
            .unwrap()
            .keys()
            .find(|link| path == *link || path.starts_with(&format!("{link}/")))
            .unwrap()
            .clone()
    }

    /// Builds the workspace of a `links` case and resolves it.
    ///
    /// `root-is-link` makes the case's path the only root. Every other case makes it a live
    /// binding of [`PKG`], which root `.` uses without a constraint. Links to `outside:` point
    /// into a second temporary directory, which must be unchanged afterwards.
    fn run_links_case(case: &Value) {
        let name = case["name"].as_str().unwrap();
        let path = case["path"].as_str().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write_files(workspace.path(), &case["tree"]);
        write_files(outside.path(), &case["outside"]);
        for (link, target) in case["links"].as_object().into_iter().flatten() {
            let target = match target.as_str().unwrap().split_once(':') {
                Some(("outside", rest)) => outside.path().join(rest),
                Some(("workspace", rest)) => workspace.path().join(rest),
                _ => panic!("{name}: unknown link target {target}"),
            };
            link_to(workspace.path(), link, &target);
        }
        let mut sources = json!({
            "format": "project-sources-v1",
            "roots": ["."],
            "bindings": [{"iri": PKG, "kind": "live", "origin": {"path": path}}],
            "rootBindings": [],
            "overrides": [],
            "providerSet": null,
            "rootProviderSets": [],
        });
        if name == "root-is-link" {
            sources["roots"] = json!([path]);
            sources["bindings"] = json!([]);
        } else {
            let root = json!({"name": "ws", "version": "1.0.0", "usage": [{"resource": PKG}]});
            write_file(&workspace.path().join(".project.json"), &root.to_string());
        }
        write_file(&sources_file(workspace.path()), &sources.to_string());

        let before = snapshot(outside.path());
        let result = resolve(workspace.path(), ResolveLimits::default());
        assert_eq!(snapshot(outside.path()), before, "{name}: outside changed");
        match case["expected"].as_str().unwrap() {
            "ok" => assert!(result.is_ok(), "{name}: {result:?}"),
            code => {
                let error = result.unwrap_err();
                assert_eq!(error.code(), code, "{name}: {error:?}");
                assert_eq!(
                    through_link(Err(error)),
                    (path.to_owned(), link_on(case, path)),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn every_resolve_case_of_the_safety_links_group() {
        let text = fs::read_to_string(fixture("safety/cases.json")).unwrap();
        let vectors: Value = serde_json::from_str(&text).unwrap();
        let cases: Vec<&Value> = vectors["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| case["op"] == "resolve")
            .collect();
        assert_eq!(cases.len(), 5);
        for case in cases {
            run_links_case(case);
        }
    }

    /// Writes `state`, makes a link at `link` to `target` (both workspace paths), and resolves.
    /// Every target is inside the workspace, which doesn't make a link acceptable.
    fn resolve_with_link(
        state: &Value,
        link: &str,
        target: &str,
    ) -> Result<Resolution, ResolveError> {
        let dir = tempfile::tempdir().unwrap();
        write_workspace(state, dir.path());
        link_to(dir.path(), link, &dir.path().join(target));
        resolve(dir.path(), ResolveLimits::default())
    }

    /// A captured binding of units-library to `path`.
    fn units_at(path: &str) -> Value {
        json!({"iri": UNITS, "kind": "captured", "origin": {"path": path}})
    }

    #[test]
    fn path_through_link_names_the_path_and_the_link() {
        let edits = json!({"bindings": rebinding(UNITS, units_at("linked/units-library"))});
        let state = patched(&freshness_base(), &edits);
        let error = resolve_with_link(&state, "linked", "vendor").unwrap_err();
        assert_eq!(error.code(), "path-through-link");
        let message = error.to_string();
        assert!(message.contains("linked/units-library"), "{message}");
        assert!(error.source().is_none(), "{error:?}");
        assert_eq!(
            through_link(Err(error)),
            ("linked/units-library".to_owned(), "linked".to_owned())
        );
    }

    #[test]
    fn a_root_binding_through_a_link_is_refused() {
        let mut binding = units_at("linked/units-library");
        binding["root"] = Value::from(".");
        let edits = json!({"bindings": bindings_without_units(), "root_bindings": [binding]});
        let state = patched(&freshness_base(), &edits);
        assert_eq!(
            through_link(resolve_with_link(&state, "linked", "vendor")),
            ("linked/units-library".to_owned(), "linked".to_owned())
        );
    }

    /// A root whose path passes through a link deeper in, not at its last segment.
    #[test]
    fn a_second_root_through_a_link_is_refused() {
        let edits = json!({"roots": [".", "linked/component-library"]});
        let state = patched(&freshness_base(), &edits);
        assert_eq!(
            through_link(resolve_with_link(&state, "linked", "libs")),
            ("linked/component-library".to_owned(), "linked".to_owned())
        );
    }

    /// A link whose target doesn't exist is still a link. Followed, it would be a missing
    /// package instead.
    #[test]
    fn a_dangling_link_is_refused_rather_than_missing() {
        let binding = json!({"iri": COMPONENT, "kind": "live", "origin": {"path": "libs/gone"}});
        let state = patched(
            &freshness_base(),
            &json!({"bindings": rebinding(COMPONENT, binding)}),
        );
        assert_eq!(
            through_link(resolve_with_link(&state, "libs/gone", "nowhere")),
            ("libs/gone".to_owned(), "libs/gone".to_owned())
        );
    }

    /// Only a binding's directory path is checked for links, not the `.project.json` in it. A
    /// manifest that is itself a link isn't a regular file, so the directory holds no project.
    #[test]
    fn a_manifest_that_is_a_link_is_no_project_rather_than_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        write_workspace(&freshness_base(), dir.path());
        let manifest = dir.path().join("libs/component-library/.project.json");
        let target = dir.path().join("elsewhere/.project.json");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::rename(&manifest, &target).unwrap();
        symlink(&target, &manifest).unwrap();

        let error = resolve(dir.path(), ResolveLimits::default()).unwrap_err();
        match error {
            ResolveError::LivePackageMissing { iri, path, .. } => {
                assert_eq!(iri, COMPONENT);
                assert_eq!(path, dir.path().join("libs/component-library"));
            }
            other => panic!("not live-package-missing: {other:?}"),
        }
    }

    /// Only the segments of a path that resolution resolves are checked.
    #[test]
    fn a_link_on_no_resolved_path_is_not_refused() {
        let result = resolve_with_link(&freshness_base(), "docs/vendor", "vendor");
        assert!(result.is_ok(), "{result:?}");
    }

    /// The selected path, not its target, is what's written in the sources file.
    fn selecting_at(text: &str, path: &str) -> Value {
        let selection = json!({"path": path, "sha256": sha256_hex(text.as_bytes())});
        patched(&selecting_valid(text), &json!({"provider_set": selection}))
    }

    /// The set provides units-library, which is also bound, so step 4 would find it ambiguous.
    /// The link is met first, in step 2.
    #[test]
    fn a_selection_through_a_link_is_refused_in_step_2() {
        let state = selecting_at(&units_set(), "linked/test.provider-set.json");
        assert_eq!(
            through_link(resolve_with_link(&state, "linked", "providers")),
            (
                "linked/test.provider-set.json".to_owned(),
                "linked".to_owned()
            )
        );
    }

    /// A selection's last segment is the description itself. As a link, it is refused like any
    /// other segment, rather than as an unreadable description (assumption: the whole selected
    /// path is checked, as for a path origin).
    #[test]
    fn a_selected_description_that_is_a_link_is_refused() {
        let path = "providers/linked.provider-set.json";
        let state = selecting_at(&units_set(), path);
        assert_eq!(
            through_link(resolve_with_link(&state, path, DESCRIPTION)),
            (path.to_owned(), path.to_owned())
        );
    }

    #[test]
    fn a_root_selection_through_a_link_is_refused() {
        let text = units_set();
        let selection = json!({
            "path": "linked/test.provider-set.json",
            "sha256": sha256_hex(text.as_bytes()),
        });
        let edits = json!({
            "provider_set": null,
            "root_provider_sets": [{"root": ".", "providerSet": selection}],
        });
        let state = patched(&selecting_valid(&text), &edits);
        assert_eq!(
            through_link(resolve_with_link(&state, "linked", "providers")),
            (
                "linked/test.provider-set.json".to_owned(),
                "linked".to_owned()
            )
        );
    }

    /// As in step 2, units-library would be ambiguous in step 4, so the link is met first, in
    /// step 3.
    #[test]
    fn an_entry_origin_through_a_link_is_refused_in_step_3() {
        let text = description(json!({"path": "linked/units-library"}), "0.1.0");
        assert_eq!(
            through_link(resolve_with_link(
                &selecting_valid(&text),
                "linked",
                "vendor"
            )),
            ("linked/units-library".to_owned(), "linked".to_owned())
        );
    }
}
