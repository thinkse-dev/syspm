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

    let walk = walk(
        dir.path(),
        &sources,
        None,
        ".",
        &Pins::new(),
        false,
        ResolveLimits::default(),
    )
    .unwrap();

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
        &Pins::new(),
        false,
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

    let walk = walk(
        dir.path(),
        &sources,
        None,
        ".",
        &Pins::new(),
        false,
        ResolveLimits::default(),
    )
    .unwrap();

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
        &Pins::new(),
        false,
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

    let walk = walk(
        dir.path(),
        &sources,
        None,
        ".",
        &Pins::new(),
        false,
        ResolveLimits::default(),
    )
    .unwrap();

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

    let in_root = walk(
        dir.path(),
        &sources,
        None,
        ".",
        &Pins::new(),
        false,
        ResolveLimits::default(),
    )
    .unwrap();
    let elsewhere = walk(
        dir.path(),
        &sources,
        None,
        "other",
        &Pins::new(),
        false,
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

    let walk = walk(
        dir.path(),
        &sources,
        None,
        ".",
        &Pins::new(),
        false,
        ResolveLimits::default(),
    )
    .unwrap();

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

// ---- Resolving by a plan (modes.md section 5)

/// A root `app`, listed next to `.` in the plan tests.
const APP: &str = "app";

/// A Git binding of `iri`, asking for tag `v1` of a test repository.
fn git_binding(iri: &str) -> Value {
    json!({"iri": iri, "origin": {"git": {
        "url": "https://example.invalid/upstream.git", "tag": "v1", "subdirectory": "a",
    }}})
}

/// Writes a sources file at `dir` with `fields` over an empty one that lists only `.`.
fn write_sources(dir: &Path, fields: &Value) {
    let mut file = json!({
        "format": "project-sources-v1",
        "roots": ["."],
        "bindings": [],
        "rootBindings": [],
        "overrides": [],
        "providerSet": null,
        "rootProviderSets": [],
    });
    for (name, value) in fields.as_object().unwrap() {
        file[name] = value.clone();
    }
    fs::write(dir.join(SOURCES_FILE), file.to_string()).unwrap();
}

/// The lock of resolving `dir` from scratch.
fn lock_of(dir: &Path) -> Lock {
    Lock::from(resolve(dir, ResolveLimits::default()).unwrap())
}

/// Resolves `dir` by `plan` with the default limits.
fn by_plan(dir: &Path, plan: &Plan) -> Result<(Resolution, Vec<Read>), ResolveError> {
    resolve_with(dir, ResolveLimits::default(), plan)
}

/// A plan that resolves the listed `roots`, or every listed root, against `kept`.
fn plan<'a>(kept: Option<&'a Lock>, roots: Option<&'a [String]>) -> Plan<'a> {
    Plan {
        roots,
        kept,
        ..Plan::default()
    }
}

/// The captured package `iri` in the closure of `root`, as its version and the resources of its
/// usages.
fn captured_in(resolution: &Resolution, root: &str, iri: &str) -> (String, Vec<String>) {
    match &resolution.closures[root].packages[iri] {
        Package::Captured {
            version, usages, ..
        } => (
            version.clone(),
            usages.iter().map(|u| u.resource.clone()).collect(),
        ),
        other => panic!("{iri} isn't captured in {root}: {other:?}"),
    }
}

/// The IRIs and paths of `read`.
fn read_paths(read: &[Read]) -> Vec<(&str, &str)> {
    read.iter()
        .map(|r| (r.iri.as_str(), r.path.as_str()))
        .collect()
}

/// Root `.` uses A, captured at `vendor/a` at version 1.0.0, which uses B, live at `libs/b`.
fn captured_a_using_b(dir: &Path) {
    project(dir, ".", "0.1.0", &[(A, None)]);
    project(dir, "vendor/a", "1.0.0", &[(B, None)]);
    project(dir, "libs/b", "1.0.0", &[]);
    write_sources(
        dir,
        &json!({"bindings": [
            path_binding(A, "vendor/a", "captured", None),
            path_binding(B, "libs/b", "live", None),
        ]}),
    );
}

#[test]
fn from_scratch_every_captured_path_package_read_is_listed_once_in_iri_order() {
    // Both roots read B and A, so each is listed once.
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(B, None), (A, None)]);
    project(dir.path(), APP, "0.1.0", &[(A, None), (B, None)]);
    project(dir.path(), "vendor/a", "1.0.0", &[]);
    project(dir.path(), "vendor/b", "1.0.0", &[]);
    write_sources(
        dir.path(),
        &json!({"roots": [".", APP], "bindings": [
            path_binding(B, "vendor/b", "captured", None),
            path_binding(A, "vendor/a", "captured", None),
        ]}),
    );

    let (resolution, read) = by_plan(dir.path(), &Plan::default()).unwrap();

    assert_eq!(
        resolution,
        resolve(dir.path(), ResolveLimits::default()).unwrap()
    );
    assert_eq!(read_paths(&read), [(A, "vendor/a"), (B, "vendor/b")]);
    assert_eq!(read[0].digest, manifest_only_digest(dir.path(), "vendor/a"));
}

