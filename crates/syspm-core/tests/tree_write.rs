//! Tests writing a tree to disk (safety.md section 5). They copy a stored object into a staging
//! directory with `copy_object`, and run the `materialize` cases of the safety `links` vectors.
//!
//! The tampering tests replace a stored object with a tree that breaks the included-tree rules,
//! sometimes with links that point outside. Copying it must fail, write nothing and leave every
//! file outside as it was. The trees come from the `entries` and `paths` vectors. Names that
//! differ only in case or normalization, or that aren't UTF-8, run only on Linux, because other
//! file systems may refuse them. Paths with `..` or empty segments are left out, because a
//! directory can't hold them.

mod common;

use common::fixture;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use syspm_core::{
    ContentDigest, JsonLimits, ObjectState, StoreError, capture, copy_object, read_included_tree,
    verify_object,
};
use tempfile::TempDir;

/// Writes `contents` at `relative` below `root`, creating its directories.
fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A package source with a manifest and two model files, one in a subdirectory.
fn package() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        ".project.json",
        "{\"name\": \"p\", \"version\": \"1.0.0\"}\n",
    );
    write(dir.path(), "model/A.sysml", "package A;\n");
    write(dir.path(), "model/sub/B.sysml", "package B;\n");
    dir
}

/// Returns the digest of the included tree at `dir`.
fn digest_of(dir: &Path) -> ContentDigest {
    read_included_tree(dir, JsonLimits::default())
        .unwrap()
        .digest
}

/// Captures `source` into a new store, and returns the store and the digest.
fn stored(source: &Path) -> (TempDir, ContentDigest) {
    let store = TempDir::new().unwrap();
    let digest = digest_of(source);
    assert!(capture(store.path(), source, &digest, JsonLimits::default()).unwrap());
    (store, digest)
}

/// Returns the directory of the object for `digest`.
fn object(store: &Path, digest: &ContentDigest) -> PathBuf {
    store.join("sha256").join(&digest.sha256)
}

/// Maps the relative path of every entry below `root` to a file's bytes, `dir` for a directory,
/// or `link -> target`. Links are never followed. The map is empty if `root` doesn't exist.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    if fs::symlink_metadata(root).is_err() {
        return found;
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let contents = if metadata.is_symlink() {
                format!("link -> {}", fs::read_link(&path).unwrap().display()).into_bytes()
            } else if metadata.is_dir() {
                pending.push(path.clone());
                b"dir".to_vec()
            } else {
                fs::read(&path).unwrap()
            };
            found.insert(path.strip_prefix(root).unwrap().to_path_buf(), contents);
        }
    }
    found
}

