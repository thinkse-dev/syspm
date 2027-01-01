//! The object store, which holds captured content by its digest.
//!
//! Each object is a directory, `<store>/sha256/<hex>/`, named by the SHA-256 of its
//! `included-tree-v1` digest. It holds the members of the captured tree at their canonical
//! paths. [`capture`] copies a package's included tree into the store, [`verify_object`] checks
//! a stored object against its digest, and [`copy_object`] copies a verified object out of the
//! store.
//!
//! An object is staged under a temporary name in `sha256/` and renamed into place only after the
//! copy is verified (safety.md section 9). An existing object is never replaced (modes.md
//! section 7). `sha256/` and each object are refused if they are symbolic links. The store
//! directory the caller passes isn't checked, since on macOS every temporary directory is under
//! the link `/var`.

use crate::included_tree::{IncludedTreeError, TreeError, read_included_tree};
use crate::shared_formats::{JsonLimits, check_sha256};
use crate::sources::ContentDigest;
use crate::tree_write::{TreeWriteError, write_tree};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// The prefix of a staging directory's name. The leading dot means it can never be taken for an
/// object, whose name is hexadecimal.
const STAGING_PREFIX: &str = ".staging-";

/// An error from [`capture`], [`verify_object`] or [`copy_object`].
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The digest's SHA-256 isn't 64 lowercase hexadecimal digits, so it can't name an object.
    /// It is refused before it becomes part of a path.
    #[error("digest {sha256} is not 64 lowercase hexadecimal digits")]
    InvalidDigest { sha256: String },
    /// `sha256/` or an object is a symbolic link, even a dangling one. Nothing is written
    /// through it (safety.md section 3).
    #[error("{} is a symbolic link", path.display())]
    ManagedPathIsLink { path: PathBuf },
    /// Content doesn't have the digest it should: an existing object that changed, or a source
    /// that no longer gives the recorded digest, either when it is read or while it is copied.
    /// `path` is the object or the source.
    #[error(
        "{} doesn't have digest {}: it has {}",
        path.display(),
        expected.sha256,
        found.sha256
    )]
    ContentChanged {
        path: PathBuf,
        expected: Box<ContentDigest>,
        found: Box<ContentDigest>,
    },
    /// Content breaks the included-tree rules, so it has no digest. `path` is the object or the
    /// source, as for [`StoreError::ContentChanged`].
    #[error("included tree at {} has errors", path.display())]
    InvalidTree {
        path: PathBuf,
        errors: Vec<TreeError>,
    },
    /// A file or directory couldn't be read or written.
    #[error("cannot read or write {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    /// The object to copy isn't in the store. `path` is where it would be.
    #[error("object {} is missing", path.display())]
    ObjectMissing { path: PathBuf },
    /// Something is already at the staging path an object is copied into (safety.md section
    /// 5).
    #[error("{} is not empty", path.display())]
    StagingNotEmpty { path: PathBuf },
}

impl StoreError {
    /// Returns the error's code: `managed-path-is-link` or `staging-not-empty` (safety.md
    /// section 11), or `object-missing` or `object-content-changed` for an object that is
    /// missing, changed or has tree errors (modes.md section 7). An invalid digest and an I/O
    /// error have no code in the specifications.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::InvalidDigest { .. } | Self::Io { .. } => None,
            Self::ManagedPathIsLink { .. } => Some("managed-path-is-link"),
            Self::ContentChanged { .. } | Self::InvalidTree { .. } => {
                Some("object-content-changed")
            }
            Self::ObjectMissing { .. } => Some("object-missing"),
            Self::StagingNotEmpty { .. } => Some("staging-not-empty"),
        }
    }
}

/// The state of a stored object, as the object column of freshness.md section 5 has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectState {
    /// The object has its digest.
    Verified,
    /// There is no object for the digest.
    Missing,
    /// The object's content now has another digest.
    ContentChanged { found: ContentDigest },
    /// The object's content breaks the included-tree rules, so it has no digest.
    Invalid(Vec<TreeError>),
}

