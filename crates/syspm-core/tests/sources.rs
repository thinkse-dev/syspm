//! The sources file and provider-set description (docs/specs/sources.md), against
//! tests/fixtures/sources/: the codes of their errors, each format read against its vectors, and
//! each read from a file.

mod common;

use common::fixture;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::Debug;
use std::fs;
use std::io;
use std::path::Path;
use syspm_core::{
    Archive, ArchiveLocation, Binding, BindingOrigin, ContentDigest, FormatCode, GitCommit, GitRef,
    GitRequest, InvalidDocument, JsonLimits, Override, PathKind, Provided, ProviderSet,
    ProviderSetSelection, ReadError, ReadFormatFileError, ResolvedOrigin, RootBinding,
    RootSelection, SourcesFile, UsedBy, ValueError, read_provider_set, read_provider_set_file,
    read_sources, read_sources_file,
};

/// Every reading code (docs/specs/shared-formats.md section 8).
const READ_ERRORS: [ReadError; 12] = [
    ReadError::MaxJsonBytes,
    ReadError::ByteOrderMark,
    ReadError::InvalidUtf8,
    ReadError::InvalidJson,
    ReadError::DuplicateName,
    ReadError::NumberNotAllowed,
    ReadError::LoneSurrogate,
    ReadError::Noncharacter,
    ReadError::MaxJsonDepth,
    ReadError::NotAnObject,
    ReadError::MissingFormat,
    ReadError::UnsupportedFormat,
];

/// Every value code (docs/specs/shared-formats.md section 6).
const VALUE_ERRORS: [ValueError; 11] = [
    ValueError::EmptyPath,
    ValueError::AbsolutePath,
    ValueError::InvalidSegment,
    ValueError::Backslash,
    ValueError::ControlCharacter,
    ValueError::UnassignedCodePoint,
    ValueError::NotNfc,
    ValueError::InvalidDigest,
    ValueError::InvalidCommit,
    ValueError::CredentialsInUrl,
    ValueError::LocalUrl,
];

/// The codes the two formats add, with their spelling in docs/specs/shared-formats.md section 8
/// and docs/specs/sources.md.
const OWN_CODES: [(FormatCode, &str); 9] = [
    (FormatCode::UnknownProperty, "unknown-property"),
    (FormatCode::MissingProperty, "missing-property"),
    (FormatCode::InvalidType, "invalid-type"),
    (FormatCode::InvalidValue, "invalid-value"),
    (FormatCode::DuplicateEntry, "duplicate-entry"),
    (FormatCode::InvalidOrigin, "invalid-origin"),
    (FormatCode::PropertyNotAllowed, "property-not-allowed"),
    (FormatCode::UnknownRoot, "unknown-root"),
    (FormatCode::InexactConstraint, "inexact-constraint"),
];

#[test]
fn format_codes_are_spelled_as_the_specifications_spell_them() {
    for (code, expected) in OWN_CODES {
        assert_eq!(code.code(), expected, "{code:?}");
    }
}

#[test]
fn reading_and_value_codes_keep_their_own_spelling() {
    // A reading error is reported in the same list as the schema errors, at the pointer "".
    for error in READ_ERRORS {
        assert_eq!(FormatCode::Read(error).code(), error.code(), "{error:?}");
    }
    for error in VALUE_ERRORS {
        assert_eq!(FormatCode::Value(error).code(), error.code(), "{error:?}");
    }
}

#[test]
fn every_code_is_distinct() {
    // A code names one rule, so no two variants, wrapped or not, may share a spelling.
    let codes: Vec<&str> = OWN_CODES
        .iter()
        .map(|(code, _)| code.code())
        .chain(
            READ_ERRORS
                .iter()
                .map(|error| FormatCode::Read(*error).code()),
        )
        .chain(
            VALUE_ERRORS
                .iter()
                .map(|error| FormatCode::Value(*error).code()),
        )
        .collect();
    let distinct: BTreeSet<&str> = codes.iter().copied().collect();
    assert_eq!(distinct.len(), codes.len());
}

// ---- reading the vectors
//
// The vectors have two groups, `sources` and `providerSet`, named as in cases.json.

