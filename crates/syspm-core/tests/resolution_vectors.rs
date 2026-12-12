//! Runs the path-only resolution vectors in tests/fixtures/resolution/cases.json. Each case is a
//! whole workspace that resolves to the closures it expects, or fails with the code it expects.

mod common;

use common::{fixture, write_workspace};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use syspm_core::{
    Binding, BindingOrigin, Closure, JsonLimits, Override, Package, PathKind, Resolution,
    ResolvedOrigin, Usage, UsageResult, resolve,
};

/// Every case in the vector file, in file order.
fn cases() -> Vec<Value> {
    let text = fs::read_to_string(fixture("resolution/cases.json")).unwrap();
    let doc: Value = serde_json::from_str(&text).unwrap();
    doc["cases"].as_array().unwrap().clone()
}

/// The case's name, for failure messages.
fn name(case: &Value) -> &str {
    case["name"].as_str().unwrap()
}

/// Writes the case's workspace into a new temporary directory and resolves it.
fn resolve_case(case: &Value) -> Result<Resolution, syspm_core::ResolveError> {
    let dir = tempfile::tempdir().unwrap();
    write_workspace(&case["state"], dir.path());
    resolve(dir.path(), JsonLimits::default())
}

// ---- Turning a resolution into the lock's shape (lock.md sections 2 to 6, order of section 9)

/// Every closure of `resolution`, keyed by root, as the vector file writes it.
fn closures_json(resolution: &Resolution) -> Value {
    let closures: Map<String, Value> = resolution
        .closures
        .iter()
        .map(|(root, closure)| (root.clone(), closure_json(closure)))
        .collect();
    Value::Object(closures)
}

/// One closure. Bindings are sorted by IRI and overrides by owner, then IRI.
fn closure_json(closure: &Closure) -> Value {
    let trees: Map<String, Value> = closure
        .trees
        .iter()
        .map(|(path, tree)| {
            let mut value = json!({"usages": usages_json(&tree.usages)});
            if let Some(version) = &tree.version {
                value["version"] = Value::from(version.as_str());
            }
            (path.clone(), value)
        })
        .collect();
    let packages: Map<String, Value> = closure
        .packages
        .iter()
        .map(|(iri, package)| (iri.clone(), package_json(package)))
        .collect();

    let mut bindings: Vec<&Binding> = closure.bindings.iter().collect();
    bindings.sort_by(|a, b| a.iri.cmp(&b.iri));
    let mut overrides: Vec<&Override> = closure.overrides.iter().collect();
    overrides.sort_by_key(|o| (o.used_by.to_string(), o.iri.clone()));

    json!({
        "bindings": bindings.into_iter().map(binding_json).collect::<Vec<_>>(),
        "overrides": overrides.into_iter().map(override_json).collect::<Vec<_>>(),
        "packages": packages,
        "providerSet": closure.provider_set.as_ref().map(|selection| {
            json!({"path": selection.path, "sha256": selection.sha256})
        }),
        "trees": trees,
    })
}

/// A usage list, sorted by resource and then by constraint, with no constraint first.
fn usages_json(usages: &[Usage]) -> Value {
    let mut usages: Vec<&Usage> = usages.iter().collect();
    usages.sort_by_key(|u| (u.resource.clone(), u.version_constraint.clone()));
    let usages: Vec<Value> = usages
        .into_iter()
        .map(|usage| {
            let mut value = json!({
                "resource": usage.resource,
                "result": result_name(usage.result),
            });
            if let Some(constraint) = &usage.version_constraint {
                value["versionConstraint"] = Value::from(constraint.as_str());
            }
            value
        })
        .collect();
    Value::from(usages)
}

/// The name lock.md section 5 gives a result.
fn result_name(result: UsageResult) -> &'static str {
    match result {
        UsageResult::Satisfied => "satisfied",
        UsageResult::Overridden => "overridden",
        UsageResult::Unsupported => "unsupported",
        UsageResult::Unconstrained => "unconstrained",
    }
}