/// Captures the included tree at `source` as the object for `digest`.
///
/// If the object exists and has its digest, nothing is written. If it exists but changed or has
/// tree errors, it is refused and left as it is. Otherwise the source is read, and must
/// have `digest`. Its members are copied into a staging directory in `sha256/`, each file
/// created new with mode `0644` on Unix, and the copy is read again. Only a copy that has
/// `digest` is renamed into place. If another run's object got there first, that object is
/// verified instead. The staging directory is removed on every failure.
///
/// Returns `true` only if this call wrote the object. An object already stored, or one another
/// run stored first, gives `false`.
pub fn capture(
    store: &Path,
    source: &Path,
    digest: &ContentDigest,
    limits: JsonLimits,
) -> Result<bool, StoreError> {
    // Check the digest before it becomes part of a path.
    let object = object_path(store, digest)?;
    let objects = objects_path(store);
    if !exists_not_link(&objects)? {
        fs::create_dir_all(&objects).map_err(io_error(&objects))?;
    }
    if stored(store, &object, digest, limits)? {
        return Ok(false);
    }
    let tree = read_included_tree(source, limits).map_err(from_tree_error)?;
    if tree.digest != *digest {
        return Err(StoreError::ContentChanged {
            path: source.to_path_buf(),
            expected: Box::new(digest.clone()),
            found: Box::new(tree.digest),
        });
    }

    // The staging directory is 0755, so the object isn't readable only by its owner.
    let mut builder = tempfile::Builder::new();
    builder.prefix(STAGING_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o755));
    }
    let staging = builder.tempdir_in(&objects).map_err(io_error(&objects))?;

    write_tree(&tree, staging.path(), limits)
        .map_err(|error| from_write_error(error, source, digest))?;

    place(store, staging.path(), object, digest, limits)
}

/// Renames the verified copy in `staging` into place as `object`. Returns `true` if it was
/// renamed. If the object appeared since it was checked, another run won the race. Its object is
/// verified, and this copy is left for the caller to drop.
fn place(
    store: &Path,
    staging: &Path,
    object: PathBuf,
    digest: &ContentDigest,
    limits: JsonLimits,
) -> Result<bool, StoreError> {
    match fs::rename(staging, &object) {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty
            ) =>
        {
            if stored(store, &object, digest, limits)? {
                Ok(false)
            } else {
                Err(StoreError::Io {
                    path: object,
                    source: error,
                })
            }
        }
        Err(error) => Err(StoreError::Io {
            path: object,
            source: error,
        }),
    }
}

/// Copies the object for `digest` into `destination`, which must be absent or empty
/// (safety.md section 5). Its parent must exist.
///
/// The object is read and must have `digest` before anything is written, so a missing object,
/// one that changed and one with tree errors write nothing. The copy is read again after it is
/// written. On a failure after writing starts, whatever was written stays for the caller to
/// remove.
pub fn copy_object(
    store: &Path,
    digest: &ContentDigest,
    destination: &Path,
    limits: JsonLimits,
) -> Result<(), StoreError> {
    // Check the digest before it becomes part of a path.
    let object = object_path(store, digest)?;
    if !exists_not_link(&objects_path(store))? || !exists_not_link(&object)? {
        return Err(StoreError::ObjectMissing { path: object });
    }
    let tree = read_included_tree(&object, limits).map_err(from_tree_error)?;
    if tree.digest != *digest {
        return Err(StoreError::ContentChanged {
            path: object,
            expected: Box::new(digest.clone()),
            found: Box::new(tree.digest),
        });
    }
    write_tree(&tree, destination, limits).map_err(|error| from_write_error(error, &object, digest))
}

/// Reports the state of the object for `digest`, by reading its included tree again. Writes
/// nothing.
pub fn verify_object(
    store: &Path,
    digest: &ContentDigest,
    limits: JsonLimits,
) -> Result<ObjectState, StoreError> {
    let object = object_path(store, digest)?;
    // `sha256/` is checked for a link before the object is looked at.
    if !exists_not_link(&objects_path(store))? || !exists_not_link(&object)? {
        return Ok(ObjectState::Missing);
    }
    match read_included_tree(&object, limits) {
        Ok(tree) if tree.digest == *digest => Ok(ObjectState::Verified),
        Ok(tree) => Ok(ObjectState::ContentChanged { found: tree.digest }),
        Err(IncludedTreeError::Invalid { errors, .. }) => Ok(ObjectState::Invalid(errors)),
        Err(IncludedTreeError::Io { path, source }) => Err(StoreError::Io { path, source }),
    }
}