/// The vectors, tests/fixtures/sources/cases.json.
fn vectors() -> Value {
    let text = fs::read_to_string(fixture("sources/cases.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The text of a valid vector's file, in tests/fixtures/sources/valid/.
fn valid_text(file: &str) -> String {
    fs::read_to_string(fixture("sources/valid").join(file)).unwrap()
}

/// The valid document named `name` in the vectors' `group`, as JSON.
fn valid_document(group: &str, name: &str) -> Value {
    let vectors = vectors();
    let case = vectors[group]["valid"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no valid {group} vector named {name:?}"));
    serde_json::from_str(&valid_text(case["file"].as_str().unwrap())).unwrap()
}

/// The value a patch path's step leads to: an object member by name, or an array item by index.
fn step<'a>(value: &'a mut Value, step: &Value) -> &'a mut Value {
    match step {
        Value::String(key) => &mut value[key.as_str()],
        Value::Number(index) => &mut value[usize::try_from(index.as_u64().unwrap()).unwrap()],
        other => panic!("a patch step is a name or an index, not {other}"),
    }
}

/// `document` with the patch operations of a vector applied: `set`, `remove`, `rename` and
/// `append`, each at a `path` of names and indexes.
fn patched(mut document: Value, operations: &[Value]) -> Value {
    for operation in operations {
        let path = operation["path"].as_array().unwrap();
        let (last, parents) = path.split_last().unwrap();
        let target = parents.iter().fold(&mut document, step);
        match operation["op"].as_str().unwrap() {
            "set" => *step(target, last) = operation["value"].clone(),
            "append" => step(target, last)
                .as_array_mut()
                .unwrap()
                .push(operation["value"].clone()),
            "remove" => match (target, last) {
                (Value::Object(object), Value::String(key)) => {
                    object.remove(key).unwrap();
                }
                (Value::Array(array), Value::Number(index)) => {
                    array.remove(usize::try_from(index.as_u64().unwrap()).unwrap());
                }
                (_, last) => panic!("cannot remove {last}"),
            },
            "rename" => {
                let object = target.as_object_mut().unwrap();
                let value = object.remove(last.as_str().unwrap()).unwrap();
                object.insert(operation["to"].as_str().unwrap().to_owned(), value);
            }
            other => panic!("unknown patch operation {other:?}"),
        }
    }
    document
}

/// The bytes of an invalid vector in `group`. That is either its `text`, or its base document (a
/// valid vector from the same group) patched and written out.
///
/// The patched document is written by `serde_json`, not in the fixed layout of
/// docs/specs/shared-formats.md section 7. That's fine: the errors depend only on what the text
/// parses to, and arrays keep their order, which the duplicate-key checks rely on.
fn invalid_bytes(group: &str, case: &Value) -> Vec<u8> {
    if let Some(text) = case["text"].as_str() {
        return text.as_bytes().to_vec();
    }
    let base = valid_document(group, case["base"].as_str().unwrap());
    let operations = case["patch"].as_array().map_or(&[][..], Vec::as_slice);
    let mut text = serde_json::to_string_pretty(&patched(base, operations)).unwrap();
    text.push('\n');
    text.into_bytes()
}

/// Reads a sources file with the default limits.
fn read(bytes: &[u8]) -> Result<SourcesFile, InvalidDocument> {
    read_sources(bytes, JsonLimits::default())
}

/// Writes out `document` and reads it as a sources file.
fn read_document(document: &Value) -> Result<SourcesFile, InvalidDocument> {
    read(serde_json::to_string_pretty(document).unwrap().as_bytes())
}

/// Reads a provider-set description with the default limits.
fn read_set(bytes: &[u8]) -> Result<ProviderSet, InvalidDocument> {
    read_provider_set(bytes, JsonLimits::default())
}

/// Writes out `document` and reads it as a provider-set description.
fn read_set_document(document: &Value) -> Result<ProviderSet, InvalidDocument> {
    read_set(serde_json::to_string_pretty(document).unwrap().as_bytes())
}

/// The errors of an invalid document, as `(code, pointer)` pairs in its order.
fn errors<T: Debug>(result: Result<T, InvalidDocument>) -> Vec<(String, String)> {
    match result {
        Ok(file) => panic!("the document is valid: {file:?}"),
        Err(invalid) => invalid
            .errors()
            .iter()
            .map(|error| (error.code.code().to_owned(), error.pointer.clone()))
            .collect(),
    }
}

/// `(code, pointer)` pairs, sorted as an [`InvalidDocument`] sorts them: by the pointer's UTF-8
/// bytes, then by the code.
fn sorted(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(code, pointer)| ((*code).to_owned(), (*pointer).to_owned()))
        .collect();
    pairs.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    pairs
}

/// Asserts that `read` reads every valid vector in `group`.
fn assert_valid_vectors<T>(group: &str, read: fn(&[u8]) -> Result<T, InvalidDocument>) {
    let vectors = vectors();
    for case in vectors[group]["valid"].as_array().unwrap() {
        let text = valid_text(case["file"].as_str().unwrap());
        if let Err(invalid) = read(text.as_bytes()) {
            panic!("{group} {}: {invalid}", case["name"]);
        }
    }
}

/// Asserts that `read` gives every invalid vector in `group` its expected errors, and that the
/// group has the `count` vectors tests/fixtures/sources/README.md gives.
///
/// Every vector runs before any failure is reported, so a single run shows them all.
fn assert_invalid_vectors<T: Debug>(
    group: &str,
    count: usize,
    read: fn(&[u8]) -> Result<T, InvalidDocument>,
) {
    let vectors = vectors();
    let cases = vectors[group]["invalid"].as_array().unwrap();
    assert_eq!(
        cases.len(),
        count,
        "tests/fixtures/sources/README.md counts {count} {group} vectors"
    );
    let mut failures = Vec::new();
    for case in cases {
        let expected: Vec<(&str, &str)> = case["expected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| (pair[0].as_str().unwrap(), pair[1].as_str().unwrap()))
            .collect();
        let expected = sorted(&expected);
        match read(&invalid_bytes(group, case)) {
            Ok(_) => failures.push(format!("{}: read as valid", case["name"])),
            Err(invalid) => {
                let found = errors::<T>(Err(invalid));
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

// ---- the sources file against its vectors

#[test]
fn every_valid_sources_file_is_read() {
    assert_valid_vectors("sources", read);
}

#[test]
fn every_invalid_sources_vector_gives_its_errors() {
    assert_invalid_vectors("sources", 49, read);
}

#[test]
fn the_minimal_file_has_one_root_and_nothing_else() {
    let text = valid_text("minimal.project-sources.json");
    assert_eq!(
        read(text.as_bytes()).unwrap(),
        SourcesFile {
            roots: vec![".".into()],
            bindings: vec![],
            root_bindings: vec![],
            overrides: vec![],
            provider_set: None,
            root_provider_sets: vec![],
        }
    );
}

#[test]
fn each_kind_of_origin_and_a_package_override_are_read() {
    let text = valid_text("all-origins.project-sources.json");
    assert_eq!(
        read(text.as_bytes()).unwrap(),
        SourcesFile {
            roots: vec![".".into()],
            bindings: vec![
                Binding {
                    iri: "https://example.invalid/libs/a.kpar".into(),
                    origin: BindingOrigin::Path {
                        path: "libs/a".into(),
                        kind: PathKind::Live,
                    },
                },
                Binding {
                    iri: "https://example.invalid/libs/b.kpar".into(),
                    origin: BindingOrigin::Archive(Archive {
                        location: ArchiveLocation::Url(
                            "https://example.invalid/releases/b-1.2.0.kpar".into()
                        ),
                        sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
                            .into(),
                    }),
                },
                Binding {
                    iri: "https://example.invalid/libs/c.kpar".into(),
                    origin: BindingOrigin::Git(GitRequest {
                        url: "ssh://example.invalid/team/c.git".into(),
                        subdirectory: "models/c".into(),
                        git_ref: GitRef::Branch("main".into()),
                    }),
                },
            ],
            root_bindings: vec![],
            overrides: vec![Override {
                used_by: UsedBy::Package("https://example.invalid/libs/a.kpar".into()),
                iri: "https://example.invalid/libs/b.kpar".into(),
                constraint: "1.3.0".into(),
                accept: "1.2.0".into(),
                reason: "a asks for 1.3.0, which is not published; 1.2.0 has what a uses".into(),
            }],
            provider_set: Some(ProviderSetSelection {
                path: "providers/sysml-2026-05.provider-set.json".into(),
                sha256: "0000000000000000000000000000000000000000000000000000000000000001".into(),
            }),
            root_provider_sets: vec![],
        }
    );
}

#[test]
fn root_bindings_root_selections_and_a_root_override_are_read() {
    let text = valid_text("root-overrides.project-sources.json");
    let file = read(text.as_bytes()).unwrap();
    assert_eq!(file.roots, ["apps/test-rig", "apps/vehicle", "libs/shared"]);
    assert_eq!(
        file.overrides[0].used_by,
        UsedBy::Root("apps/test-rig".into())
    );
    assert_eq!(
        file.root_bindings,
        [
            RootBinding {
                root: "apps/test-rig".into(),
                binding: Binding {
                    iri: "https://example.invalid/libs/gauge.kpar".into(),
                    origin: BindingOrigin::Git(GitRequest {
                        url: "https://example.invalid/gauge.git".into(),
                        subdirectory: ".".into(),
                        git_ref: GitRef::Commit("1edc2e520f81db9ad48260ba54b936d34ab848b4".into()),
                    }),
                },
            },
            RootBinding {
                root: "apps/vehicle".into(),
                binding: Binding {
                    iri: "https://example.invalid/libs/gauge.kpar".into(),
                    origin: BindingOrigin::Path {
                        path: "vendor/gauge-0.1.0".into(),
                        kind: PathKind::Captured,
                    },
                },
            },
            RootBinding {
                root: "apps/vehicle".into(),
                binding: Binding {
                    iri: "https://example.invalid/libs/only-vehicle.kpar".into(),
                    origin: BindingOrigin::Path {
                        path: "libs/only-vehicle".into(),
                        kind: PathKind::Live,
                    },
                },
            },
        ]
    );
    assert_eq!(
        file.root_provider_sets,
        [
            RootSelection {
                root: "apps/test-rig".into(),
                provider_set: None,
            },
            RootSelection {
                root: "apps/vehicle".into(),
                provider_set: Some(ProviderSetSelection {
                    path: "providers/kerml-1.0.json".into(),
                    sha256: "0000000000000000000000000000000000000000000000000000000000000003"
                        .into(),
                }),
            },
        ]
    );
}

// ---- what the vectors do not tell apart, on small documents based on `minimal`

/// The `minimal` sources file with `property` set to `value`.
fn minimal_with(property: &str, value: Value) -> Value {
    let mut document = valid_document("sources", "minimal");
    document[property] = value;
    document
}

/// An override of `urn:example:p` for `used_by`, valid in every other way.
fn override_for(used_by: &str) -> Value {
    json!({
        "usedBy": used_by,
        "iri": "urn:example:p",
        "constraint": "1.0.0",
        "accept": "1.0.1",
        "reason": "r",
    })
}

#[test]
fn a_top_level_property_missing_stops_the_check() {
    // The empty `roots` isn't reported once `providerSet` is missing.
    let mut document = minimal_with("roots", json!([]));
    document.as_object_mut().unwrap().remove("providerSet");
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[("missing-property", "/providerSet")])
    );
}

#[test]
fn an_invalid_root_is_still_compared_and_still_listed() {
    // A root is compared whenever it is a string. The invalid `/a` is still a listed root, so an
    // override for it is not `unknown-root`.
    let mut document = minimal_with("roots", json!([".", "/a", "/a"]));
    document["overrides"] = json!([override_for("/a")]);
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("absolute-path", "/roots/1"),
            ("absolute-path", "/roots/2"),
            ("duplicate-entry", "/roots/2"),
        ])
    );
}

#[test]
fn an_override_with_an_empty_value_is_not_compared() {
    // An override is keyed only when all five values are non-empty strings.
    let mut first = override_for(".");
    first["reason"] = json!("");
    let document = minimal_with("overrides", json!([first, override_for(".")]));
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[("invalid-value", "/overrides/0/reason")])
    );
}

