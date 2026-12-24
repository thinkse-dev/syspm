//! Builds locks from workspaces and compares them, byte for byte, with the expected locks in
//! tests/fixtures/lock/ (docs/specs/lock.md section 10): the 7 valid locks with `built_from`, and
//! the lock of each of the 50 freshness cases.
//!
//! The harness binds each Git package to a captured path copy of its stored content, since Git
//! can't be read yet. The copy has the same digest and version. Before comparing, the test puts
//! the Git binding and its resolved origin back, so everything but reading Git is checked.

mod common;

use common::{fixture, freshness_base, object_directory, patched, read_vectors, write_workspace};
use serde_json::{Value, json};
use std::fs;
use syspm_core::{JsonLimits, Lock, ResolveLimits, read_lock, resolve, write_lock};

/// The effective binding of `iri` in `root`'s closure (sources.md section 2): the root binding,
/// without its `root`, or else the workspace binding.
fn effective_binding(state: &Value, root: &str, iri: &str) -> Option<Value> {
    let find = |key: &str| {
        state
            .get(key)?
            .as_array()?
            .iter()
            .find(|b| b["iri"] == iri && b.get("root").is_none_or(|r| r == root))
            .cloned()
    };
    let mut binding = find("root_bindings").or_else(|| find("bindings"))?;
    binding.as_object_mut().unwrap().remove("root");
    Some(binding)
}

/// Undoes the harness's Git rewrite in one closure of a built lock. Each package whose effective
/// binding in `state` is Git gets back its Git origin, with the commit its tag or branch points to
/// in the state's `network`, and the closure gets back the binding as written.
fn put_git_back(state: &Value, root: &str, closure: &mut Value) {
    let iris: Vec<String> = closure["packages"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for iri in iris {
        let Some(binding) = effective_binding(state, root, &iri) else {
            continue;
        };
        let Some(git) = binding["origin"].get("git") else {
            continue;
        };
        let commit = if let Some(commit) = git.get("commit") {
            commit.clone()
        } else if let Some(tag) = git.get("tag").and_then(Value::as_str) {
            state["network"]["tags"][tag].clone()
        } else if let Some(branch) = git.get("branch").and_then(Value::as_str) {
            state["network"]["branches"][branch].clone()
        } else {
            panic!("the Git binding of {iri} names no revision");
        };
        assert!(
            commit.is_string(),
            "no commit for {iri} in the state's network"
        );

        let package = &mut closure["packages"][iri.as_str()];
        assert_eq!(
            package["origin"],
            json!({"path": object_directory(&iri)}),
            "{iri} in {root} doesn't come from the harness's copy"
        );
        package["origin"] = json!({"git": {
            "url": git["url"],
            "subdirectory": git["subdirectory"],
            "commit": commit,
        }});
        let recorded = closure["bindings"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|b| b["iri"] == iri.as_str())
            .unwrap_or_else(|| panic!("no binding recorded for {iri} in {root}"));
        *recorded = binding.clone();
    }
}

/// The lock built from `state`, with each Git binding put back, in the fixed text. Reading the
/// result back checks it is still a valid lock, and writing it again gives the fixed text.
fn built_lock(state: &Value) -> Result<String, String> {
    let dir = tempfile::tempdir().unwrap();
    write_workspace(state, dir.path());
    let resolution = resolve(dir.path(), ResolveLimits::default()).map_err(|e| format!("{e:?}"))?;
    let mut document: Value = serde_json::from_str(&write_lock(&Lock::from(resolution))).unwrap();
    for (root, closure) in document["closures"].as_object_mut().unwrap() {
        put_git_back(state, root, closure);
    }
    let lock = read_lock(document.to_string().as_bytes(), JsonLimits::default())
        .map_err(|e| format!("the rewritten lock is invalid: {e}"))?;
    Ok(write_lock(&lock))
}

/// Compares the lock built from `state` with the file `expected`, and describes any difference:
/// the resolution error, or the first line that differs.
fn compare(name: &str, state: &Value, expected: &str) -> Option<String> {
    let expected = fs::read_to_string(fixture(expected)).unwrap();
    match built_lock(state) {
        Err(error) => Some(format!("{name}: {error}")),
        Ok(built) if built == expected => None,
        Ok(built) => {
            let (line, (found, wanted)) = built
                .lines()
                .zip(expected.lines())
                .enumerate()
                .find(|(_, (a, b))| a != b)
                .unwrap_or((0, ("(length differs)", "")));
            Some(format!(
                "{name}: line {}: built {found:?}, expected {wanted:?}",
                line + 1
            ))
        }
    }
}

#[test]
fn each_valid_lock_with_a_workspace_is_built_byte_for_byte() {
    let cases = read_vectors("lock/cases.json");
    let base = freshness_base();
    let mut built = 0;
    let mut failures = Vec::new();
    for case in cases["valid"].as_array().unwrap() {
        let Some(from) = case.get("built_from") else {
            continue;
        };
        let name = case["name"].as_str().unwrap();
        let file = format!("lock/valid/{}", case["file"].as_str().unwrap());
        failures.extend(compare(name, &patched(&base, &from["before"]), &file));
        built += 1;
    }
    assert_eq!(built, 7, "lock.md section 10 counts seven");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn each_freshness_lock_is_built_byte_for_byte() {
    let cases = read_vectors("freshness/cases.json");
    let base = freshness_base();
    let mut built = 0;
    let mut failures = Vec::new();
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let before = case.get("before").cloned().unwrap_or_else(|| json!({}));
        let file = format!("lock/freshness-locks/{name}.json");
        failures.extend(compare(name, &patched(&base, &before), &file));
        built += 1;
    }
    assert_eq!(built, 50, "tests/fixtures/lock/README.md counts 50");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