/// Whether `path` exists. A link, even a dangling one, is refused (safety.md section 3).
fn exists_not_link(path: &Path) -> Result<bool, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => Err(StoreError::ManagedPathIsLink {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(StoreError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Converts an error from writing a tree. A copy that differs or has tree errors names `path`,
/// the content that was copied, because the staging directory is gone by the time anyone reads
/// the error.
fn from_write_error(error: TreeWriteError, path: &Path, digest: &ContentDigest) -> StoreError {
    match error {
        TreeWriteError::CopyDiffers { found, .. } => StoreError::ContentChanged {
            path: path.to_path_buf(),
            expected: Box::new(digest.clone()),
            found,
        },
        TreeWriteError::CopyInvalid { errors } => StoreError::InvalidTree {
            path: path.to_path_buf(),
            errors,
        },
        TreeWriteError::ManagedPathIsLink { path } => StoreError::ManagedPathIsLink { path },
        TreeWriteError::StagingNotEmpty { path } => StoreError::StagingNotEmpty { path },
        TreeWriteError::Io { path, source } => StoreError::Io { path, source },
    }
}

/// Turns an error from reading an included tree into a store error that names the same path.
fn from_tree_error(error: IncludedTreeError) -> StoreError {
    match error {
        IncludedTreeError::Invalid { root, errors } => {
            StoreError::InvalidTree { path: root, errors }
        }
        IncludedTreeError::Io { path, source } => StoreError::Io { path, source },
    }
}

/// The directory that holds every object.
fn objects_path(store: &Path) -> PathBuf {
    store.join("sha256")
}

/// The object for `digest`. A SHA-256 that isn't 64 lowercase hex digits is refused before
/// it becomes part of a path.
pub(crate) fn object_path(store: &Path, digest: &ContentDigest) -> Result<PathBuf, StoreError> {
    check_sha256(&digest.sha256).map_err(|_| StoreError::InvalidDigest {
        sha256: digest.sha256.clone(),
    })?;
    Ok(objects_path(store).join(&digest.sha256))
}

/// Whether the object for `digest` is already stored and verified. One that changed or has
/// tree errors is refused and left as it is.
fn stored(
    store: &Path,
    object: &Path,
    digest: &ContentDigest,
    limits: JsonLimits,
) -> Result<bool, StoreError> {
    match verify_object(store, digest, limits)? {
        ObjectState::Verified => Ok(true),
        ObjectState::Missing => Ok(false),
        ObjectState::ContentChanged { found } => Err(StoreError::ContentChanged {
            path: object.to_path_buf(),
            expected: Box::new(digest.clone()),
            found: Box::new(found),
        }),
        ObjectState::Invalid(errors) => Err(StoreError::InvalidTree {
            path: object.to_path_buf(),
            errors,
        }),
    }
}

/// Returns a function that turns an I/O error into [`StoreError::Io`] naming `path`.
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> StoreError + '_ {
    move |source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    //! Tests the steps of `capture` where another run or a changing source can get in between its
    //! checks. Reaching them through `capture` would take a second process, so these tests call
    //! the steps directly.

    use super::*;
    use tempfile::TempDir;

    /// A package source with a manifest and one model file, and its digest.
    fn package(model: &str) -> (TempDir, ContentDigest) {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join(".project.json"),
            "{\"name\": \"a\", \"version\": \"1.0.0\"}\n",
        )
        .unwrap();
        fs::create_dir(dir.path().join("model")).unwrap();
        fs::write(dir.path().join("model/A.sysml"), model).unwrap();
        let digest = read_included_tree(dir.path(), JsonLimits::default())
            .unwrap()
            .digest;
        (dir, digest)
    }

    /// A staging directory in `store` holding a copy of the files of `source`.
    fn staged(store: &Path, source: &Path) -> TempDir {
        let objects = objects_path(store);
        fs::create_dir_all(&objects).unwrap();
        let staging = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempdir_in(&objects)
            .unwrap();
        fs::create_dir(staging.path().join("model")).unwrap();
        for file in [".project.json", "model/A.sysml"] {
            fs::copy(source.join(file), staging.path().join(file)).unwrap();
        }
        staging
    }

    #[test]
    fn a_copy_that_differs_names_the_copied_content_and_its_digest() {
        // The source changed while it was copied.
        let (source, digest) = package("package A;\n");
        let (_, other) = package("package B;\n");
        let error = TreeWriteError::CopyDiffers {
            expected: Box::new(digest.clone()),
            found: Box::new(other.clone()),
        };

        let error = from_write_error(error, source.path(), &digest);
        assert_eq!(error.code(), Some("object-content-changed"));
        match error {
            StoreError::ContentChanged {
                path,
                expected,
                found,
            } => {
                assert_eq!(path, source.path());
                assert_eq!(*expected, digest);
                assert_eq!(*found, other);
            }
            other => panic!("not content-changed: {other:?}"),
        }
    }

    // A backslash is a separator on Windows, so this name exists only on Unix.
    #[cfg(unix)]
    #[test]
    fn a_copy_with_tree_errors_names_the_copied_content() {
        let (source, digest) = package("package A;\n");
        let store = TempDir::new().unwrap();
        let staging = staged(store.path(), source.path());
        fs::write(staging.path().join("model/A\\B.sysml"), "package B;\n").unwrap();
        let errors = match read_included_tree(staging.path(), JsonLimits::default()) {
            Err(IncludedTreeError::Invalid { errors, .. }) => errors,
            other => panic!("the copy has no tree error: {other:?}"),
        };

        let error = from_write_error(
            TreeWriteError::CopyInvalid { errors },
            source.path(),
            &digest,
        );
        assert_eq!(error.code(), Some("object-content-changed"));
        match error {
            StoreError::InvalidTree { path, .. } => assert_eq!(path, source.path()),
            other => panic!("not a tree error: {other:?}"),
        }
    }

    #[test]
    fn losing_the_race_to_an_object_with_the_digest_writes_nothing() {
        let (source, digest) = package("package A;\n");
        let store = TempDir::new().unwrap();
        // Another run stores the object after this one checked for it.
        let staging = staged(store.path(), source.path());
        assert!(capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap());
        let object = object_path(store.path(), &digest).unwrap();

        let placed = place(
            store.path(),
            staging.path(),
            object.clone(),
            &digest,
            JsonLimits::default(),
        );
        assert!(!placed.unwrap(), "reported as written");
        assert!(staging.path().is_dir(), "the copy was moved");
        assert_eq!(
            verify_object(store.path(), &digest, JsonLimits::default()).unwrap(),
            ObjectState::Verified
        );
    }

    #[test]
    fn losing_the_race_to_an_object_that_changed_is_refused() {
        let (source, digest) = package("package A;\n");
        let store = TempDir::new().unwrap();
        let staging = staged(store.path(), source.path());
        assert!(capture(store.path(), source.path(), &digest, JsonLimits::default()).unwrap());
        let object = object_path(store.path(), &digest).unwrap();
        fs::write(object.join("model/A.sysml"), "package B;\n").unwrap();

        match place(
            store.path(),
            staging.path(),
            object.clone(),
            &digest,
            JsonLimits::default(),
        ) {
            Err(StoreError::ContentChanged { path, .. }) => assert_eq!(path, object),
            other => panic!("not content-changed: {other:?}"),
        }
        // The other run's object is left as it is.
        assert_eq!(
            fs::read_to_string(object.join("model/A.sysml")).unwrap(),
            "package B;\n"
        );
    }

    #[test]
    fn an_object_path_held_by_a_file_is_an_io_error() {
        let (source, digest) = package("package A;\n");
        let store = TempDir::new().unwrap();
        let staging = staged(store.path(), source.path());
        let object = object_path(store.path(), &digest).unwrap();
        fs::write(&object, "not a directory").unwrap();

        match place(
            store.path(),
            staging.path(),
            object.clone(),
            &digest,
            JsonLimits::default(),
        ) {
            Err(StoreError::Io { path, .. }) => assert_eq!(path, object),
            other => panic!("not an I/O error: {other:?}"),
        }
    }

    #[test]
    fn a_copy_placed_where_nothing_is_stored_is_written() {
        let (source, digest) = package("package A;\n");
        let store = TempDir::new().unwrap();
        let staging = staged(store.path(), source.path());
        let object = object_path(store.path(), &digest).unwrap();

        let placed = place(
            store.path(),
            staging.path(),
            object,
            &digest,
            JsonLimits::default(),
        );
        assert!(placed.unwrap());
        assert_eq!(
            verify_object(store.path(), &digest, JsonLimits::default()).unwrap(),
            ObjectState::Verified
        );
    }
}
