//! Module tests for private parts of resolution. They cover what the walk (step 5) records,
//! which the public API only shows once results exist (step 6), and the cycle search of step 7
//! on graphs too large to write out as workspaces.

use super::*;
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;

const A: &str = "https://example.invalid/a";
const B: &str = "https://example.invalid/b";
const C: &str = "https://example.invalid/c";

/// The `included-tree-v1` digest of a package at `dir`/`path` whose only member is its
/// `.project.json`. It is worked out from the manifest format (included-tree.md section 5), not
/// by reading the tree.
fn manifest_only_digest(dir: &Path, path: &str) -> ContentDigest {
    use crate::included_tree::{Member, tree_digest};
    use sha2::{Digest, Sha256};
    let bytes = fs::read(dir.join(path).join(".project.json")).unwrap();
    let sha256 = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    tree_digest(&[Member {
        path: ".project.json".to_owned(),
        sha256,
    }])
}

/// Writes a `.project.json` at `dir`/`path` with `version` and `usages`. Each usage is a resource
/// and an optional constraint.
fn project(dir: &Path, path: &str, version: &str, usages: &[(&str, Option<&str>)]) {
    let usage: Vec<Value> = usages
        .iter()
        .map(|(resource, constraint)| match constraint {
            Some(c) => json!({"resource": resource, "versionConstraint": c}),
            None => json!({"resource": resource}),
        })
        .collect();
    let manifest = json!({"name": path, "version": version, "usage": usage});
    let directory = dir.join(path);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(".project.json"), manifest.to_string()).unwrap();
}

/// A path binding of `iri` to `path`, `"live"` or `"captured"`, with `root` for a root binding.
fn path_binding(iri: &str, path: &str, kind: &str, root: Option<&str>) -> Value {
    let mut binding = json!({"iri": iri, "kind": kind, "origin": {"path": path}});
    if let Some(root) = root {
        binding["root"] = Value::from(root);
    }
    binding
}

/// Writes a sources file with `roots`, `bindings` and `root_bindings` at `dir`, and reads it back.
fn sources(dir: &Path, roots: &[&str], bindings: &[Value], root_bindings: &[Value]) -> SourcesFile {
    let file = json!({
        "format": "project-sources-v1",
        "roots": roots,
        "bindings": bindings,
        "rootBindings": root_bindings,
        "overrides": [],
        "providerSet": null,
        "rootProviderSets": [],
    });
    let path = dir.join(SOURCES_FILE);
    fs::write(&path, file.to_string()).unwrap();
    read_sources_file(&path, JsonLimits::default()).unwrap()
}

/// A declared usage of `resource` with `constraint`.
fn declared(resource: &str, constraint: Option<&str>) -> DeclaredUsage {
    DeclaredUsage {
        resource: resource.to_owned(),
        version_constraint: constraint.map(str::to_owned),
    }
}

/// A tree with `usages`, and with `version` if it is a live package.
fn tree(usages: Vec<DeclaredUsage>, version: Option<&str>) -> WalkTree {
    WalkTree {
        usages,
        version: version.map(str::to_owned),
    }
}

/// A walk's trees or packages from `(key, value)` pairs.
fn map<V>(entries: Vec<(&str, V)>) -> BTreeMap<String, V> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Root `.` uses A, live at `libs/a`, which uses B, captured at `vendor/b`.
#[test]
fn records_the_root_tree_and_each_live_and_captured_package() {
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(A, Some("1.0.0"))]);
    project(dir.path(), "libs/a", "1.0.0", &[(B, None)]);
    project(dir.path(), "vendor/b", "2.0.0", &[]);
    let bindings = [
        path_binding(A, "libs/a", "live", None),
        path_binding(B, "vendor/b", "captured", None),
    ];
    let sources = sources(dir.path(), &["."], &bindings, &[]);

    let walk = walk(dir.path(), &sources, None, ".", ResolveLimits::default()).unwrap();

    let expected_trees = map(vec![
        (".", tree(vec![declared(A, Some("1.0.0"))], None)),
        ("libs/a", tree(vec![declared(B, None)], Some("1.0.0"))),
    ]);
    let expected_packages = map(vec![
        (
            A,
            WalkPackage::Live {
                path: "libs/a".to_owned(),
            },
        ),
        (
            B,
            WalkPackage::Captured {
                origin: ResolvedOrigin::Path("vendor/b".to_owned()),
                version: "2.0.0".to_owned(),
                usages: vec![],
                digest: manifest_only_digest(dir.path(), "vendor/b"),
            },
        ),
    ]);
    assert_eq!(walk.trees, expected_trees);
    assert_eq!(walk.packages, expected_packages);
}

