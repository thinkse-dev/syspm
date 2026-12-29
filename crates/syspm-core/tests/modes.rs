//! Runs the mode vectors, tests/fixtures/modes/cases.json (docs/specs/modes.md section 12), in
//! all four modes: resolve, use, check and update.
//!
//! Each case starts from the base state of the freshness vectors with its `before` edits. The
//! starting lock is resolved with each Git binding swapped for a captured copy of its stored
//! content, and every captured object goes into the store. Then the Git binding
//! and its resolved origin are put back in the lock. The workspace the operation
//! runs in is the `after` state as written, so its Git bindings are real: a pinned Git package
//! resolves without Git, and one that isn't pinned can't be read yet.
//!
//! The pairs whose outcome needs Git content are skipped by name until syspm reads Git.

mod common;

use common::{
    apply_patch, file_bytes, freshness_base, patched, put_git_back, read_vectors, write_workspace,
    write_workspace_as_written,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use syspm_core::{
    JsonLimits, Lock, Mode, OperationError, Package, Report, ResolveLimits, ResolvedOrigin,
    RunOptions, capture, check_lock, read_lock, resolve, resolve_lock, update_lock, use_lock,
    write_lock,
};
use tempfile::TempDir;

/// The (case, modes) pairs that need Git content: a fetch, or a local clone. They can
/// run once syspm reads Git.
const SKIPPED: &[(&str, &[&str])] = &[
    ("missing-resolve", &["default"]),
    ("missing-use", &["default"]),
    ("missing-resolve-local-commit", &["default", "offline"]),
    ("binding-changed-local-commit", &["default", "offline"]),
    ("binding-changed-resolve", &["default"]),
    ("invalid-lock-resolve", &["default"]),
    ("object-missing-git-use", &["default", "locked"]),
    (
        "object-missing-git-local-use",
        &["default", "locked", "offline", "frozen"],
    ),
    ("update-all-moved-tag", &["default"]),
    ("update-nothing-changed", &["default"]),
    ("update-shared-binding", &["default"]),
    ("update-held-root", &["default"]),
];

/// The operations whose cases run so far.
const OPERATIONS: &[&str] = &["resolve", "use", "check", "update"];

/// The lock file of a workspace.
const LOCK_FILE: &str = ".project-lock.json";

/// The vectors, tests/fixtures/modes/cases.json.
fn vectors() -> Value {
    read_vectors("modes/cases.json")
}

/// Whether the pair of `case` and `mode` is skipped.
fn skipped(case: &str, mode: &str) -> bool {
    SKIPPED
        .iter()
        .any(|(name, modes)| *name == case && modes.contains(&mode))
}

/// `case[key]`, or an empty object if it has none.
fn edits(case: &Value, key: &str) -> Value {
    case.get(key).cloned().unwrap_or_else(|| json!({}))
}

/// The root and IRI a `recorded` or `store` key names: `<root> <iri>`, or an IRI for root `.`.
fn root_and_iri(key: &str) -> (&str, &str) {
    key.split_once(' ').unwrap_or((".", key))
}

/// The lock of `before`, in the fixed text, with every captured object written to `store`.
///
/// It is resolved with each Git binding swapped for a captured path copy, whose objects are
/// captured from that copy. Then each Git binding and origin is put back, so the lock records Git
/// as the workspace does.
fn starting_lock(before: &Value, store: &Path) -> String {
    let dir = TempDir::new().unwrap();
    write_workspace(before, dir.path());
    let lock = Lock::from(resolve(dir.path(), ResolveLimits::default()).unwrap());
    for closure in lock.closures().values() {
        for package in closure.packages.values() {
            if let Package::Captured {
                origin: ResolvedOrigin::Path(path),
                digest,
                ..
            } = package
            {
                capture(store, &dir.path().join(path), digest, JsonLimits::default()).unwrap();
            }
        }
    }
    let mut document: Value = serde_json::from_str(&write_lock(&lock)).unwrap();
    for (root, closure) in document["closures"].as_object_mut().unwrap() {
        put_git_back(before, root, closure);
    }
    write_lock(&read_lock(document.to_string().as_bytes(), JsonLimits::default()).unwrap())
}

/// A case's workspace and store, ready for its operation.
struct Setup {
    workspace: TempDir,
    store: TempDir,
    /// The starting lock, as JSON, before the case's `lock` edit.
    starting: Value,
}

impl Setup {
    /// The lock file's bytes, if there is one.
    fn lock_bytes(&self) -> Option<Vec<u8>> {
        fs::read(self.workspace.path().join(LOCK_FILE)).ok()
    }

    /// The lock file as JSON. Panics if there is none.
    fn lock_document(&self) -> Value {
        serde_json::from_slice(&self.lock_bytes().expect("no lock file")).unwrap()
    }
}

/// Builds the workspace and store of `case`: the starting lock and objects from its `before`
/// state, then its `after` workspace, its `lock` edit and its `store` edits.
fn set_up(case: &Value) -> Setup {
    let before = patched(&freshness_base(), &edits(case, "before"));
    let after = patched(&before, &edits(case, "after"));
    let store = TempDir::new().unwrap();
    let text = starting_lock(&before, store.path());
    let starting: Value = serde_json::from_str(&text).unwrap();
    let workspace = TempDir::new().unwrap();
    write_workspace_as_written(&after, workspace.path());

    let lock_path = workspace.path().join(LOCK_FILE);
    match case.get("lock") {
        None => fs::write(&lock_path, &text).unwrap(),
        Some(Value::String(absent)) if absent == "absent" => {}
        Some(edit) if edit.get("text").is_some() => {
            fs::write(&lock_path, edit["text"].as_str().unwrap()).unwrap();
        }
        Some(edit) => {
            let patched = apply_patch(starting.clone(), edit["patch"].as_array().unwrap());
            fs::write(&lock_path, serde_json::to_string_pretty(&patched).unwrap()).unwrap();
        }
    }

    let objects = store.path().join("sha256");
    match case.get("store") {
        None => {}
        Some(Value::String(empty)) if empty == "empty" => fs::remove_dir_all(&objects).unwrap(),
        Some(edits) => {
            for (key, edit) in edits.as_object().unwrap() {
                let (root, iri) = root_and_iri(key);
                let package = &starting["closures"][root]["packages"][iri];
                let object = objects.join(package["digest"]["value"].as_str().unwrap());
                assert!(object.is_dir(), "no object for {key}");
                if edit.is_null() {
                    fs::remove_dir_all(&object).unwrap();
                    continue;
                }
                for (path, file) in edit.as_object().unwrap() {
                    let path = object.join(path);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, file_bytes(file)).unwrap();
                }
            }
        }
    }

    Setup {
        workspace,
        store,
        starting,
    }
}

