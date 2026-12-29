//! Tests the operations beyond the mode vectors (tests/modes.rs). This covers a manifest whose
//! properties look like commands, a root that isn't listed, a sources file that can't be read, an
//! origin change in the preview, an update target no binding names, a source with tree errors,
//! and the codes of the errors an operation wraps.
//!
//! Each test starts from the base state of the freshness vectors, written with its Git binding
//! swapped for a captured copy, so every origin is a path.

mod common;

use common::{freshness_base, write_workspace};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use syspm_core::{
    LockFileError, Mode, OperationError, Report, ResolveLimits, RunOptions, check_lock,
    resolve_lock, update_lock, use_lock,
};
use tempfile::TempDir;

const UNITS: &str = "https://example.invalid/syspm-experiment/units-library.kpar";
const GAUGE: &str = "https://example.invalid/syspm-experiment/gauge-library.kpar";
const LOCK_FILE: &str = ".project-lock.json";
const SOURCES_FILE: &str = ".project-sources.json";

/// A workspace and a store.
struct Setup {
    workspace: TempDir,
    store: TempDir,
}

impl Setup {
    /// Writes `state` into a new workspace, with an empty store beside it.
    fn new(state: &Value) -> Self {
        let workspace = TempDir::new().unwrap();
        write_workspace(state, workspace.path());
        Self {
            workspace,
            store: TempDir::new().unwrap(),
        }
    }

    /// Options for every root in the default mode.
    fn options(&self) -> RunOptions<'_> {
        self.options_for(None)
    }

    /// Options for `roots` in the default mode.
    fn options_for<'a>(&'a self, roots: Option<&'a [String]>) -> RunOptions<'a> {
        RunOptions {
            workspace: self.workspace.path(),
            store: self.store.path(),
            mode: Mode::default(),
            roots,
            limits: ResolveLimits::default(),
        }
    }

    /// A path in the workspace.
    fn path(&self, path: &str) -> std::path::PathBuf {
        self.workspace.path().join(path)
    }

    /// The lock file's bytes, if there is one.
    fn lock_bytes(&self) -> Option<Vec<u8>> {
        fs::read(self.path(LOCK_FILE)).ok()
    }

    /// Resolves every root and writes the lock. Panics if that fails.
    fn resolved(self) -> Self {
        resolve_lock(&self.options()).unwrap();
        self
    }
}

/// The four operations, each run with `options`, by name. Update has no targets.
fn every_operation(options: &RunOptions) -> Vec<(&'static str, Result<Report, OperationError>)> {
    vec![
        ("resolve", resolve_lock(options)),
        ("use", use_lock(options)),
        ("check", check_lock(options)),
        ("update", update_lock(options, None)),
    ]
}

/// The code of a failed run. Panics if the run succeeded.
fn code(result: &Result<Report, OperationError>) -> Option<&'static str> {
    match result {
        Ok(report) => panic!("expected an error, got {report:?}"),
        Err(error) => error.code(),
    }
}