#[test]
fn a_pinned_package_keeps_its_recorded_usages_and_its_origin_is_not_read() {
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    let lock = lock_of(dir.path());
    // A's source now declares another version and no usages. Pinned, A is still as recorded,
    // and B is still reached through it.
    project(dir.path(), "vendor/a", "2.0.0", &[]);

    let (resolution, read) = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap();

    assert_eq!(
        captured_in(&resolution, ".", A),
        ("1.0.0".to_owned(), vec![B.to_owned()])
    );
    assert!(resolution.closures["."].packages.contains_key(B));
    assert_eq!(resolution.closures, lock.closures().clone());
    assert!(read.is_empty(), "{read:?}");
}

#[test]
fn a_pinned_package_is_kept_even_when_its_source_is_gone() {
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    let lock = lock_of(dir.path());
    fs::remove_dir_all(dir.path().join("vendor/a")).unwrap();

    let (resolution, _) = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap();

    assert_eq!(resolution.closures, lock.closures().clone());
}

#[test]
fn a_pinned_packages_usage_results_are_worked_out_again() {
    // A records its usage of B with constraint 1.0.0, satisfied. B, live, is now 2.0.0, so the
    // pinned usage no longer holds, and the resolution fails as it would from scratch.
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    project(dir.path(), "vendor/a", "1.0.0", &[(B, Some("1.0.0"))]);
    let lock = lock_of(dir.path());
    project(dir.path(), "libs/b", "2.0.0", &[]);

    let error = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap_err();

    assert_eq!(error.code(), "version-mismatch");
}

#[test]
fn a_changed_binding_is_not_pinned() {
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    let lock = lock_of(dir.path());
    project(dir.path(), "vendor/a2", "2.0.0", &[]);
    write_sources(
        dir.path(),
        &json!({"bindings": [
            path_binding(A, "vendor/a2", "captured", None),
            path_binding(B, "libs/b", "live", None),
        ]}),
    );

    let (resolution, read) = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap();

    assert_eq!(
        captured_in(&resolution, ".", A),
        ("2.0.0".to_owned(), vec![])
    );
    assert!(!resolution.closures["."].packages.contains_key(B));
    assert_eq!(read_paths(&read), [(A, "vendor/a2")]);
}

#[test]
fn an_unpinned_iri_is_read_from_its_origin_again() {
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    let lock = lock_of(dir.path());
    project(dir.path(), "vendor/a", "2.0.0", &[]);
    let plan = Plan {
        kept: Some(&lock),
        unpinned: BTreeSet::from([A.to_owned()]),
        ..Plan::default()
    };

    let (resolution, read) = by_plan(dir.path(), &plan).unwrap();

    assert_eq!(
        captured_in(&resolution, ".", A),
        ("2.0.0".to_owned(), vec![])
    );
    assert_eq!(read_paths(&read), [(A, "vendor/a")]);
}

/// Resolves `dir`, set up by [`captured_a_using_b`], then makes A a Git binding in both the
/// sources file and the lock, as if the lock had been resolved with Git. Returns that lock.
fn lock_with_git_a(dir: &Path) -> Lock {
    let text = crate::lock::write_lock(&lock_of(dir));
    let mut document: Value = serde_json::from_str(&text).unwrap();
    let closure = &mut document["closures"]["."];
    for binding in closure["bindings"].as_array_mut().unwrap() {
        if binding["iri"] == A {
            *binding = git_binding(A);
        }
    }
    closure["packages"][A]["origin"] = json!({"git": {
        "url": "https://example.invalid/upstream.git",
        "subdirectory": "a",
        "commit": "0123456789abcdef0123456789abcdef01234567",
    }});
    write_sources(
        dir,
        &json!({"bindings": [git_binding(A), path_binding(B, "libs/b", "live", None)]}),
    );
    fs::remove_dir_all(dir.join("vendor/a")).unwrap();
    crate::lock::read_lock(document.to_string().as_bytes(), JsonLimits::default()).unwrap()
}