#[test]
fn an_override_for_an_unknown_root_is_still_compared() {
    let document = minimal_with(
        "overrides",
        json!([override_for("apps/none"), override_for("apps/none")]),
    );
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("unknown-root", "/overrides/0/usedBy"),
            ("unknown-root", "/overrides/1/usedBy"),
            ("duplicate-entry", "/overrides/1"),
        ])
    );
}

#[test]
fn used_by_with_a_scheme_is_a_package_and_without_one_a_root() {
    let document = minimal_with(
        "overrides",
        json!([override_for("."), override_for("urn:example:user")]),
    );
    let file = read_document(&document).unwrap();
    assert_eq!(file.overrides[0].used_by, UsedBy::Root(".".into()));
    assert_eq!(
        file.overrides[1].used_by,
        UsedBy::Package("urn:example:user".into())
    );
}

#[test]
fn a_binding_kind_is_checked_when_its_origin_is_invalid() {
    let document = minimal_with(
        "bindings",
        json!([{"iri": "urn:example:a", "origin": {}, "kind": "sometimes"}]),
    );
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("invalid-value", "/bindings/0/kind"),
            ("invalid-origin", "/bindings/0/origin"),
        ])
    );
}

#[test]
fn a_binding_without_an_origin_still_checks_its_iri() {
    // With no origin there is no kind of origin, so a valid `kind` is neither required nor
    // refused.
    let document = minimal_with("bindings", json!([{"iri": "", "kind": "live"}]));
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("invalid-value", "/bindings/0/iri"),
            ("missing-property", "/bindings/0/origin"),
        ])
    );
}