/// Root `libs/a` uses B, live at `libs/b`, which uses A, live at `libs/a`. So the root is a live
/// package in its own closure. That is a cycle, but cycles are step 7's job, not the walk's.
#[test]
fn a_root_that_is_also_a_live_package_is_one_tree_with_a_version() {
    let dir = TempDir::new().unwrap();
    project(dir.path(), "libs/a", "1.0.0", &[(B, None)]);
    project(dir.path(), "libs/b", "2.0.0", &[(A, None)]);
    let bindings = [
        path_binding(A, "libs/a", "live", None),
        path_binding(B, "libs/b", "live", None),
    ];
    let sources = sources(dir.path(), &["libs/a"], &bindings, &[]);

    let walk = walk(
        dir.path(),
        &sources,
        None,
        "libs/a",
        ResolveLimits::default(),
    )
    .unwrap();

    let expected = map(vec![
        ("libs/a", tree(vec![declared(B, None)], Some("1.0.0"))),
        ("libs/b", tree(vec![declared(A, None)], Some("2.0.0"))),
    ]);
    assert_eq!(walk.trees, expected);
}

/// A usage list is a set (F5). An identical pair is kept once, where it first appears. A resource
/// with two constraints, or with and without one, gives two or three usages.
#[test]
fn identical_usages_are_kept_once_in_first_order() {
    let dir = TempDir::new().unwrap();
    let usages = [
        (A, Some("1.0.0")),
        (B, None),
        (A, Some("1.0.0")),
        (A, Some("2.0.0")),
        (A, None),
        (B, None),
    ];
    project(dir.path(), ".", "0.1.0", &usages);
    project(dir.path(), "vendor/a", "1.0.0", &[]);
    project(dir.path(), "vendor/b", "1.0.0", &[]);
    let bindings = [
        path_binding(A, "vendor/a", "captured", None),
        path_binding(B, "vendor/b", "captured", None),
    ];
    let sources = sources(dir.path(), &["."], &bindings, &[]);

    let walk = walk(dir.path(), &sources, None, ".", ResolveLimits::default()).unwrap();

    let expected = vec![
        declared(A, Some("1.0.0")),
        declared(B, None),
        declared(A, Some("2.0.0")),
        declared(A, None),
    ];
    assert_eq!(walk.trees["."].usages, expected);
}

/// The set provides B (whose content uses C) and C. Root `.` only uses B. B is recorded from its
/// entry, but C isn't, because a provided package's usages aren't followed.
#[test]
fn a_provided_package_is_its_entry_and_its_usages_are_not_followed() {
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(B, None)]);
    let digest = json!({
        "algorithm": "sha256",
        "format": "included-tree-v1",
        "policy": "default-v1",
        "value": "0".repeat(64),
    });
    let set = json!({
        "format": "provider-set-v1",
        "name": "Test set",
        "provides": [
            {"digest": digest, "iri": B, "origin": {"path": "vendor/b"}, "version": "1.0.0"},
            {"digest": digest, "iri": C, "origin": {"path": "vendor/c"}, "version": "1.0.0"},
        ],
    });
    let set = read_provider_set(set.to_string().as_bytes(), JsonLimits::default()).unwrap();
    let sources = sources(dir.path(), &["."], &[], &[]);

    let walk = walk(
        dir.path(),
        &sources,
        Some(&set),
        ".",
        ResolveLimits::default(),
    )
    .unwrap();

    let entry = &set.provides[0];
    let expected = map(vec![(
        B,
        WalkPackage::Provided {
            origin: entry.origin.clone(),
            version: entry.version.clone(),
            digest: entry.digest.clone(),
        },
    )]);
    assert_eq!(walk.packages, expected);
    assert_eq!(walk.trees.keys().collect::<Vec<_>>(), ["."]);
}