/// Returns the `links` cases of the safety vectors whose operation is `materialize`.
fn materialize_cases() -> Vec<Value> {
    let text = fs::read_to_string(fixture("safety/cases.json")).unwrap();
    let vectors: Value = serde_json::from_str(&text).unwrap();
    vectors["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["op"] == "materialize")
        .cloned()
        .collect()
}

// ---- copying a stored object

#[test]
fn a_verified_object_is_copied_with_its_digest() {
    let source = package();
    let (store, digest) = stored(source.path());
    let workspace = TempDir::new().unwrap();
    let destination = workspace.path().join("copy");

    copy_object(store.path(), &digest, &destination, JsonLimits::default()).unwrap();
    assert_eq!(digest_of(&destination), digest);
    assert_eq!(
        fs::read_to_string(destination.join("model/sub/B.sysml")).unwrap(),
        "package B;\n"
    );
}

#[test]
fn an_existing_empty_destination_is_used() {
    let source = package();
    let (store, digest) = stored(source.path());
    let workspace = TempDir::new().unwrap();
    let destination = workspace.path().join("copy");
    fs::create_dir(&destination).unwrap();

    copy_object(store.path(), &digest, &destination, JsonLimits::default()).unwrap();
    assert_eq!(digest_of(&destination), digest);
}

#[test]
fn a_missing_object_is_object_missing_and_writes_nothing() {
    let source = package();
    let store = TempDir::new().unwrap();
    let digest = digest_of(source.path());
    let workspace = TempDir::new().unwrap();
    let destination = workspace.path().join("copy");

    let error =
        copy_object(store.path(), &digest, &destination, JsonLimits::default()).unwrap_err();
    assert_eq!(error.code(), Some("object-missing"), "{error:?}");
    assert!(
        fs::symlink_metadata(&destination).is_err(),
        "destination written"
    );
}

#[test]
fn a_changed_object_is_refused_and_writes_nothing() {
    let source = package();
    let (store, digest) = stored(source.path());
    fs::write(
        object(store.path(), &digest).join("model/A.sysml"),
        "package Changed;\n",
    )
    .unwrap();
    let workspace = TempDir::new().unwrap();
    let destination = workspace.path().join("copy");

    let error =
        copy_object(store.path(), &digest, &destination, JsonLimits::default()).unwrap_err();
    assert!(
        matches!(error, StoreError::ContentChanged { .. }),
        "{error:?}"
    );
    assert_eq!(error.code(), Some("object-content-changed"));
    assert!(
        fs::symlink_metadata(&destination).is_err(),
        "destination written"
    );
}

// ---- the safety `links` vectors

#[test]
fn the_links_group_has_three_materialize_cases() {
    let names: Vec<String> = materialize_cases()
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "materialize-no-exec",
            "materialize-into-link",
            "materialize-not-empty"
        ]
    );
}

/// Creates the source a `materialize` case gives in `files`, and returns it with the paths of
/// its executable files.
#[cfg(unix)]
fn case_source(case: &Value) -> (TempDir, Vec<String>) {
    use std::os::unix::fs::PermissionsExt;

    let source = TempDir::new().unwrap();
    let mut executable = Vec::new();
    for (path, file) in case["files"].as_object().unwrap() {
        write(source.path(), path, file["text"].as_str().unwrap());
        if file["executable"] == true {
            fs::set_permissions(source.path().join(path), fs::Permissions::from_mode(0o755))
                .unwrap();
            executable.push(path.clone());
        }
    }
    (source, executable)
}

/// Creates the workspace of a `materialize` case from its `tree` and `links`, and a second
/// directory with its `outside` files. Each link points to `outside:<path>`. This also creates
/// the parent of the staging path, which a caller of `copy_object` must do.
#[cfg(unix)]
fn case_workspace(case: &Value) -> (TempDir, TempDir) {
    use std::os::unix::fs::symlink;

    let name = case["name"].as_str().unwrap();
    let workspace = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    for (path, text) in case["tree"].as_object().unwrap() {
        write(workspace.path(), path, text.as_str().unwrap());
    }
    for (path, text) in case["outside"].as_object().into_iter().flatten() {
        write(outside.path(), path, text.as_str().unwrap());
    }
    let staging = workspace.path().join(case["path"].as_str().unwrap());
    fs::create_dir_all(staging.parent().unwrap()).unwrap();
    for (link, target) in case["links"].as_object().into_iter().flatten() {
        let target = match target.as_str().unwrap().split_once(':') {
            Some(("outside", rest)) => outside.path().join(rest),
            _ => panic!("{name}: unknown link target {target}"),
        };
        symlink(target, workspace.path().join(link)).unwrap();
    }
    (workspace, outside)
}