#[test]
fn a_binding_with_an_invalid_origin_is_still_compared() {
    let binding = json!({"iri": "urn:example:a", "origin": {"svn": "x"}});
    let document = minimal_with("bindings", json!([binding, binding]));
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("invalid-origin", "/bindings/0/origin"),
            ("invalid-origin", "/bindings/1/origin"),
            ("duplicate-entry", "/bindings/1"),
        ])
    );
}

#[test]
fn a_root_binding_without_a_root_is_not_compared() {
    let binding = json!({"iri": "urn:example:a", "kind": "live", "origin": {"path": "a"}});
    let document = minimal_with("rootBindings", json!([binding, binding]));
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("missing-property", "/rootBindings/0/root"),
            ("missing-property", "/rootBindings/1/root"),
        ])
    );
}

#[test]
fn a_root_binding_for_an_unknown_root_is_still_compared() {
    let binding = json!({
        "root": "apps/none",
        "iri": "urn:example:a",
        "kind": "live",
        "origin": {"path": "a"},
    });
    let document = minimal_with("rootBindings", json!([binding, binding]));
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("unknown-root", "/rootBindings/0/root"),
            ("unknown-root", "/rootBindings/1/root"),
            ("duplicate-entry", "/rootBindings/1"),
        ])
    );
}

