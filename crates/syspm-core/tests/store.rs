//! Tests the object store: capturing a package's included tree into `<store>/sha256/<hex>/`, and
//! verifying a stored object. Each test works in temporary directories.
//!
//! A lost rename race can't be set up from outside the module, so it isn't tested here.

use std::fs;
use std::path::{Path, PathBuf};
use syspm_core::{
    ContentDigest, JsonLimits, ObjectState, StoreError, capture, read_included_tree, verify_object,
};
use tempfile::TempDir;

/// Writes `contents` at `relative` below `root`, creating its directories.
fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A package with a manifest, two model files in a subdirectory, and a `.git` directory that
/// selection excludes.
fn package() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".project.json",
        r#"{"name": "Units", "version": "1.0.0"}"#,
    );
    write(dir.path(), "model/Units.sysml", "package Units;\n");
    write(dir.path(), "model/sub/Extra.sysml", "package Extra;\n");
    write(dir.path(), ".git/HEAD", "ref: refs/heads/main\n");
    dir
}

/// The digest of the included tree at `dir`.
fn digest_of(dir: &Path) -> ContentDigest {
    read_included_tree(dir, JsonLimits::default())
        .unwrap()
        .digest
}

/// The digest `digest` with another SHA-256.
fn with_sha256(digest: &ContentDigest, sha256: &str) -> ContentDigest {
    ContentDigest {
        sha256: sha256.to_owned(),
        ..digest.clone()
    }
}

/// A well-formed SHA-256 that no test tree has.
const OTHER_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn objects(store: &Path) -> PathBuf {
    store.join("sha256")
}

fn object(store: &Path, digest: &ContentDigest) -> PathBuf {
    objects(store).join(&digest.sha256)
}

/// The names in `<store>/sha256/`, sorted. An empty list if the directory doesn't exist.
fn entries(store: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(objects(store)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Every file below `root`, as sorted relative paths with `/` between names.
fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                let names: Vec<&str> = relative
                    .components()
                    .map(|c| c.as_os_str().to_str().unwrap())
                    .collect();
                found.push(names.join("/"));
            }
        }
    }
    found.sort();
    found
}

// ---- Capture

#[test]
fn a_captured_object_holds_the_members_and_verifies() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());

    let wrote = capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();

    assert!(wrote, "a new object is written");
    let object = object(store.path(), &digest);
    assert_eq!(
        files(&object),
        [
            ".project.json",
            "model/Units.sysml",
            "model/sub/Extra.sysml"
        ],
        "the members are copied and `.git` isn't"
    );
    assert_eq!(
        fs::read_to_string(object.join("model/Units.sysml")).unwrap(),
        "package Units;\n"
    );
    assert_eq!(digest_of(&object), digest);
    assert_eq!(
        verify_object(store.path(), &digest, JsonLimits::default()).unwrap(),
        ObjectState::Verified
    );
}

#[test]
fn capture_creates_the_store_directory() {
    let source = package();
    let parent = tempfile::tempdir().unwrap();
    let store = parent.path().join("store");
    let digest = digest_of(source.path());

    capture(&store, source.path(), &digest, JsonLimits::default()).unwrap();

    assert_eq!(entries(&store), [digest.sha256.as_str()]);
}

#[test]
fn no_staging_entry_is_left_after_a_capture() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());

    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();

    assert_eq!(entries(store.path()), [digest.sha256.as_str()]);
}

#[test]
fn capturing_a_verified_object_again_writes_nothing() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();
    let member = object(store.path(), &digest).join("model/Units.sysml");
    let before = fs::metadata(&member).unwrap();

    let wrote = capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();

    assert!(!wrote, "a stored object isn't written again");
    let after = fs::metadata(&member).unwrap();
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(after.ino(), before.ino(), "the member was replaced");
    }
    assert_eq!(entries(store.path()), [digest.sha256.as_str()]);
}

#[test]
fn a_source_with_another_digest_is_refused_before_anything_is_copied() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let real = digest_of(source.path());
    let recorded = with_sha256(&real, OTHER_SHA256);

    let error = capture(
        store.path(),
        source.path(),
        &recorded,
        JsonLimits::default(),
    )
    .unwrap_err();

    assert_eq!(error.code(), Some("object-content-changed"));
    match error {
        StoreError::ContentChanged {
            path,
            expected,
            found,
        } => {
            assert_eq!(path, source.path());
            assert_eq!(*expected, recorded);
            assert_eq!(*found, real);
        }
        other => panic!("expected ContentChanged, got {other:?}"),
    }
    assert!(
        entries(store.path()).is_empty(),
        "no object or staging entry is left"
    );
}

#[cfg(unix)]
#[test]
fn a_source_with_a_tree_error_is_refused() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    std::os::unix::fs::symlink("Units.sysml", source.path().join("model/Link.sysml")).unwrap();

    let error = capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();

    assert_eq!(error.code(), Some("object-content-changed"));
    match error {
        StoreError::InvalidTree { path, errors } => {
            assert_eq!(path, source.path());
            let codes: Vec<&str> = errors.iter().map(|e| e.code()).collect();
            assert_eq!(codes, ["symbolic-link"]);
        }
        other => panic!("expected InvalidTree, got {other:?}"),
    }
    assert!(entries(store.path()).is_empty());
}