/// A list of strings in a case, such as `roots` or `targets`, if it has one.
fn strings(list: Option<&Value>) -> Option<Vec<String>> {
    list.map(|list| {
        list.as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned())
            .collect()
    })
}

/// Runs `case`'s operation in `mode`.
fn run(case: &Value, setup: &Setup, mode: Mode) -> Result<Report, OperationError> {
    let roots = strings(case.get("roots"));
    let options = RunOptions {
        workspace: setup.workspace.path(),
        store: setup.store.path(),
        mode,
        roots: roots.as_deref(),
        limits: ResolveLimits::default(),
    };
    match case["operation"].as_str().unwrap() {
        "resolve" => resolve_lock(&options),
        "use" => use_lock(&options),
        "check" => check_lock(&options),
        "update" => {
            let targets = strings(case.get("targets"));
            update_lock(&options, targets.as_deref())
        }
        other => panic!("no operation {other} yet"),
    }
}

/// The warnings `case` expects in `mode`: a list for every mode, or a list per mode.
fn expected_warnings(case: &Value, mode: &str) -> Vec<String> {
    let warnings = match case.get("warnings") {
        None => return Vec::new(),
        Some(Value::Object(by_mode)) => by_mode.get(mode).cloned().unwrap_or_else(|| json!([])),
        Some(list) => list.clone(),
    };
    warnings
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w.as_str().unwrap().to_owned())
        .collect()
}