#[test]
fn a_root_selection_is_compared_by_root_even_when_invalid() {
    let selection = json!({"root": ".", "providerSet": "set-a"});
    let document = minimal_with("rootProviderSets", json!([selection, selection]));
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[
            ("invalid-type", "/rootProviderSets/0/providerSet"),
            ("invalid-type", "/rootProviderSets/1/providerSet"),
            ("duplicate-entry", "/rootProviderSets/1"),
        ])
    );
}

#[test]
fn a_workspace_binding_has_no_root() {
    // `root` belongs only to a root binding (docs/specs/sources.md section 2).
    let document = minimal_with(
        "bindings",
        json!([{"root": ".", "iri": "urn:example:a", "kind": "live", "origin": {"path": "a"}}]),
    );
    assert_eq!(
        errors(read_document(&document)),
        sorted(&[("unknown-property", "/bindings/0/root")])
    );
}

// ---- the provider-set description against its vectors

#[test]
fn every_valid_provider_set_is_read() {
    assert_valid_vectors("providerSet", read_set);
}

#[test]
fn every_invalid_provider_set_vector_gives_its_errors() {
    assert_invalid_vectors("providerSet", 10, read_set);
}

#[test]
fn an_empty_set_is_valid() {
    // docs/specs/sources.md section 4: "An empty set is valid."
    let text = valid_text("example-set-a.provider-set.json");
    assert_eq!(
        read_set(text.as_bytes()).unwrap(),
        ProviderSet {
            name: "Example standard library set A".into(),
            provides: vec![],
        }
    );
}

#[test]
fn a_path_origin_and_its_digest_are_read() {
    let text = valid_text("units-set.provider-set.json");
    assert_eq!(
        read_set(text.as_bytes()).unwrap(),
        ProviderSet {
            name: "Example set providing units-library".into(),
            provides: vec![Provided {
                iri: "https://example.invalid/syspm-experiment/units-library.kpar".into(),
                version: "0.1.0".into(),
                origin: ResolvedOrigin::Path("vendor/units-library".into()),
                digest: ContentDigest {
                    format: "included-tree-v1".into(),
                    policy: "default-v1".into(),
                    sha256: "2faacc0d62a4139493b03a6ea1c43caefcbb749d5443f78a958f203a729429a7"
                        .into(),
                },
            }],
        }
    );
}

#[test]
fn the_real_release_set_is_read_at_its_commit_in_file_order() {
    let text = valid_text("sysml-2026-05.provider-set.json");
    let set = read_set(text.as_bytes()).unwrap();
    let iris: Vec<&str> = set
        .provides
        .iter()
        .map(|entry| entry.iri.as_str())
        .collect();
    assert_eq!(
        iris,
        [
            "https://www.omg.org/spec/KerML/20250201/Data-Type-Library.kpar",
            "https://www.omg.org/spec/KerML/20250201/Function-Library.kpar",
            "https://www.omg.org/spec/KerML/20250201/Semantic-Library.kpar",
            "https://www.omg.org/spec/SysML/20250201/Quantities-and-Units-Domain-Library.kpar",
            "https://www.omg.org/spec/SysML/20250201/Systems-Library.kpar",
        ]
    );
    assert_eq!(
        set.provides[0],
        Provided {
            iri: "https://www.omg.org/spec/KerML/20250201/Data-Type-Library.kpar".into(),
            version: "1.1.0-dev.20260501".into(),
            origin: ResolvedOrigin::Git(GitCommit {
                url: "https://github.com/Systems-Modeling/SysML-v2-Release.git".into(),
                subdirectory: "sysml.library/Kernel Libraries/Kernel Data Type Library".into(),
                commit: "de1070ae8e79c21532b8004fc663d47b35d0e9fa".into(),
            }),
            digest: ContentDigest {
                format: "included-tree-v1".into(),
                policy: "default-v1".into(),
                sha256: "abe1ca7c472118e5287cfda4c55b5c80f783eb4f95b42b6bfd8f1292754f5a0c".into(),
            },
        }
    );
}