#[test]
fn an_existing_object_with_changed_content_is_refused_and_left_as_it_is() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();
    let object = object(store.path(), &digest);
    fs::write(object.join("model/Units.sysml"), "package Changed;\n").unwrap();
    let changed = digest_of(&object);

    let error = capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();

    assert_eq!(error.code(), Some("object-content-changed"));
    match error {
        StoreError::ContentChanged {
            path,
            expected,
            found,
        } => {
            assert_eq!(path, object);
            assert_eq!(*expected, digest);
            assert_eq!(*found, changed);
        }
        other => panic!("expected ContentChanged, got {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(object.join("model/Units.sysml")).unwrap(),
        "package Changed;\n",
        "nothing is rewritten (modes.md section 7)"
    );
    assert_eq!(entries(store.path()), [digest.sha256.as_str()]);
}

#[cfg(unix)]
#[test]
fn an_existing_object_with_a_tree_error_is_refused_and_left_as_it_is() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();
    let object = object(store.path(), &digest);
    let link = object.join("model/Link.sysml");
    std::os::unix::fs::symlink("Units.sysml", &link).unwrap();

    let error = capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();

    assert_eq!(error.code(), Some("object-content-changed"));
    match error {
        StoreError::InvalidTree { path, errors } => {
            assert_eq!(path, object);
            let codes: Vec<&str> = errors.iter().map(|e| e.code()).collect();
            assert_eq!(codes, ["symbolic-link"]);
        }
        other => panic!("expected InvalidTree, got {other:?}"),
    }
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
}

#[test]
fn an_object_missing_from_a_store_with_other_objects_is_captured() {
    let first = package();
    let second = package();
    write(second.path(), "model/Units.sysml", "package Other;\n");
    let store = tempfile::tempdir().unwrap();
    let first_digest = digest_of(first.path());
    let second_digest = digest_of(second.path());
    capture(
        store.path(),
        first.path(),
        &first_digest,
        JsonLimits::default(),
    )
    .unwrap();

    capture(
        store.path(),
        second.path(),
        &second_digest,
        JsonLimits::default(),
    )
    .unwrap();

    let mut expected = vec![first_digest.sha256.clone(), second_digest.sha256.clone()];
    expected.sort();
    assert_eq!(entries(store.path()), expected);
}

/// Canonical paths are NFC (included-tree.md), so a file named in NFD on disk is stored under
/// its NFC name. Linux keeps the bytes of a name as given, so the NFD name stays NFD there.
#[cfg(target_os = "linux")]
#[test]
fn a_member_named_in_nfd_is_stored_at_its_nfc_path() {
    let source = package();
    let nfd = "model/Cafe\u{0301}.sysml";
    let nfc = "model/Caf\u{00e9}.sysml";
    write(source.path(), nfd, "package Cafe;\n");
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());

    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();

    let stored = files(&object(store.path(), &digest));
    assert!(stored.contains(&nfc.to_owned()), "stored: {stored:?}");
    assert!(!stored.contains(&nfd.to_owned()), "stored: {stored:?}");
}

/// The process's umask, from /proc. Modes are given "before the umask" (safety.md section 5).
#[cfg(target_os = "linux")]
fn umask() -> u32 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("Umask:"))
        .expect("no Umask line in /proc/self/status");
    u32::from_str_radix(line.trim(), 8).unwrap()
}

/// Every file is `0644` before the umask, whatever the source's mode, and the object directory
/// is `0755`, so the store isn't readable only by its owner.
#[cfg(target_os = "linux")]
#[test]
fn files_are_0644_and_the_object_directory_is_0755() {
    use std::os::unix::fs::PermissionsExt;
    let source = package();
    let script = source.path().join("model/Units.sysml");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());

    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();

    let object = object(store.path(), &digest);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    for file in files(&object) {
        assert_eq!(mode(&object.join(&file)), 0o644 & !umask(), "{file}");
    }
    assert_eq!(mode(&object), 0o755 & !umask());
}

// ---- Digests that can't name an object

#[test]
fn a_digest_that_is_not_lowercase_hex_is_refused_before_anything_is_created() {
    let source = package();
    let parent = tempfile::tempdir().unwrap();
    let store = parent.path().join("store");
    let real = digest_of(source.path());

    for sha256 in [
        "../escape",
        "",
        &real.sha256.to_uppercase(),
        &real.sha256[1..],
    ] {
        let digest = with_sha256(&real, sha256);
        let error = capture(&store, source.path(), &digest, JsonLimits::default()).unwrap_err();
        assert!(
            matches!(&error, StoreError::InvalidDigest { sha256: s } if s == sha256),
            "{sha256:?}: {error:?}"
        );
        assert_eq!(error.code(), None);
        let error = verify_object(&store, &digest, JsonLimits::default()).unwrap_err();
        assert!(
            matches!(&error, StoreError::InvalidDigest { sha256: s } if s == sha256),
            "{sha256:?}: {error:?}"
        );
    }
    assert!(!store.exists(), "nothing was created");
    assert!(!parent.path().join("escape").exists());
}