#[cfg(unix)]
#[test]
fn meets_the_materialize_cases_of_the_safety_links_group() {
    use std::os::unix::fs::PermissionsExt;

    for case in materialize_cases() {
        let name = case["name"].as_str().unwrap();
        let (source, executable) = case_source(&case);
        let (store, digest) = stored(source.path());
        // Modes aren't part of identity, so the object still verifies with the bit set. The copy
        // must drop it whatever the stored file says.
        for path in &executable {
            fs::set_permissions(
                object(store.path(), &digest).join(path),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let (workspace, outside) = case_workspace(&case);
        let staging = workspace.path().join(case["path"].as_str().unwrap());
        let before = snapshot(workspace.path());
        let before_outside = snapshot(outside.path());

        let result = copy_object(store.path(), &digest, &staging, JsonLimits::default());
        assert_eq!(
            snapshot(outside.path()),
            before_outside,
            "{name}: outside changed"
        );
        match case["expected"].as_str().unwrap() {
            "ok" => {
                result.unwrap_or_else(|error| panic!("{name}: {error:?}"));
                assert_eq!(digest_of(&staging), digest, "{name}");
                for path in snapshot(&staging).keys() {
                    let mode = fs::metadata(staging.join(path))
                        .unwrap()
                        .permissions()
                        .mode();
                    if fs::metadata(staging.join(path)).unwrap().is_file() {
                        // 0644 before the umask: no execute bit, nothing beyond 0644.
                        assert_eq!(mode & 0o7133, 0, "{name}: {} is {mode:o}", path.display());
                    }
                }
            }
            code => {
                let error = result.expect_err(name);
                assert_eq!(error.code(), Some(code), "{name}: {error:?}");
                if let StoreError::ManagedPathIsLink { path } = &error {
                    assert_eq!(*path, staging, "{name}");
                }
                assert_eq!(
                    snapshot(workspace.path()),
                    before,
                    "{name}: workspace changed"
                );
            }
        }
    }
}

// ---- tampered objects

/// A directory outside every store and destination. It holds one file, which links in tampered
/// objects point to.
#[cfg(unix)]
struct Sentinel {
    dir: TempDir,
}

#[cfg(unix)]
impl Sentinel {
    const TEXT: &str = "sentinel: must never change\n";

    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        write(dir.path(), "victim.txt", Self::TEXT);
        Self { dir }
    }

    fn victim(&self) -> PathBuf {
        self.dir.path().join("victim.txt")
    }

    /// The target of a dangling link. Nothing may ever be created there.
    fn absent(&self) -> PathBuf {
        self.dir.path().join("created-by-a-write.txt")
    }

    fn assert_untouched(&self, name: &str) {
        let mut expected = BTreeMap::new();
        expected.insert(PathBuf::from("victim.txt"), Self::TEXT.as_bytes().to_vec());
        assert_eq!(
            snapshot(self.dir.path()),
            expected,
            "{name}: outside changed"
        );
    }
}

/// Replaces the stored object for `digest` with a directory that `build` fills.
#[cfg(unix)]
fn tamper(store: &Path, digest: &ContentDigest, build: impl FnOnce(&Path)) {
    let object = object(store, digest);
    fs::remove_dir_all(&object).unwrap();
    fs::create_dir(&object).unwrap();
    build(&object);
}

/// Builds the entries of an `entries` case below `dir`, except devices, which need root.
#[cfg(unix)]
fn build_entries(dir: &Path, case: &Value) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::process::Command;

    for entry in case["entries"].as_array().unwrap() {
        let path = dir.join(entry["path"].as_str().unwrap());
        match entry["type"].as_str().unwrap() {
            "file" => {
                fs::write(&path, entry["text"].as_str().unwrap()).unwrap();
                let mode = u32::from_str_radix(entry["mode"].as_str().unwrap(), 8).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            }
            "directory" => fs::create_dir_all(&path).unwrap(),
            "symlink" => symlink(entry["target"].as_str().unwrap(), &path).unwrap(),
            "fifo" => {
                let status = Command::new("mkfifo").arg(&path).status().unwrap();
                assert!(status.success(), "mkfifo {}", path.display());
            }
            // The listener is dropped at once, but the socket file stays.
            "socket" => drop(UnixListener::bind(&path).unwrap()),
            "char-device" | "block-device" => {}
            other => panic!("unknown entry type {other}"),
        }
    }
}

/// Returns the case `name` from the included-tree vector group `group`.
#[cfg(unix)]
fn vector_case(group: &str, name: &str) -> Value {
    let path = fixture(&format!("included-tree/{group}/cases.json"));
    let vectors: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no {group} case {name}"))
        .clone()
}