// ---- what the vectors do not tell apart, on small descriptions based on `example-set-a`

/// A provided entry for `iri` at the path `libs/a`, valid in every other way.
fn provided(iri: &str) -> Value {
    json!({
        "iri": iri,
        "version": "1.0.0",
        "origin": {"path": "libs/a"},
        "digest": {
            "format": "included-tree-v1",
            "policy": "default-v1",
            "algorithm": "sha256",
            "value": "0000000000000000000000000000000000000000000000000000000000000000",
        },
    })
}

/// The empty set `example-set-a` providing `entries`.
fn set_providing(entries: &[Value]) -> Value {
    let mut document = valid_document("providerSet", "example-set-a");
    document["provides"] = Value::Array(entries.to_vec());
    document
}

#[test]
fn an_archive_origin_is_read() {
    let mut entry = provided("urn:example:a");
    entry["origin"] = json!({"archive": {
        "url": "https://example.invalid/releases/a-1.0.0.kpar",
        "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    }});
    let set = read_set_document(&set_providing(&[entry])).unwrap();
    assert_eq!(
        set.provides[0].origin,
        ResolvedOrigin::Archive(Archive {
            location: ArchiveLocation::Url("https://example.invalid/releases/a-1.0.0.kpar".into()),
            sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".into(),
        })
    );
}

#[test]
fn a_version_may_be_any_string_even_empty() {
    // Versions are opaque (docs/specs/package-identity.md section 4), so only the type is checked.
    let mut entry = provided("urn:example:a");
    entry["version"] = json!("");
    let set = read_set_document(&set_providing(&[entry])).unwrap();
    assert_eq!(set.provides[0].version, "");

    let mut entry = provided("urn:example:a");
    entry["version"] = json!(true);
    assert_eq!(
        errors(read_set_document(&set_providing(&[entry]))),
        sorted(&[("invalid-type", "/provides/0/version")])
    );
}

#[test]
fn a_digest_format_and_policy_are_kept_as_given() {
    // Not checked here: a wrong one fails when the digest is recomputed (included-tree.md H3).
    let mut entry = provided("urn:example:a");
    entry["digest"]["format"] = json!("included-tree-v9");
    entry["digest"]["policy"] = json!("");
    let set = read_set_document(&set_providing(&[entry])).unwrap();
    assert_eq!(set.provides[0].digest.format, "included-tree-v9");
    assert_eq!(set.provides[0].digest.policy, "");
}

#[test]
fn a_provided_entry_has_no_kind() {
    // `kind` belongs to a binding in the sources file; a provided package is always captured.
    let mut entry = provided("urn:example:a");
    entry["kind"] = json!("live");
    assert_eq!(
        errors(read_set_document(&set_providing(&[entry]))),
        sorted(&[("unknown-property", "/provides/0/kind")])
    );
}

#[test]
fn a_resolved_git_origin_with_a_tag_as_well_is_only_an_unknown_property() {
    // It isn't also `invalid-origin`. That is the rule for a requested Git origin's references.
    let mut entry = provided("urn:example:a");
    entry["origin"] = json!({"git": {
        "url": "https://example.invalid/a.git",
        "subdirectory": ".",
        "commit": "1edc2e520f81db9ad48260ba54b936d34ab848b4",
        "tag": "v1.0.0",
    }});
    assert_eq!(
        errors(read_set_document(&set_providing(&[entry]))),
        sorted(&[("unknown-property", "/provides/0/origin/git/tag")])
    );
}

#[test]
fn an_entry_with_an_invalid_origin_or_digest_is_still_compared() {
    let mut first = provided("urn:example:a");
    first["origin"] = json!({"svn": "x"});
    let mut second = provided("urn:example:a");
    second["digest"]["algorithm"] = json!("sha1");
    assert_eq!(
        errors(read_set_document(&set_providing(&[first, second]))),
        sorted(&[
            ("invalid-origin", "/provides/0/origin"),
            ("invalid-digest", "/provides/1/digest"),
            ("duplicate-entry", "/provides/1"),
        ])
    );
}

#[test]
fn an_entry_without_a_required_property_is_not_compared() {
    // An entry is keyed only when it has all four properties, so the second `urn:example:a` isn't
    // a duplicate.
    let mut second = provided("urn:example:a");
    second.as_object_mut().unwrap().remove("digest");
    assert_eq!(
        errors(read_set_document(&set_providing(&[
            provided("urn:example:a"),
            second,
        ]))),
        sorted(&[("missing-property", "/provides/1/digest")])
    );
}

#[test]
fn entries_with_empty_iris_are_not_compared() {
    assert_eq!(
        errors(read_set_document(&set_providing(&[
            provided(""),
            provided("")
        ]))),
        sorted(&[
            ("invalid-value", "/provides/0/iri"),
            ("invalid-value", "/provides/1/iri"),
        ])
    );
}

#[test]
fn every_entry_is_checked_after_one_fails() {
    let mut first = provided("urn:example:a");
    first["version"] = json!(null);
    let mut third = provided("urn:example:c");
    third["origin"] = json!({"path": "/abs"});
    assert_eq!(
        errors(read_set_document(&set_providing(&[
            first,
            provided("urn:example:b"),
            third,
        ]))),
        sorted(&[
            ("invalid-type", "/provides/0/version"),
            ("absolute-path", "/provides/2/origin/path"),
        ])
    );
}

#[test]
fn name_and_provides_are_each_checked() {
    let mut document = set_providing(&[]);
    document["name"] = json!(null);
    document["provides"] = json!({});
    assert_eq!(
        errors(read_set_document(&document)),
        sorted(&[("invalid-type", "/name"), ("invalid-type", "/provides")])
    );
}

#[test]
fn a_top_level_property_missing_stops_the_set_check() {
    // The empty `name` isn't reported once `provides` is missing.
    let mut document = set_providing(&[]);
    document["name"] = json!("");
    document.as_object_mut().unwrap().remove("provides");
    assert_eq!(
        errors(read_set_document(&document)),
        sorted(&[("missing-property", "/provides")])
    );
}

#[test]
fn a_sources_file_is_not_a_provider_set_and_a_provider_set_is_not_a_sources_file() {
    // The `format` is checked first, so the other format's properties are never reported.
    let sources = valid_text("minimal.project-sources.json");
    assert_eq!(
        errors(read_set(sources.as_bytes())),
        sorted(&[("unsupported-format", "")])
    );
    let set = valid_text("units-set.provider-set.json");
    assert_eq!(
        errors(read(set.as_bytes())),
        sorted(&[("unsupported-format", "")])
    );
}

// ---- reading from a file

/// The I/O error of reading `path`, which must be what `result` failed with.
fn io_error<T: Debug>(result: Result<T, ReadFormatFileError>, path: &Path) -> io::Error {
    match result {
        Err(ReadFormatFileError::Io {
            path: found,
            source,
        }) => {
            assert_eq!(found, path);
            source
        }
        other => panic!(
            "expected an I/O error for {}, found {other:?}",
            path.display()
        ),
    }
}

/// The errors in `path`, which `result` must have found invalid, as `(code, pointer)` pairs.
fn file_errors<T: Debug>(
    result: Result<T, ReadFormatFileError>,
    path: &Path,
) -> Vec<(String, String)> {
    match result {
        Err(ReadFormatFileError::Invalid {
            path: found,
            source,
        }) => {
            assert_eq!(found, path);
            errors::<T>(Err(source))
        }
        other => panic!("expected {} to be invalid, found {other:?}", path.display()),
    }
}

/// Limits with `max_bytes` and the default depth.
fn max_bytes(max_bytes: usize) -> JsonLimits {
    JsonLimits {
        max_bytes,
        ..JsonLimits::default()
    }
}

#[test]
fn a_sources_file_is_read_from_its_path() {
    let path = fixture("sources/valid/minimal.project-sources.json");
    let text = valid_text("minimal.project-sources.json");
    assert_eq!(
        read_sources_file(&path, JsonLimits::default()).unwrap(),
        read(text.as_bytes()).unwrap()
    );
}

#[test]
fn a_provider_set_is_read_from_its_path() {
    let path = fixture("sources/valid/units-set.provider-set.json");
    let text = valid_text("units-set.provider-set.json");
    assert_eq!(
        read_provider_set_file(&path, JsonLimits::default()).unwrap(),
        read_set(text.as_bytes()).unwrap()
    );
}

#[test]
fn a_missing_file_is_an_io_error_that_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-sources.json");
    let result = read_sources_file(&path, JsonLimits::default());
    let message = result.as_ref().unwrap_err().to_string();
    assert_eq!(message, format!("cannot read {}", path.display()));
    assert_eq!(io_error(result, &path).kind(), io::ErrorKind::NotFound);
}

#[test]
fn an_invalid_file_names_it_and_carries_every_error_as_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("set.provider-set.json");
    let mut document = set_providing(&[provided(""), provided("")]);
    document["name"] = json!("");
    fs::write(&path, serde_json::to_string_pretty(&document).unwrap()).unwrap();

    let result = read_provider_set_file(&path, JsonLimits::default());
    let error = result.as_ref().unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("invalid file {}", path.display())
    );
    // The cause is the `InvalidDocument` itself, so a caller can reach the list through `source`.
    let source = error.source().unwrap();
    assert!(source.downcast_ref::<InvalidDocument>().is_some());
    assert_eq!(
        file_errors(result, &path),
        sorted(&[
            ("invalid-value", "/name"),
            ("invalid-value", "/provides/0/iri"),
            ("invalid-value", "/provides/1/iri"),
        ])
    );
}