// ---- Links

#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::symlink;

    fn assert_link_refused(error: StoreError, link: &Path) {
        assert_eq!(error.code(), Some("managed-path-is-link"));
        match error {
            StoreError::ManagedPathIsLink { path } => assert_eq!(path, link),
            other => panic!("expected ManagedPathIsLink, got {other:?}"),
        }
    }

    #[test]
    fn an_objects_directory_that_is_a_link_is_refused() {
        let source = package();
        let store = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        symlink(elsewhere.path(), objects(store.path())).unwrap();
        let digest = digest_of(source.path());

        let error =
            capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();
        assert_link_refused(error, &objects(store.path()));
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);

        let error = verify_object(store.path(), &digest, JsonLimits::default()).unwrap_err();
        assert_link_refused(error, &objects(store.path()));
    }

    #[test]
    fn a_dangling_objects_link_is_refused_and_its_target_is_not_created() {
        let source = package();
        let store = tempfile::tempdir().unwrap();
        let target = store.path().join("chosen-by-the-link");
        symlink(&target, objects(store.path())).unwrap();
        let digest = digest_of(source.path());

        let error =
            capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();

        assert_link_refused(error, &objects(store.path()));
        assert!(!target.exists());
    }

    #[test]
    fn an_object_that_is_a_link_is_refused_even_to_good_content() {
        let source = package();
        let store = tempfile::tempdir().unwrap();
        let digest = digest_of(source.path());
        fs::create_dir(objects(store.path())).unwrap();
        symlink(source.path(), object(store.path(), &digest)).unwrap();

        let error =
            capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();
        assert_link_refused(error, &object(store.path(), &digest));

        let error = verify_object(store.path(), &digest, JsonLimits::default()).unwrap_err();
        assert_link_refused(error, &object(store.path(), &digest));
    }

    #[test]
    fn a_dangling_object_link_is_refused_and_its_target_is_not_created() {
        let source = package();
        let store = tempfile::tempdir().unwrap();
        let digest = digest_of(source.path());
        let target = store.path().join("chosen-by-the-link");
        fs::create_dir(objects(store.path())).unwrap();
        symlink(&target, object(store.path(), &digest)).unwrap();

        let error =
            capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap_err();

        assert_link_refused(error, &object(store.path(), &digest));
        assert!(!target.exists());
    }

    /// The store directory itself isn't checked: on macOS every temporary directory is
    /// under the link `/var`.
    #[test]
    fn a_store_directory_reached_through_a_link_is_used() {
        let source = package();
        let real = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let store = parent.path().join("store");
        symlink(real.path(), &store).unwrap();
        let digest = digest_of(source.path());

        capture(&store, source.path(), &digest, JsonLimits::default()).unwrap();

        assert_eq!(entries(real.path()), [digest.sha256.as_str()]);
    }
}

// ---- Verification

#[test]
fn an_object_in_a_store_with_no_objects_directory_is_missing() {
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(package().path());

    assert_eq!(
        verify_object(store.path(), &digest, JsonLimits::default()).unwrap(),
        ObjectState::Missing
    );
    assert!(!objects(store.path()).exists(), "verifying writes nothing");
}

#[test]
fn an_object_absent_from_the_objects_directory_is_missing() {
    let store = tempfile::tempdir().unwrap();
    fs::create_dir(objects(store.path())).unwrap();
    let digest = digest_of(package().path());

    assert_eq!(
        verify_object(store.path(), &digest, JsonLimits::default()).unwrap(),
        ObjectState::Missing
    );
}

#[test]
fn an_object_whose_content_changed_reports_the_digest_found() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();
    let object = object(store.path(), &digest);
    write(&object, "model/New.sysml", "package New;\n");

    assert_eq!(
        verify_object(store.path(), &digest, JsonLimits::default()).unwrap(),
        ObjectState::ContentChanged {
            found: digest_of(&object)
        }
    );
}

#[test]
fn an_object_with_a_member_removed_has_changed() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();
    let object = object(store.path(), &digest);
    fs::remove_file(object.join("model/sub/Extra.sysml")).unwrap();

    let state = verify_object(store.path(), &digest, JsonLimits::default()).unwrap();

    assert!(
        matches!(state, ObjectState::ContentChanged { .. }),
        "{state:?}"
    );
}

#[cfg(unix)]
#[test]
fn an_object_with_a_tree_error_is_invalid() {
    let source = package();
    let store = tempfile::tempdir().unwrap();
    let digest = digest_of(source.path());
    capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap();
    std::os::unix::fs::symlink(
        "Units.sysml",
        object(store.path(), &digest).join("model/Link.sysml"),
    )
    .unwrap();

    match verify_object(store.path(), &digest, JsonLimits::default()).unwrap() {
        ObjectState::Invalid(errors) => {
            let codes: Vec<&str> = errors.iter().map(|e| e.code()).collect();
            assert_eq!(codes, ["symbolic-link"]);
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}