#[test]
fn a_pinned_git_package_resolves_without_git_online_and_offline() {
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    let lock = lock_with_git_a(dir.path());

    for offline in [false, true] {
        let plan = Plan {
            kept: Some(&lock),
            offline,
            ..Plan::default()
        };
        let (resolution, read) = by_plan(dir.path(), &plan).unwrap();
        assert_eq!(
            resolution.closures,
            lock.closures().clone(),
            "offline: {offline}"
        );
        assert!(read.is_empty(), "offline: {offline}");
    }
}

#[test]
fn an_unpinned_git_binding_needs_the_network_offline_and_is_unavailable_online() {
    let dir = TempDir::new().unwrap();
    captured_a_using_b(dir.path());
    let lock = lock_with_git_a(dir.path());
    let unpinned = BTreeSet::from([A.to_owned()]);

    for (kept, unpinned) in [(None, BTreeSet::new()), (Some(&lock), unpinned)] {
        let offline = Plan {
            kept,
            unpinned: unpinned.clone(),
            offline: true,
            ..Plan::default()
        };
        match by_plan(dir.path(), &offline).unwrap_err() {
            ResolveError::NetworkRequired { root, iri, via } => {
                assert_eq!((root.as_str(), iri.as_str(), via), (".", A, vec![]));
            }
            other => panic!("not network-required: {other:?}"),
        }
        let online = Plan {
            kept,
            unpinned,
            ..Plan::default()
        };
        let error = by_plan(dir.path(), &online).unwrap_err();
        assert_eq!(error.code(), "unavailable-origin");
    }
}

#[test]
fn a_network_required_error_names_the_iri_the_root_and_the_way() {
    let error = ResolveError::NetworkRequired {
        root: ".".to_owned(),
        iri: A.to_owned(),
        via: vec![B.to_owned()],
    };
    assert_eq!(error.code(), "network-required");
    assert_eq!(
        error.to_string(),
        format!("the content of {A}, reached from root . through {B}, needs the network")
    );
}