/// What the resulting lock records for a package: its Git commit, or else its digest value.
fn recorded(package: &Value) -> &Value {
    match package["origin"].get("git") {
        Some(git) => &git["commit"],
        None => &package["digest"]["value"],
    }
}

/// Runs `case` in `mode` and checks the outcome against `expected`. Returns each difference.
fn check_pair(case: &Value, mode_name: &str, mode: Mode, expected: &str) -> Vec<String> {
    let setup = set_up(case);
    let lock_before = setup.lock_bytes();
    let result = run(case, &setup, mode);
    let mut problems = Vec::new();
    let mut problem = |text: String| problems.push(text);

    if let Some(code) = expected
        .strip_prefix("fail:")
        .or_else(|| expected.strip_prefix("usage:"))
    {
        match &result {
            Ok(report) => problem(format!("expected {expected}, got ok: {report:?}")),
            Err(error) => {
                if error.code() != Some(code) {
                    problem(format!(
                        "expected {expected}, got {:?}: {error}",
                        error.code()
                    ));
                }
                if error.is_usage() != expected.starts_with("usage:") {
                    problem(format!(
                        "expected {expected}, is_usage is {}",
                        error.is_usage()
                    ));
                }
            }
        }
        if setup.lock_bytes() != lock_before {
            problem("a failed run wrote the lock".to_owned());
        }
        return problems;
    }

    let report = match result {
        Ok(report) => report,
        Err(error) => {
            problem(format!(
                "expected {expected}, got {:?}: {error}",
                error.code()
            ));
            return problems;
        }
    };
    let effects: Vec<&str> = expected.split_whitespace().skip(1).collect();
    if report.lock_written != effects.contains(&"+lock") {
        problem(format!("lock_written is {}", report.lock_written));
    }
    if report.lock_written == (setup.lock_bytes() == lock_before) {
        problem(format!(
            "lock_written is {}, but the file says otherwise",
            report.lock_written
        ));
    }
    if report.store_written.is_empty() == effects.contains(&"+store") {
        problem(format!("store_written is {:?}", report.store_written));
    }
    let warnings: Vec<String> = report.warnings.iter().map(ToString::to_string).collect();
    let expected_warnings = expected_warnings(case, mode_name);
    if warnings != expected_warnings {
        problem(format!(
            "warnings {warnings:?}, expected {expected_warnings:?}"
        ));
    }
    if let Some(expected) = case.get("preview") {
        let preview: Vec<Value> = report
            .preview
            .iter()
            .map(|e| json!({"root": e.root, "iri": e.iri, "changed": e.changed}))
            .collect();
        if Value::from(preview.clone()) != *expected {
            problem(format!("preview {preview:?}, expected {expected}"));
        }
    } else if !report.preview.is_empty() {
        problem(format!("an unexpected preview: {:?}", report.preview));
    }
    if report.labels.is_empty() {
        problem("no labels".to_owned());
    }

    let after = setup.lock_document();
    for (key, value) in case
        .get("recorded")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let (root, iri) = root_and_iri(key);
        let found = recorded(&after["closures"][root]["packages"][iri]);
        if found != value {
            problem(format!("recorded {key}: {found}, expected {value}"));
        }
    }
    for root in case
        .get("unchanged")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let root = root.as_str().unwrap();
        if after["closures"][root] != setup.starting["closures"][root] {
            problem(format!("closure {root} changed"));
        }
    }
    problems
}