#[test]
fn a_file_unreadable_as_a_document_gives_one_error_at_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-sources.json");
    fs::write(&path, b"\xEF\xBB\xBF{}").unwrap();
    assert_eq!(
        file_errors(read_sources_file(&path, JsonLimits::default()), &path),
        sorted(&[("byte-order-mark", "")])
    );
}

#[test]
fn a_file_of_exactly_max_json_bytes_is_read_and_one_byte_more_is_not() {
    let path = fixture("sources/valid/example-set-a.provider-set.json");
    let size = usize::try_from(fs::metadata(&path).unwrap().len()).unwrap();
    assert!(read_provider_set_file(&path, max_bytes(size)).is_ok());
    assert_eq!(
        file_errors(read_provider_set_file(&path, max_bytes(size - 1)), &path),
        sorted(&[("resource-limit:maxJsonBytes", "")])
    );
}

#[test]
fn the_largest_limit_does_not_overflow() {
    // The file is read up to `maxJsonBytes + 1` bytes, which must saturate, not overflow.
    let path = fixture("sources/valid/minimal.project-sources.json");
    assert!(read_sources_file(&path, max_bytes(usize::MAX)).is_ok());
}

#[test]
fn a_huge_file_is_refused_without_being_read_whole() {
    // A sparse file of 64 GiB takes no space. Read whole, it would run out of memory or take
    // minutes; read up to `maxJsonBytes + 1` bytes, it is refused at once.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-sources.json");
    fs::File::create(&path).unwrap().set_len(64 << 30).unwrap();
    assert_eq!(
        file_errors(read_sources_file(&path, max_bytes(256)), &path),
        sorted(&[("resource-limit:maxJsonBytes", "")])
    );
}