/// Root `.` uses A, provided by a description at `sets/test.json` that the workspace selects,
/// from `vendor/a`.
fn provided_a(dir: &Path) {
    use sha2::{Digest, Sha256};
    project(dir, ".", "0.1.0", &[(A, None)]);
    project(dir, "vendor/a", "1.0.0", &[]);
    let digest = manifest_only_digest(dir, "vendor/a");
    let description = json!({"format": "provider-set-v1", "name": "Test", "provides": [{
        "iri": A,
        "origin": {"path": "vendor/a"},
        "version": "1.0.0",
        "digest": {"algorithm": "sha256", "format": digest.format,
                   "policy": digest.policy, "value": digest.sha256},
    }]})
    .to_string();
    fs::create_dir_all(dir.join("sets")).unwrap();
    fs::write(dir.join("sets/test.json"), &description).unwrap();
    let sha256: String = Sha256::digest(description.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    write_sources(
        dir,
        &json!({"providerSet": {"path": "sets/test.json", "sha256": sha256}}),
    );
}

#[test]
fn a_kept_selections_entries_are_not_read_again() {
    let dir = TempDir::new().unwrap();
    provided_a(dir.path());
    let lock = lock_of(dir.path());
    // The entry's content no longer has its declared digest.
    project(dir.path(), "vendor/a", "1.0.0", &[(B, None)]);

    let error = by_plan(dir.path(), &Plan::default()).unwrap_err();
    assert_eq!(error.code(), "provider-set-content-mismatch");
    let (resolution, read) = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap();
    assert_eq!(resolution.closures, lock.closures().clone());
    assert!(read.is_empty());
}

#[test]
fn a_kept_selections_description_is_still_read_and_checked() {
    let dir = TempDir::new().unwrap();
    provided_a(dir.path());
    let lock = lock_of(dir.path());
    fs::write(dir.path().join("sets/test.json"), "{}").unwrap();

    let error = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap_err();

    assert_eq!(error.code(), "provider-set-sha256-mismatch");
}

/// Roots `.` and `app`, live packages, each using A, captured at `vendor/a`.
fn two_roots_using_a(dir: &Path) {
    project(dir, ".", "0.1.0", &[(A, None)]);
    project(dir, APP, "0.1.0", &[(A, None)]);
    project(dir, "vendor/a", "1.0.0", &[]);
    write_sources(
        dir,
        &json!({"roots": [".", APP], "bindings": [path_binding(A, "vendor/a", "captured", None)]}),
    );
}

#[test]
fn a_listed_root_that_is_not_selected_keeps_its_closure_unchanged() {
    let dir = TempDir::new().unwrap();
    two_roots_using_a(dir.path());
    let lock = lock_of(dir.path());
    // Both roots now use B too, but only `.` is resolved.
    project(dir.path(), ".", "0.1.0", &[(A, None), (B, None)]);
    project(dir.path(), APP, "0.1.0", &[(A, None), (B, None)]);
    project(dir.path(), "libs/b", "1.0.0", &[]);
    write_sources(
        dir.path(),
        &json!({"roots": [".", APP], "bindings": [
            path_binding(A, "vendor/a", "captured", None),
            path_binding(B, "libs/b", "live", None),
        ]}),
    );
    let roots = [".".to_owned()];

    let (resolution, _) = by_plan(dir.path(), &plan(Some(&lock), Some(&roots))).unwrap();

    assert!(resolution.closures["."].packages.contains_key(B));
    assert_eq!(resolution.closures[APP], lock.closures()[APP]);
}

#[test]
fn without_a_kept_lock_only_the_selected_roots_have_closures() {
    let dir = TempDir::new().unwrap();
    two_roots_using_a(dir.path());
    let roots = [APP.to_owned()];

    let (resolution, _) = by_plan(dir.path(), &plan(None, Some(&roots))).unwrap();

    assert_eq!(resolution.closures.keys().collect::<Vec<_>>(), [APP]);
}

#[test]
fn a_root_no_longer_listed_loses_its_closure() {
    let dir = TempDir::new().unwrap();
    two_roots_using_a(dir.path());
    let lock = lock_of(dir.path());
    write_sources(
        dir.path(),
        &json!({"bindings": [path_binding(A, "vendor/a", "captured", None)]}),
    );

    let (resolution, _) = by_plan(dir.path(), &plan(Some(&lock), None)).unwrap();

    assert_eq!(resolution.closures.keys().collect::<Vec<_>>(), ["."]);
}

#[test]
fn an_override_used_only_by_a_kept_closure_is_used() {
    // `app` requires A at 2.0.0 and an override accepts 1.0.0. Resolving `.` alone keeps `app`'s
    // closure, which applies the override. Without it, the override is unused.
    let dir = TempDir::new().unwrap();
    project(dir.path(), ".", "0.1.0", &[(A, None)]);
    project(dir.path(), APP, "0.1.0", &[(A, Some("2.0.0"))]);
    project(dir.path(), "vendor/a", "1.0.0", &[]);
    write_sources(
        dir.path(),
        &json!({
            "roots": [".", APP],
            "bindings": [path_binding(A, "vendor/a", "captured", None)],
            "overrides": [{"usedBy": APP, "iri": A, "constraint": "2.0.0", "accept": "1.0.0",
                           "reason": "Testing"}],
        }),
    );
    let lock = lock_of(dir.path());
    let roots = [".".to_owned()];

    assert!(by_plan(dir.path(), &plan(Some(&lock), Some(&roots))).is_ok());
    let error = by_plan(dir.path(), &plan(None, Some(&roots))).unwrap_err();
    assert_eq!(error.code(), "unused-override");
}

#[test]
fn only_the_selected_roots_root_bindings_are_checked() {
    // `app` has a root binding for B, which it doesn't use.
    let dir = TempDir::new().unwrap();
    two_roots_using_a(dir.path());
    project(dir.path(), "libs/b", "1.0.0", &[]);
    write_sources(
        dir.path(),
        &json!({
            "roots": [".", APP],
            "bindings": [path_binding(A, "vendor/a", "captured", None)],
            "rootBindings": [path_binding(B, "libs/b", "live", Some(APP))],
        }),
    );
    let dot = [".".to_owned()];
    let app = [APP.to_owned()];

    assert!(by_plan(dir.path(), &plan(None, Some(&dot))).is_ok());
    let error = by_plan(dir.path(), &plan(None, Some(&app))).unwrap_err();
    assert_eq!(error.code(), "unused-root-binding");
}