#[test]
fn every_skipped_pair_names_a_case_and_a_mode_that_exist() {
    // A skip that names nothing would hide a test that no longer runs.
    let vectors = vectors();
    let cases = vectors["cases"].as_array().unwrap();
    let modes = vectors["modes"].as_object().unwrap();
    let mut pairs = 0;
    for (name, skipped_modes) in SKIPPED {
        let case = cases
            .iter()
            .find(|case| case["name"] == *name)
            .unwrap_or_else(|| panic!("no case {name}"));
        for mode in *skipped_modes {
            assert!(modes.contains_key(*mode), "{name}: no mode {mode}");
            assert!(case["expected"].get(*mode).is_some(), "{name}: no {mode}");
            pairs += 1;
        }
    }
    assert_eq!(pairs, 18);
}

/// Runs every pair of `cases` whose operation runs so far, except the skipped ones, in the modes
/// of `modes`. Returns how many pairs ran, and each difference found.
fn run_pairs(cases: &[Value], modes: &serde_json::Map<String, Value>) -> (usize, Vec<String>) {
    let mut failures = Vec::new();
    let mut ran = 0;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        if !OPERATIONS.contains(&case["operation"].as_str().unwrap()) {
            continue;
        }
        for (mode_name, switches) in modes {
            if skipped(name, mode_name) {
                continue;
            }
            let expected = case["expected"][mode_name.as_str()].as_str().unwrap();
            assert!(
                !expected.contains("+net"),
                "{name} {mode_name}: needs the network but isn't skipped"
            );
            let mode = Mode {
                locked: switches["locked"].as_bool().unwrap(),
                offline: switches["offline"].as_bool().unwrap(),
            };
            for problem in check_pair(case, mode_name, mode, expected) {
                failures.push(format!("{name} {mode_name}: {problem}"));
            }
            ran += 1;
        }
    }
    (ran, failures)
}