/// Root `.` uses A and B, and both use C, live at `libs/c`. C is still one package and one tree.
#[test]
fn a_package_reached_twice_is_recorded_once() {
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(A, None), (B, None)]);
    project(dir.path(), "vendor/a", "1.0.0", &[(C, None)]);
    project(dir.path(), "vendor/b", "1.0.0", &[(C, None)]);
    project(dir.path(), "libs/c", "1.0.0", &[]);
    let bindings = [
        path_binding(A, "vendor/a", "captured", None),
        path_binding(B, "vendor/b", "captured", None),
        path_binding(C, "libs/c", "live", None),
    ];
    let sources = sources(dir.path(), &["."], &bindings, &[]);

    let walk = walk(dir.path(), &sources, None, ".", ResolveLimits::default()).unwrap();

    assert_eq!(walk.packages.keys().collect::<Vec<_>>(), [A, B, C]);
    assert_eq!(walk.trees.keys().collect::<Vec<_>>(), [".", "libs/c"]);
}

/// The workspace binds A live at `libs/a`. Root `.` binds it captured at `vendor/a` instead,
/// and root `other` keeps the workspace binding.
#[test]
fn a_root_binding_replaces_the_workspace_binding_in_its_root_only() {
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(A, None)]);
    project(dir.path(), "other", "0.1.0", &[(A, None)]);
    project(dir.path(), "libs/a", "1.0.0", &[]);
    project(dir.path(), "vendor/a", "1.0.0", &[]);
    let bindings = [path_binding(A, "libs/a", "live", None)];
    let root_bindings = [path_binding(A, "vendor/a", "captured", Some("."))];
    let sources = sources(dir.path(), &[".", "other"], &bindings, &root_bindings);

    let in_root = walk(dir.path(), &sources, None, ".", ResolveLimits::default()).unwrap();
    let elsewhere = walk(
        dir.path(),
        &sources,
        None,
        "other",
        ResolveLimits::default(),
    )
    .unwrap();

    assert!(
        matches!(&in_root.packages[A], WalkPackage::Captured { origin: ResolvedOrigin::Path(p), .. } if p == "vendor/a"),
        "{:?}",
        in_root.packages
    );
    assert_eq!(
        elsewhere.packages[A],
        WalkPackage::Live {
            path: "libs/a".to_owned()
        }
    );
}

/// Root `.` has two root bindings, one for A and one for B, and both apply.
#[test]
fn every_root_binding_of_the_root_applies() {
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(A, None), (B, None)]);
    project(dir.path(), "vendor/a", "1.0.0", &[]);
    project(dir.path(), "vendor/b", "1.0.0", &[]);
    let root_bindings = [
        path_binding(A, "vendor/a", "captured", Some(".")),
        path_binding(B, "vendor/b", "captured", Some(".")),
    ];
    let sources = sources(dir.path(), &["."], &[], &root_bindings);

    let walk = walk(dir.path(), &sources, None, ".", ResolveLimits::default()).unwrap();

    assert_eq!(walk.packages.keys().collect::<Vec<_>>(), [A, B]);
}

// ---- Step 7: the cycle search

/// Builds a graph from `edges`, each a package and the packages it uses.
fn graph<'a>(edges: &[(&'a str, &[&'a str])]) -> BTreeMap<&'a str, Vec<&'a str>> {
    edges
        .iter()
        .map(|(from, to)| (*from, to.to_vec()))
        .collect()
}

/// Every package on a cycle in `graph`, from all its components.
fn members<'a>(graph: &BTreeMap<&'a str, Vec<&'a str>>) -> BTreeSet<&'a str> {
    cycle_components(graph).into_iter().flatten().collect()
}

/// A set of the packages `items`.
fn set<'a>(items: &[&'a str]) -> BTreeSet<&'a str> {
    items.iter().copied().collect()
}

#[test]
fn an_empty_graph_has_no_cycle() {
    assert_eq!(members(&BTreeMap::new()), BTreeSet::new());
}