/// A package. A captured package from a binding has no digest yet, so none is written.
fn package_json(package: &Package) -> Value {
    match package {
        Package::Live { path } => {
            json!({"kind": "live", "origin": {"path": path}, "source": "binding"})
        }
        Package::Captured {
            origin,
            version,
            usages,
        } => json!({
            "kind": "captured",
            "origin": origin_json(origin),
            "source": "binding",
            "usages": usages_json(usages),
            "version": version,
        }),
        Package::Provided {
            origin,
            version,
            digest,
        } => json!({
            "digest": {
                "algorithm": "sha256",
                "format": digest.format,
                "policy": digest.policy,
                "value": digest.sha256,
            },
            "kind": "captured",
            "origin": origin_json(origin),
            "source": "providerSet",
            "version": version,
        }),
    }
}

/// A resolved origin. The vectors use path origins only.
fn origin_json(origin: &ResolvedOrigin) -> Value {
    match origin {
        ResolvedOrigin::Path(path) => json!({"path": path}),
        other => panic!("a path-only vector resolved to {other:?}"),
    }
}

/// A binding as the sources file writes it. The vectors use path origins only.
fn binding_json(binding: &Binding) -> Value {
    match &binding.origin {
        BindingOrigin::Path { path, kind } => {
            let kind = match kind {
                PathKind::Live => "live",
                PathKind::Captured => "captured",
            };
            json!({"iri": binding.iri, "kind": kind, "origin": {"path": path}})
        }
        other => panic!("a path-only vector has the binding {other:?}"),
    }
}

/// An override as the sources file writes it.
fn override_json(o: &Override) -> Value {
    json!({
        "accept": o.accept,
        "constraint": o.constraint,
        "iri": o.iri,
        "reason": o.reason,
        "usedBy": o.used_by.to_string(),
    })
}

// ---- The vectors

#[test]
fn every_vector_resolves_as_expected() {
    for case in cases() {
        let expected = &case["expected"];
        match resolve_case(&case) {
            Ok(resolution) => assert_eq!(
                json!({"closures": closures_json(&resolution)}),
                *expected,
                "case {}",
                name(&case),
            ),
            Err(error) => assert_eq!(
                json!({"error": error.code()}),
                *expected,
                "case {}: {error:#}",
                name(&case),
            ),
        }
    }
}

/// Guards the file itself: names are unique, and each case expects closures or a code, never both.
#[test]
fn every_vector_has_a_unique_name_and_one_expectation() {
    let mut names = BTreeSet::new();
    for case in cases() {
        assert!(
            names.insert(name(&case).to_owned()),
            "{} repeats",
            name(&case)
        );
        let expected = case["expected"].as_object().unwrap();
        let keys: Vec<&str> = expected.keys().map(String::as_str).collect();
        assert!(
            keys == ["closures"] || keys == ["error"],
            "case {} expects {keys:?}",
            name(&case),
        );
    }
}

/// Guards the file itself: every origin is a path, so no case needs Git, archives or stored
/// objects. The harness rewrites Git bindings that have stored objects, so it couldn't tell.
#[test]
fn every_vector_is_path_only() {
    for case in cases() {
        let state = &case["state"];
        assert!(
            state.get("objects").is_none(),
            "case {} stores objects",
            name(&case)
        );
        for list in ["bindings", "root_bindings"] {
            for binding in state[list].as_array().unwrap() {
                assert!(
                    binding["origin"].get("path").is_some(),
                    "case {} has a {list} entry that isn't a path: {binding}",
                    name(&case),
                );
            }
        }
    }
}

/// Every success vector is checked in full, so the conversion has to see every kind of package
/// and every result at least once across them.
#[test]
fn the_vectors_cover_every_package_kind_and_result() {
    let mut seen = BTreeSet::new();
    for case in cases() {
        let Some(closures) = case["expected"].get("closures") else {
            continue;
        };
        for closure in closures.as_object().unwrap().values() {
            for package in closure["packages"].as_object().unwrap().values() {
                seen.insert(format!("{}/{}", package["kind"], package["source"]));
            }
            for tree in closure["trees"].as_object().unwrap().values() {
                for usage in tree["usages"].as_array().unwrap() {
                    seen.insert(usage["result"].to_string());
                }
            }
        }
    }
    let wanted = [
        "\"live\"/\"binding\"",
        "\"captured\"/\"binding\"",
        "\"captured\"/\"providerSet\"",
        "\"satisfied\"",
        "\"overridden\"",
        "\"unsupported\"",
        "\"unconstrained\"",
    ];
    for kind in wanted {
        assert!(seen.contains(kind), "no vector shows {kind}");
    }
}