/// Checks that the tampered object for `digest` breaks `rule`, and that copying it is refused,
/// writes nothing and leaves the sentinel as it was.
#[cfg(unix)]
fn assert_refused(
    name: &str,
    rule: &str,
    store: &Path,
    digest: &ContentDigest,
    sentinel: &Sentinel,
) {
    // Make sure the copy isn't refused for some other reason.
    match verify_object(store, digest, JsonLimits::default()).unwrap() {
        ObjectState::Invalid(errors) => assert!(
            errors.iter().any(|error| error.code() == rule),
            "{name}: no {rule} among {errors:?}"
        ),
        other => panic!("{name}: object is {other:?}, not invalid"),
    }
    let workspace = TempDir::new().unwrap();
    let destination = workspace.path().join("copy");

    let error = copy_object(store, digest, &destination, JsonLimits::default()).unwrap_err();
    assert_eq!(error.code(), Some("object-content-changed"), "{name}");
    assert!(
        fs::symlink_metadata(&destination).is_err(),
        "{name}: destination written"
    );
    assert!(
        snapshot(workspace.path()).is_empty(),
        "{name}: workspace written"
    );
    sentinel.assert_untouched(name);
}

#[cfg(unix)]
#[test]
fn an_object_with_links_is_never_copied_or_followed() {
    use std::os::unix::fs::symlink;

    let sentinel = Sentinel::new();
    let source = package();
    let (store, digest) = stored(source.path());
    let case = vector_case("entries", "directory-symbolic-links");
    tamper(store.path(), &digest, |dir| {
        build_entries(dir, &case);
        // Links that would reach outside if anything followed them.
        symlink(sentinel.victim(), dir.join("victim.sysml")).unwrap();
        symlink(sentinel.dir.path(), dir.join("outside")).unwrap();
        symlink(sentinel.absent(), dir.join("dangling.sysml")).unwrap();
    });
    assert_refused(
        "directory-symbolic-links",
        "symbolic-link",
        store.path(),
        &digest,
        &sentinel,
    );
}

#[cfg(unix)]
#[test]
fn an_object_with_special_entries_is_never_copied() {
    let sentinel = Sentinel::new();
    let source = package();
    let (store, digest) = stored(source.path());
    let case = vector_case("entries", "directory-special-entries");
    tamper(store.path(), &digest, |dir| build_entries(dir, &case));
    assert_refused(
        "directory-special-entries",
        "unsupported-entry",
        store.path(),
        &digest,
        &sentinel,
    );
}

/// Returns the member paths of a `paths` case that a Linux directory can hold, which leaves out
/// those with an empty, `.` or `..` segment. A `{"hex": ..}` path gives raw bytes.
#[cfg(target_os = "linux")]
fn creatable_paths(case: &Value) -> Vec<Vec<u8>> {
    case["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| match path.as_str() {
            Some(text) => text.as_bytes().to_vec(),
            None => common::document_bytes(path),
        })
        .filter(|bytes| {
            bytes
                .split(|byte| *byte == b'/')
                .all(|segment| !matches!(segment, b"" | b"." | b".."))
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn an_object_with_path_errors_is_never_copied() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    for (name, rule) in [
        ("case-collision-files", "case-collision"),
        ("case-collision-directories", "case-collision"),
        ("nfd-and-nfc-in-one-tree", "normalization-collision"),
        ("invalid-utf8", "invalid-utf8"),
        ("syntax-errors", "backslash"),
    ] {
        let sentinel = Sentinel::new();
        let source = package();
        let (store, digest) = stored(source.path());
        let paths = creatable_paths(&vector_case("paths", name));
        assert!(!paths.is_empty(), "{name}: nothing to create");
        tamper(store.path(), &digest, |dir| {
            fs::write(
                dir.join(".project.json"),
                "{\"name\": \"p\", \"version\": \"1.0.0\"}\n",
            )
            .unwrap();
            for path in &paths {
                let path = dir.join(OsStr::from_bytes(path));
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "package P;\n").unwrap();
            }
        });
        assert_refused(name, rule, store.path(), &digest, &sentinel);
    }
}
