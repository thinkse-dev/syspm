//! Helpers shared by the integration tests.

// Each test file is its own crate and only uses some of these.
#![allow(dead_code)]

use serde_json::Value;
use std::fmt::Debug;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use syspm_core::{InvalidDocument, JsonLimits, ReadFormatFileError};

/// The path of a fixture in the repository's `tests/fixtures` directory.
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// The canonical form of `path`, which is what `find_project_root` returns. It can differ from
/// `path` itself. For example, macOS temporary directories are reached through a symbolic link.
pub fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

/// Creates a file, along with any missing parent directories.
pub fn write_file(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Returns the JSON limits that a vector file writes as
/// `{"maxJsonBytes": .., "maxJsonDepth": ..}`, the names used in docs/specs/safety.md section 6.
pub fn json_limits(limits: &serde_json::Value) -> JsonLimits {
    let limit = |name: &str| usize::try_from(limits[name].as_u64().unwrap()).unwrap();
    JsonLimits {
        max_bytes: limit("maxJsonBytes"),
        max_depth: limit("maxJsonDepth"),
    }
}

/// Returns the bytes of a vector's document. A vector gives either its text, or
/// `{"hex": ".."}` for exact bytes such as invalid UTF-8.
pub fn document_bytes(bytes: &serde_json::Value) -> Vec<u8> {
    if let Some(text) = bytes.as_str() {
        return text.as_bytes().to_vec();
    }
    let hex = bytes["hex"].as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// Returns the shared-format vectors in tests/fixtures/shared-formats/cases.json.
pub fn shared_format_vectors() -> serde_json::Value {
    read_json(&fixture("shared-formats/cases.json"))
}

/// The parsed JSON file at `path`.
fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The `resolution` group of tests/fixtures/lock/cases.json.
fn resolution_cases() -> Vec<serde_json::Value> {
    let cases = read_json(&fixture("lock/cases.json"));
    cases["resolution"].as_array().unwrap().clone()
}

/// The name of every `resolution` case, in file order.
pub fn resolution_case_names() -> Vec<String> {
    resolution_cases()
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_owned())
        .collect()
}

/// The `resolution` case called `name`. Returns the freshness base state with the case's
/// `before` edits applied, and the code resolution must fail with.
pub fn resolution_case(name: &str) -> (serde_json::Value, String) {
    let case = resolution_cases()
        .into_iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no resolution case {name}"));
    let expected = case["expected"].as_str().unwrap().to_owned();
    (patched(&freshness_base(), &case["before"]), expected)
}

/// The base state of tests/fixtures/freshness/cases.json, which every resolution case edits.
pub fn freshness_base() -> serde_json::Value {
    read_json(&fixture("freshness/cases.json"))["base"].clone()
}

/// Applies `edits` to `state`. `tree` and `objects` are merged, and `null` removes a file or an
/// object. Every other key replaces the state's.
pub fn patched(state: &serde_json::Value, edits: &serde_json::Value) -> serde_json::Value {
    let mut state = state.clone();
    for (key, value) in edits.as_object().unwrap() {
        match key.as_str() {
            "tree" => apply_files(&mut state["tree"], value),
            "objects" => {
                let objects = state["objects"].as_object_mut().unwrap();
                for (iri, files) in value.as_object().unwrap() {
                    if files.is_null() {
                        objects.remove(iri);
                    } else {
                        let object = objects
                            .entry(iri.clone())
                            .or_insert_with(|| serde_json::json!({}));
                        apply_files(object, files);
                    }
                }
            }
            _ => state[key.as_str()] = value.clone(),
        }
    }
    state
}

/// Applies file edits (each a path mapped to a file or `null`) to a map of files.
fn apply_files(files: &mut serde_json::Value, edits: &serde_json::Value) {
    let files = files.as_object_mut().unwrap();
    for (path, file) in edits.as_object().unwrap() {
        if file.is_null() {
            files.remove(path);
        } else {
            files.insert(path.clone(), file.clone());
        }
    }
}

/// The bytes of a file in a state. `{"json": ..}` is written with a two-space indent and a final
/// newline, `{"hex": ..}` gives exact bytes, and anything else is text.
///
/// `serde_json` sorts object keys, so a file written from `json` may not keep the fixture's key
/// order. No vector hashes those files, so that doesn't matter.
fn file_bytes(file: &serde_json::Value) -> Vec<u8> {
    match file.get("json") {
        Some(json) => pretty(json).into_bytes(),
        None => document_bytes(file),
    }
}

/// `value` as JSON, with a two-space indent and a final newline.
fn pretty(value: &serde_json::Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap();
    text.push('\n');
    text
}

/// The workspace directory holding the stored objects for `iri`. It is `objects/` plus the IRI's
/// last segment, without `.kpar`.
pub fn object_directory(iri: &str) -> String {
    let name = iri.rsplit('/').next().unwrap();
    format!("objects/{}", name.strip_suffix(".kpar").unwrap_or(name))
}

/// Returns `binding` unchanged, unless it has a Git origin and `objects` holds content for its
/// IRI. Then it returns a captured path binding to that content's [`object_directory`] instead.
/// The content and version are what the Git binding would give, so the case's
/// expected code doesn't change, and resolution doesn't need Git.
fn without_git(binding: &serde_json::Value, objects: &serde_json::Value) -> serde_json::Value {
    let iri = binding["iri"].as_str().unwrap();
    if binding["origin"].get("git").is_none() || objects.get(iri).is_none() {
        return binding.clone();
    }
    let mut captured = binding.clone();
    captured["kind"] = serde_json::Value::from("captured");
    captured["origin"] = serde_json::json!({"path": object_directory(iri)});
    captured
}

/// Writes the workspace for `state` into `dir`. That means each file in its `tree`, plus a sources
/// file made from its `roots`, `bindings`, `root_bindings`, `overrides`, `provider_set` and
/// `root_provider_sets`.
///
/// Each stored object is written at its [`object_directory`], and each Git binding with a stored
/// object becomes a captured path binding to it (see [`without_git`]).
pub fn write_workspace(state: &serde_json::Value, dir: &Path) {
    let write_files = |base: &Path, files: &serde_json::Value| {
        for (path, file) in files.as_object().unwrap() {
            let full = base.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, file_bytes(file)).unwrap();
        }
    };
    write_files(dir, &state["tree"]);
    let objects = state
        .get("objects")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    for (iri, files) in objects.as_object().unwrap() {
        write_files(&dir.join(object_directory(iri)), files);
    }
    let or_empty = |name: &str| {
        state
            .get(name)
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]))
    };
    let rewritten = |name: &str| {
        let bindings = or_empty(name);
        let bindings = bindings.as_array().unwrap().iter();
        serde_json::Value::from(
            bindings
                .map(|b| without_git(b, &objects))
                .collect::<Vec<_>>(),
        )
    };
    let sources = serde_json::json!({
        "format": "project-sources-v1",
        "roots": state["roots"],
        "bindings": rewritten("bindings"),
        "rootBindings": rewritten("root_bindings"),
        "overrides": state["overrides"],
        "providerSet": state["provider_set"],
        "rootProviderSets": or_empty("root_provider_sets"),
    });
    fs::write(dir.join(".project-sources.json"), pretty(&sources)).unwrap();
}