#[test]
fn a_directory_is_an_io_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".project-sources.json");
    fs::create_dir(&path).unwrap();
    io_error(read_sources_file(&path, JsonLimits::default()), &path);
}

/// Only a regular file is read, as with the project manifest and metadata
/// (`read_regular_file` in interchange.rs). The specifications don't say. This is an assumption.
#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    #[test]
    fn a_symbolic_link_to_a_valid_file_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".project-sources.json");
        symlink(fixture("sources/valid/minimal.project-sources.json"), &path).unwrap();
        io_error(read_sources_file(&path, JsonLimits::default()), &path);
    }

    #[test]
    fn a_dangling_symbolic_link_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("set.provider-set.json");
        symlink(dir.path().join("none.json"), &path).unwrap();
        io_error(read_provider_set_file(&path, JsonLimits::default()), &path);
    }

    #[test]
    fn a_named_pipe_is_not_opened() {
        // Opening a FIFO blocks until a writer appears, so this test hangs if it is opened.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".project-sources.json");
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        io_error(read_sources_file(&path, JsonLimits::default()), &path);
    }

    #[test]
    fn a_device_is_not_read() {
        // Read up to the limit, /dev/zero would give `resource-limit:maxJsonBytes`, not an I/O
        // error.
        let path = Path::new("/dev/zero");
        io_error(read_sources_file(path, max_bytes(256)), path);
    }
}

/// `UsedBy` displays as the sources file writes it: a root path or a package IRI.
#[test]
fn used_by_displays_as_written() {
    assert_eq!(
        UsedBy::Root("apps/test-rig".to_owned()).to_string(),
        "apps/test-rig"
    );
    assert_eq!(
        UsedBy::Package("urn:example:p".to_owned()).to_string(),
        "urn:example:p"
    );
}