#[test]
fn every_runnable_pair_of_the_mode_vectors_has_its_expected_outcome() {
    let vectors = vectors();
    let (ran, failures) = run_pairs(
        vectors["cases"].as_array().unwrap(),
        vectors["modes"].as_object().unwrap(),
    );
    assert_eq!(ran, 158, "pairs run");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// ---- cases beyond the vectors
//
// In the vectors' format. The runnable resolve pairs never write the store, since the ones that
// do need Git, and none has a stale root that isn't selected beside a selected stale one. No
// check case has a stale root that isn't selected. Every update case where update resolves more
// than the selection, or leaves a held root alone, needs Git, so two path-based ones stand in.

const UNITS: &str = "https://example.invalid/syspm-experiment/units-library.kpar";

/// Five cases the vectors don't cover, built from the base state and the vectors' own cases.
fn extra_cases() -> Vec<Value> {
    let vectors = vectors();
    let cases = vectors["cases"].as_array().unwrap();
    let find = |name: &str| cases.iter().find(|c| c["name"] == name).unwrap().clone();
    let base = freshness_base();

    // Both closures are stale and only apps/test-rig is selected. Root `.` drops its constraint on
    // component-library. Its closure stays as it was, and is reported.
    let mut both_stale = find("selected-stale-resolve");
    both_stale["name"] = json!("extra-both-stale-one-selected");
    let mut root = base["tree"][".project.json"].clone();
    // `as_written` is the vector's own text, which `file_bytes` prefers to `json`.
    root.as_object_mut().unwrap().remove("as_written");
    root["json"]["usage"][0]
        .as_object_mut()
        .unwrap()
        .remove("versionConstraint");
    both_stale["after"]["tree"][".project.json"] = root;
    both_stale["warnings"] = json!(["closure-stale ."]);

    // units-library is bound to another captured path, with other content. It is read, so its
    // object is written to the store.
    let mut tree = serde_json::Map::new();
    for (path, file) in base["tree"].as_object().unwrap() {
        if let Some(rest) = path.strip_prefix("vendor/units-library/") {
            tree.insert(format!("vendor/units-copy/{rest}"), file.clone());
        }
    }
    tree.insert(
        "vendor/units-copy/model/UnitsLib.sysml".to_owned(),
        json!("package UnitsLib;\n"),
    );
    let mut bindings = base["bindings"].clone();
    for binding in bindings.as_array_mut().unwrap() {
        if binding["iri"] == UNITS {
            binding["origin"] = json!({"path": "vendor/units-copy"});
        }
    }
    let rebound = json!({
        "name": "extra-rebound-captured-path",
        "operation": "resolve",
        "after": {"tree": tree, "bindings": bindings},
        "expected": {
            "default": "ok +lock +store",
            "locked": "fail:lock-stale",
            "offline": "ok +lock +store",
            "frozen": "fail:lock-stale",
        },
    });
    // Check with only `.` selected, while apps/test-rig is stale: ok, with a warning.
    let mut check_unselected = find("unselected-stale-resolve");
    check_unselected["name"] = json!("extra-check-unselected-stale");
    check_unselected["operation"] = json!("check");
    // units-library moves to 0.2.0, and component-library, live in both closures, follows. Both
    // closures are stale, and units-library is refreshed with only apps/test-rig selected. Root
    // `.` records the same workspace binding, so it is rewritten too, without a closure-stale.
    let edited = json!("package UnitsLib;\n");
    let with_json = |path: &str, edit: &dyn Fn(&mut Value)| {
        let mut file = base["tree"][path].clone();
        // `as_written` is the vector's own text, which `file_bytes` prefers to `json`.
        file.as_object_mut().unwrap().remove("as_written");
        edit(&mut file["json"]);
        file
    };
    let units_manifest = with_json("vendor/units-library/.project.json", &|json| {
        json["version"] = json!("0.2.0");
    });
    let component_manifest = with_json("libs/component-library/.project.json", &|json| {
        json["usage"][0]["versionConstraint"] = json!("0.2.0");
    });
    let usage_error = json!({
        "default": "ok +lock +store",
        "locked": "usage:update-in-locked-mode",
        "offline": "ok +lock +store",
        "frozen": "usage:update-in-locked-mode",
    });
    let digest_changed = |root: &str| json!({"root": root, "iri": UNITS, "changed": ["digest"]});
    let version_changed =
        |root: &str| json!({"root": root, "iri": UNITS, "changed": ["digest", "version"]});
    let shared = json!({
        "name": "extra-update-shared-path-binding",
        "operation": "update",
        "roots": ["apps/test-rig"],
        "targets": [UNITS],
        "before": find("update-shared-binding")["before"],
        "after": {"tree": {
            "vendor/units-library/.project.json": units_manifest,
            "vendor/units-library/model/UnitsLib.sysml": edited,
            "libs/component-library/.project.json": component_manifest,
        }},
        "expected": usage_error,
        "preview": [version_changed("."), version_changed("apps/test-rig")],
    });

    // As above with `.` selected, but apps/test-rig holds units-library with a root binding to
    // vendor/units-copy, which is edited too. Its closure is left alone.
    let held = json!({
        "name": "extra-update-held-path-binding",
        "operation": "update",
        "roots": ["."],
        "targets": [UNITS],
        "before": find("use-selected-object-missing")["before"],
        "after": {"tree": {
            "vendor/units-library/model/UnitsLib.sysml": edited,
            "vendor/units-copy/model/UnitsLib.sysml": edited,
        }},
        "expected": usage_error,
        "preview": [digest_changed(".")],
        "unchanged": ["apps/test-rig"],
    });
    vec![both_stale, rebound, check_unselected, shared, held]
}

#[test]
fn the_cases_beyond_the_vectors_have_their_expected_outcomes() {
    let vectors = vectors();
    let (ran, failures) = run_pairs(&extra_cases(), vectors["modes"].as_object().unwrap());
    assert_eq!(ran, 20, "pairs run");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
