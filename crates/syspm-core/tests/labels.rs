//! Labels (docs/specs/freshness.md section 8), checked against the vectors in
//! tests/fixtures/freshness/. Each case's `after` state is written as a workspace, and its sources
//! file gives the labels.
//!
//! Only `mutable` labels exist yet. `local-substitution` needs machine-local settings, which don't
//! exist yet, so that label is left out of the one case that expects it.

mod common;

use common::{freshness_base, patched, read_vectors, write_workspace_as_written};
use serde_json::{Value, json};
use syspm_core::{JsonLimits, SourcesFile, labels, read_sources, read_sources_file};

const UNITS: &str = "https://example.invalid/syspm-experiment/units-library.kpar";

/// The labels expected from `labels`: the case's own, without `local-substitution` ones.
fn expected_labels(case: &Value, defaults: &Value) -> Vec<String> {
    let labels = case["expected"]
        .get("labels")
        .unwrap_or(&defaults["labels"]);
    labels
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap().to_owned())
        .filter(|l| !l.starts_with("local-substitution "))
        .collect()
}

#[test]
fn each_freshness_case_gives_its_labels() {
    let cases = read_vectors("freshness/cases.json");
    let base = freshness_base();
    let mut failures = Vec::new();
    let mut checked = 0;
    for case in cases["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let none = json!({});
        let before = patched(&base, case.get("before").unwrap_or(&none));
        let after = patched(&before, case.get("after").unwrap_or(&none));

        let dir = tempfile::tempdir().unwrap();
        write_workspace_as_written(&after, dir.path());
        let sources_path = dir.path().join(".project-sources.json");
        let sources = read_sources_file(&sources_path, JsonLimits::default()).unwrap();

        // Compared as lists, not sets: the order is part of the result.
        let (got, wanted) = (labels(&sources), expected_labels(case, &cases["defaults"]));
        if got != wanted {
            failures.push(format!("{name}\n  got      {got:?}\n  expected {wanted:?}"));
        }
        checked += 1;
    }
    assert_eq!(checked, 50, "tests/fixtures/freshness/README.md counts 50");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_local_substitution_case_is_the_only_one_with_a_label_left_out() {
    let cases = read_vectors("freshness/cases.json");
    let with_substitution: Vec<&str> = cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| {
            case["expected"]["labels"]
                .as_array()
                .is_some_and(|l| l.iter().any(|l| l.as_str().unwrap().starts_with("local-")))
        })
        .map(|case| case["name"].as_str().unwrap())
        .collect();
    assert_eq!(with_substitution, ["local-substitution"]);
}

/// A sources file with `roots`, `bindings` and `root_bindings`, and nothing else.
fn sources(roots: &[&str], bindings: Value, root_bindings: Value) -> SourcesFile {
    let document = json!({
        "format": "project-sources-v1",
        "roots": roots,
        "bindings": bindings,
        "rootBindings": root_bindings,
        "overrides": [],
        "providerSet": null,
        "rootProviderSets": [],
    });
    let text = serde_json::to_string_pretty(&document).unwrap();
    read_sources(text.as_bytes(), JsonLimits::default()).unwrap()
}

/// A path binding of `iri` to `path`, of `kind` `live` or `captured`.
fn path_binding(iri: &str, path: &str, kind: &str) -> Value {
    json!({"iri": iri, "kind": kind, "origin": {"path": path}})
}

#[test]
fn every_root_is_mutable_and_bindings_other_than_live_ones_are_not() {
    let git = json!({
        "iri": "https://example.invalid/libs/git.kpar",
        "origin": {"git": {"commit": "0123456789abcdef0123456789abcdef01234567",
                           "subdirectory": "models/git", "url": "https://example.invalid/git.git"}},
    });
    let archive = json!({
        "iri": "https://example.invalid/libs/archive.kpar",
        "origin": {"archive": {
            "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "url": "https://example.invalid/archive.kpar",
        }},
    });
    let captured = path_binding(
        "https://example.invalid/libs/captured.kpar",
        "c",
        "captured",
    );
    let got = labels(&sources(
        &[".", "tools"],
        json!([archive, captured, git]),
        json!([]),
    ));
    assert_eq!(got, ["mutable .", "mutable tools"]);
}

#[test]
fn a_live_root_binding_is_mutable() {
    let mut root_binding = path_binding(UNITS, "units", "live");
    root_binding["root"] = json!(".");
    let got = labels(&sources(&["."], json!([]), json!([root_binding])));
    assert_eq!(got, ["mutable .", format!("mutable {UNITS}").as_str()]);
}

#[test]
fn a_live_binding_nothing_uses_is_still_mutable() {
    // No root here uses units-library, and the label comes from the sources file alone.
    let got = labels(&sources(
        &["."],
        json!([path_binding(UNITS, "units", "live")]),
        json!([]),
    ));
    assert_eq!(got, ["mutable .", format!("mutable {UNITS}").as_str()]);
}

#[test]
fn an_iri_bound_live_twice_has_one_label() {
    let mut root_binding = path_binding(UNITS, "units-for-tools", "live");
    root_binding["root"] = json!("tools");
    let got = labels(&sources(
        &[".", "tools"],
        json!([path_binding(UNITS, "units", "live")]),
        json!([root_binding]),
    ));
    assert_eq!(
        got,
        [
            "mutable .",
            format!("mutable {UNITS}").as_str(),
            "mutable tools"
        ]
    );
}

#[test]
fn labels_are_sorted_by_byte_order() {
    // Byte order puts every capital letter before every small one, and "." before both.
    let got = labels(&sources(&["alpha", "Beta", "."], json!([]), json!([])));
    assert_eq!(got, ["mutable .", "mutable Beta", "mutable alpha"]);
}