/// The digest value the lock at `setup` records for `iri` in root `.`.
fn recorded_digest(setup: &Setup, iri: &str) -> String {
    let lock: Value = serde_json::from_slice(&setup.lock_bytes().unwrap()).unwrap();
    lock["closures"]["."]["packages"][iri]["digest"]["value"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The directory of the stored object for `digest`.
fn object(setup: &Setup, digest: &str) -> std::path::PathBuf {
    setup.store.path().join("sha256").join(digest)
}

/// Copies every file of the base `tree` under `from/` to `to/`.
fn copy_package(state: &mut Value, from: &str, to: &str) {
    let tree = state["tree"].as_object_mut().unwrap();
    let copies: Vec<(String, Value)> = tree
        .iter()
        .filter_map(|(path, file)| {
            let rest = path.strip_prefix(&format!("{from}/"))?;
            Some((format!("{to}/{rest}"), file.clone()))
        })
        .collect();
    tree.extend(copies);
}

// ---- a manifest whose properties look like commands

/// Adds properties that look like commands to the manifest `file`, each naming a command that
/// would create a file in `markers` if anything ran it.
fn with_commands(file: &Value, markers: &Path) -> Value {
    let command = |name: &str| format!("touch {}/{name}", markers.display());
    let mut file = file.clone();
    // `as_written` is the vector's own text, which `file_bytes` prefers to `json`.
    file.as_object_mut().unwrap().remove("as_written");
    let manifest = file["json"].as_object_mut().unwrap();
    manifest.insert(
        "scripts".to_owned(),
        json!({
            "preinstall": command("scripts-preinstall"),
            "install": command("scripts-install"),
            "postinstall": command("scripts-postinstall"),
            "prepare": command("scripts-prepare"),
        }),
    );
    manifest.insert(
        "hooks".to_owned(),
        json!({"post-checkout": command("hooks-post-checkout")}),
    );
    manifest.insert("install".to_owned(), json!(command("install")));
    manifest.insert("postinstall".to_owned(), json!(command("postinstall")));
    manifest.insert("bin".to_owned(), json!({"vehicle": "install.sh"}));
    file
}

#[test]
fn a_manifest_whose_properties_look_like_commands_runs_nothing() {
    let markers = TempDir::new().unwrap();
    let script = json!(format!(
        "#!/bin/sh\ntouch {}/install-sh\n",
        markers.path().display()
    ));
    let mut state = freshness_base();
    // The root, a live package, a captured package, and the Git package's stored content.
    for package in ["", "libs/component-library/", "vendor/units-library/"] {
        let manifest = format!("{package}.project.json");
        state["tree"][&manifest] = with_commands(&state["tree"][&manifest], markers.path());
        state["tree"][format!("{package}install.sh")] = script.clone();
    }
    let gauge = &mut state["objects"][GAUGE];
    gauge[".project.json"] = with_commands(&gauge[".project.json"], markers.path());
    gauge["install.sh"] = script.clone();

    let setup = Setup::new(&state);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [
            "install.sh",
            "libs/component-library/install.sh",
            "vendor/units-library/install.sh",
            "objects/gauge-library/install.sh",
        ] {
            fs::set_permissions(setup.path(path), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    for (operation, result) in every_operation(&setup.options()) {
        if let Err(error) = result {
            panic!("{operation} failed: {error}");
        }
    }
    assert_eq!(setup.lock_bytes().map(|_| ()), Some(()), "no lock written");
    let ran: Vec<_> = fs::read_dir(markers.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(ran.is_empty(), "something ran: {ran:?}");

    // The captured copies of the scripts can't be run either.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for iri in [UNITS, GAUGE] {
            let script = object(&setup, &recorded_digest(&setup, iri)).join("install.sh");
            let mode = fs::metadata(&script).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0, "{} is executable", script.display());
        }
    }
}

// ---- the selection and the sources file

#[test]
fn a_root_that_isnt_listed_is_a_usage_error_with_no_code() {
    let setup = Setup::new(&freshness_base()).resolved();
    let lock = setup.lock_bytes();
    let roots = [".".to_owned(), "apps/unlisted".to_owned()];
    for (operation, result) in every_operation(&setup.options_for(Some(&roots))) {
        match result {
            Err(error @ OperationError::RootNotListed { .. }) => {
                assert_eq!(error.code(), None, "{operation}");
                assert!(error.is_usage(), "{operation}");
                assert!(error.to_string().contains("apps/unlisted"), "{operation}");
            }
            other => panic!("{operation}: expected RootNotListed, got {other:?}"),
        }
    }
    assert_eq!(setup.lock_bytes(), lock, "the lock changed");
}

#[test]
fn a_sources_file_that_is_invalid_or_missing_stops_every_operation() {
    let setup = Setup::new(&freshness_base()).resolved();
    let lock = setup.lock_bytes();

    fs::write(setup.path(SOURCES_FILE), "{}\n").unwrap();
    for (operation, result) in every_operation(&setup.options()) {
        assert_eq!(code(&result), Some("invalid-sources"), "{operation}");
    }
    fs::remove_file(setup.path(SOURCES_FILE)).unwrap();
    for (operation, result) in every_operation(&setup.options()) {
        assert_eq!(code(&result), Some("unreadable-sources"), "{operation}");
    }
    assert_eq!(setup.lock_bytes(), lock, "the lock changed");
}

// ---- update's preview

#[test]
fn the_preview_names_an_origin_that_changed_alone() {
    let mut state = freshness_base();
    copy_package(&mut state, "vendor/units-library", "vendor/units-copy");
    let setup = Setup::new(&state).resolved();

    // Bind units-library to the copy, whose content and version are the same.
    let mut sources: Value =
        serde_json::from_slice(&fs::read(setup.path(SOURCES_FILE)).unwrap()).unwrap();
    for binding in sources["bindings"].as_array_mut().unwrap() {
        if binding["iri"] == UNITS {
            binding["origin"] = json!({"path": "vendor/units-copy"});
        }
    }
    fs::write(setup.path(SOURCES_FILE), sources.to_string()).unwrap();

    let report = update_lock(&setup.options(), Some(&[UNITS.to_owned()])).unwrap();
    let preview: Vec<_> = report
        .preview
        .iter()
        .map(|entry| {
            (
                entry.root.as_str(),
                entry.iri.as_str(),
                entry.changed.clone(),
            )
        })
        .collect();
    assert_eq!(preview, [(".", UNITS, vec!["origin"])]);
    assert!(report.lock_written);
    assert!(
        report.store_written.is_empty(),
        "{:?}",
        report.store_written
    );
}

#[test]
fn an_update_target_that_no_binding_names_changes_nothing() {
    // units-library's source has new bytes, which an update of it would take.
    let setup = Setup::new(&freshness_base()).resolved();
    fs::write(
        setup.path("vendor/units-library/model/UnitsLib.sysml"),
        "package UnitsLib { }\n",
    )
    .unwrap();
    let lock = setup.lock_bytes();
    let targets = ["https://example.invalid/syspm-experiment/nothing.kpar".to_owned()];

    let report = update_lock(&setup.options(), Some(&targets)).unwrap();
    assert!(!report.lock_written);
    assert!(report.preview.is_empty(), "{:?}", report.preview);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(setup.lock_bytes(), lock, "the lock changed");
}

// ---- obtaining and verifying

#[cfg(unix)]
#[test]
fn a_verified_object_whose_source_has_tree_errors_warns_source_changed() {
    // modes.md section 7: `source-invalid` no longer gives the recorded digest.
    let setup = Setup::new(&freshness_base()).resolved();
    fs::write(
        setup.path("vendor/units-library/model/Units\\Notes.sysml"),
        "package Notes;\n",
    )
    .unwrap();

    for report in [
        use_lock(&setup.options()).unwrap(),
        check_lock(&setup.options()).unwrap(),
    ] {
        let warnings: Vec<String> = report.warnings.iter().map(ToString::to_string).collect();
        assert_eq!(warnings, [format!("source-changed {UNITS}")]);
    }
}

#[test]
fn a_missing_object_whose_path_source_changed_is_object_missing() {
    let setup = Setup::new(&freshness_base()).resolved();
    fs::remove_dir_all(object(&setup, &recorded_digest(&setup, UNITS))).unwrap();
    fs::write(
        setup.path("vendor/units-library/model/UnitsLib.sysml"),
        "package UnitsLib { }\n",
    )
    .unwrap();
    let lock = setup.lock_bytes();

    let result = use_lock(&setup.options());
    assert!(
        matches!(&result, Err(OperationError::ObjectMissing { iri }) if iri == UNITS),
        "{result:?}"
    );
    assert_eq!(code(&result), Some("object-missing"));
    assert_eq!(setup.lock_bytes(), lock, "the lock changed");
}

// ---- the codes of wrapped errors

#[cfg(unix)]
#[test]
fn a_dangling_link_at_the_lock_path_is_refused() {
    // Every operation refuses the link when it reads the lock, before anything is written.
    let setup = Setup::new(&freshness_base());
    let target = setup.path("elsewhere.json");
    std::os::unix::fs::symlink(&target, setup.path(LOCK_FILE)).unwrap();

    for (operation, result) in every_operation(&setup.options()) {
        assert!(
            matches!(
                result,
                Err(OperationError::LockFile(
                    LockFileError::ManagedPathIsLink { .. }
                ))
            ),
            "{operation}: {result:?}"
        );
        assert_eq!(code(&result), Some("managed-path-is-link"), "{operation}");
    }
    assert!(!target.exists(), "something was written through the link");
}

#[cfg(unix)]
#[test]
fn a_store_reached_through_a_link_is_refused() {
    // When capturing, during resolve.
    let setup = Setup::new(&freshness_base());
    let elsewhere = TempDir::new().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), setup.store.path().join("sha256")).unwrap();
    let result = resolve_lock(&setup.options());
    assert!(
        matches!(result, Err(OperationError::Store(_))),
        "{result:?}"
    );
    assert_eq!(code(&result), Some("managed-path-is-link"));
    assert_eq!(setup.lock_bytes(), None, "a lock was written");

    // When verifying, during use and check.
    let setup = Setup::new(&freshness_base()).resolved();
    let objects = setup.store.path().join("sha256");
    let moved = elsewhere.path().join("objects");
    fs::rename(&objects, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &objects).unwrap();
    for result in [use_lock(&setup.options()), check_lock(&setup.options())] {
        assert!(
            matches!(result, Err(OperationError::Verify(_))),
            "{result:?}"
        );
        assert_eq!(code(&result), Some("managed-path-is-link"));
    }
}

#[cfg(unix)]
#[test]
fn a_captured_source_reached_through_a_link_is_refused_when_verifying() {
    let setup = Setup::new(&freshness_base()).resolved();
    let elsewhere = TempDir::new().unwrap();
    let moved = elsewhere.path().join("vendor");
    fs::rename(setup.path("vendor"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, setup.path("vendor")).unwrap();

    for result in [use_lock(&setup.options()), check_lock(&setup.options())] {
        assert!(
            matches!(result, Err(OperationError::Verify(_))),
            "{result:?}"
        );
        assert_eq!(code(&result), Some("path-through-link"));
    }
}