#[test]
fn a_chain_and_a_diamond_have_no_cycle() {
    let chain = graph(&[(A, &[B]), (B, &[C]), (C, &[])]);
    assert_eq!(members(&chain), BTreeSet::new());
    let diamond = graph(&[(A, &[B, C]), (B, &[C]), (C, &[])]);
    assert_eq!(members(&diamond), BTreeSet::new());
}

#[test]
fn a_package_that_uses_itself_is_on_a_cycle() {
    let g = graph(&[(A, &[A, B]), (B, &[])]);
    assert_eq!(members(&g), set(&[A]));
}

/// A uses B, B uses C, and C uses A, so every package is on the cycle.
#[test]
fn every_package_of_a_cycle_of_three_is_on_it() {
    let g = graph(&[(A, &[B]), (B, &[C]), (C, &[A])]);
    assert_eq!(members(&g), set(&[A, B, C]));
}

/// A leads into the cycle of B and C, and C leads out of it to D. Neither A nor D is on the cycle.
/// A comes first in key order and D last, so this holds wherever the search starts.
#[test]
fn packages_leading_into_or_out_of_a_cycle_are_not_on_it() {
    const D: &str = "https://example.invalid/d";
    let g = graph(&[(A, &[B]), (B, &[C]), (C, &[B, D]), (D, &[])]);
    assert_eq!(members(&g), set(&[B, C]));
}

/// A and B use each other, and C uses itself and A. These are two separate components and both
/// are reported. C's edge into the first one doesn't merge them.
#[test]
fn separate_cycles_are_all_reported() {
    let g = graph(&[(A, &[B]), (B, &[A]), (C, &[C, A])]);
    assert_eq!(members(&g), set(&[A, B, C]));
    let mut components = cycle_components(&g);
    components.sort();
    assert_eq!(components, [vec![A, B], vec![C]]);
}

/// A cycle reached a second time, by another path, is found once and kept whole.
#[test]
fn a_cycle_reached_twice_is_kept_whole() {
    let g = graph(&[(A, &[B, C]), (B, &[C]), (C, &[B])]);
    assert_eq!(members(&g), set(&[B, C]));
}

/// Builds a graph of the packages `names`, each using the next. If `closed`, the last also uses
/// the first.
fn long_graph(names: &[String], closed: bool) -> BTreeMap<&str, Vec<&str>> {
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let next = match names.get(i + 1) {
                Some(next) => vec![next.as_str()],
                None if closed => vec![names[0].as_str()],
                None => vec![],
            };
            (name.as_str(), next)
        })
        .collect()
}

/// Ten times `maxPackages` (safety.md section 6), in one chain as deep as the graph. A recursive
/// search would overflow a test thread's stack here. Names are zero-padded so that key order is
/// chain order, which means the search starts at the head of the chain.
#[test]
fn a_long_chain_and_a_long_cycle_do_not_overflow_the_stack() {
    let names: Vec<String> = (0..100_000).map(|i| format!("p{i:06}")).collect();
    assert_eq!(members(&long_graph(&names, false)), BTreeSet::new());
    let closed = long_graph(&names, true);
    let cycle = members(&closed);
    assert_eq!(cycle.len(), names.len());
    assert_eq!(way_around(&closed, &cycle, &names[0]).len(), names.len());
}

/// Each package of a chain from the root is one deeper than the one before, and the depths of a
/// chain as long as the long graph's are worked out without recursion.
#[test]
fn depths_count_the_packages_between_the_root_and_each_package() {
    let names: Vec<String> = (0..100_000).map(|i| format!("p{i:06}")).collect();
    // The root uses the first, and each later one is reached from the one before. Listing them
    // last first makes `depths` climb the whole chain from its first key.
    let reached_from: BTreeMap<String, Option<String>> = names
        .iter()
        .enumerate()
        .map(|(i, name)| (name.clone(), i.checked_sub(1).map(|j| names[j].clone())))
        .collect();
    let depths = depths(&reached_from);
    assert_eq!(depths[names[0].as_str()], 0);
    assert_eq!(depths[names[99_999].as_str()], 99_999);
}