// ---- format vectors
//
// The sources and lock vectors share one case format: a valid document with patch operations, and
// every expected error as a code and a pointer.

/// The value a patch path's step leads to: an object member by name, or an array item by index.
fn step<'a>(value: &'a mut Value, step: &Value) -> &'a mut Value {
    match step {
        Value::String(key) => &mut value[key.as_str()],
        Value::Number(index) => &mut value[usize::try_from(index.as_u64().unwrap()).unwrap()],
        other => panic!("a patch step is a name or an index, not {other}"),
    }
}

/// `document` with the patch operations of a format vector applied: `set`, `remove`, `rename`
/// and `append`, each at a `path` of names and indexes.
pub fn apply_patch(mut document: Value, operations: &[Value]) -> Value {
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

/// The errors of an invalid document, as `(code, pointer)` pairs in its order.
pub fn errors<T: Debug>(result: Result<T, InvalidDocument>) -> Vec<(String, String)> {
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
pub fn sorted(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(code, pointer)| ((*code).to_owned(), (*pointer).to_owned()))
        .collect();
    pairs.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    pairs
}

/// The I/O error of reading `path`, which must be what `result` failed with.
pub fn io_error<T: Debug>(result: Result<T, ReadFormatFileError>, path: &Path) -> io::Error {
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
pub fn file_errors<T: Debug>(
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
