//! Writes an included tree to disk (safety.md section 5).
//!
//! [`write_tree`] copies the members of a tree that passed the included-tree rules into a
//! staging directory, then reads the copy again to check it. The staging directory must be absent
//! or empty, and no entry in it is replaced or written through a link.

use crate::included_tree::{IncludedTree, IncludedTreeError, TreeError, read_included_tree};
use crate::shared_formats::JsonLimits;
use crate::sources::ContentDigest;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// An error from [`write_tree`].
#[derive(Debug, thiserror::Error)]
pub(crate) enum TreeWriteError {
    /// The staging path is a symbolic link, even a dangling one. Nothing is written through it.
    #[error("{} is a symbolic link", path.display())]
    ManagedPathIsLink { path: PathBuf },
    /// Something is already at the staging path: a directory that isn't empty, or an entry that
    /// isn't a directory.
    #[error("{} is not empty", path.display())]
    StagingNotEmpty { path: PathBuf },
    /// The copy doesn't have the tree's digest: a source file changed while it was copied.
    #[error("copy has digest {}, not {}", found.sha256, expected.sha256)]
    CopyDiffers {
        expected: Box<ContentDigest>,
        found: Box<ContentDigest>,
    },
    /// The copy breaks the included-tree rules: a source file changed while it was copied.
    #[error("copy has included-tree errors")]
    CopyInvalid { errors: Vec<TreeError> },
    /// A file or directory couldn't be read or written. `path` is the staging directory, a
    /// destination file or a source file, whichever failed.
    #[error("cannot read or write {}", path.display())]
    Io { path: PathBuf, source: io::Error },
}

/// Writes the members of `tree` into `staging` and checks the copy. `staging` is created if it
/// is absent, but its parent isn't. Files are mode `0644` before the umask, whatever the source
/// mode. On an error, whatever was written stays for the caller to remove.
pub(crate) fn write_tree(
    tree: &IncludedTree,
    staging: &Path,
    limits: JsonLimits,
) -> Result<(), TreeWriteError> {
    check_staging(staging)?;
    write_members(tree, staging)?;
    check_copy(tree, staging, limits)
}

/// Reads the copy in `staging` again and compares it with `tree`. The copy holds only members
/// that passed the rules, so a tree error or another digest means something changed while it
/// was written.
pub(crate) fn check_copy(
    tree: &IncludedTree,
    staging: &Path,
    limits: JsonLimits,
) -> Result<(), TreeWriteError> {
    let copied = read_included_tree(staging, limits).map_err(|error| match error {
        IncludedTreeError::Invalid { errors, .. } => TreeWriteError::CopyInvalid { errors },
        IncludedTreeError::Io { path, source } => TreeWriteError::Io { path, source },
    })?;
    if copied.digest != tree.digest {
        return Err(TreeWriteError::CopyDiffers {
            expected: Box::new(tree.digest.clone()),
            found: Box::new(copied.digest),
        });
    }
    Ok(())
}

/// Returns `true` if the directory at `path` has no entries.
fn is_dir_empty(path: &Path) -> io::Result<bool> {
    Ok(fs::read_dir(path)?.next().is_none())
}

/// Checks that `path` is absent or an empty directory, without following a link there, and
/// creates it if it is absent.
fn check_staging(path: &Path) -> Result<(), TreeWriteError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => Err(TreeWriteError::ManagedPathIsLink {
            path: path.to_path_buf(),
        }),
        Ok(metadata) if metadata.is_dir() => match is_dir_empty(path) {
            Ok(true) => Ok(()),
            Ok(false) => Err(TreeWriteError::StagingNotEmpty {
                path: path.to_path_buf(),
            }),
            Err(source) => Err(TreeWriteError::Io {
                path: path.to_path_buf(),
                source,
            }),
        },
        Ok(_) => Err(TreeWriteError::StagingNotEmpty {
            path: path.to_path_buf(),
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => match fs::create_dir(path) {
            Ok(_) => Ok(()),
            Err(source) => Err(TreeWriteError::Io {
                path: path.to_path_buf(),
                source,
            }),
        },
        Err(source) => Err(TreeWriteError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Copies each member of `tree` to its path below `staging`, creating directories as needed.
/// Each file is created exclusively, so an existing entry, a link included, is never replaced
/// or followed. This checks neither `staging` nor the copy.
pub(crate) fn write_members(tree: &IncludedTree, staging: &Path) -> Result<(), TreeWriteError> {
    for (member, file) in tree.members.iter().zip(&tree.files) {
        let destination = staging.join(&member.path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(io_error(parent))?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o644);
        }
        let mut output = options.open(&destination).map_err(io_error(&destination))?;
        let mut input = File::open(file).map_err(io_error(file))?;
        io::copy(&mut input, &mut output).map_err(io_error(&destination))?;
    }
    Ok(())
}

/// Returns a function that turns an I/O error into [`TreeWriteError::Io`] naming `path`.
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> TreeWriteError + '_ {
    move |source| TreeWriteError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    //! Tests the rules for writing a tree (safety.md section 5), one at a time. `write_tree`
    //! gives no chance to add a file between the staging check and a write, so the tests for
    //! that call `write_members` directly.

    use super::{TreeWriteError, check_copy, write_members, write_tree};
    use crate::included_tree::{IncludedTree, read_included_tree};
    use crate::shared_formats::JsonLimits;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    /// Writes `contents` at `relative` below `root`, creating its directories.
    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// A package source with a manifest, a model file in a subdirectory, an empty directory and
    /// a `.git` directory that selection excludes.
    fn source() -> TempDir {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            ".project.json",
            "{\"name\": \"p\", \"version\": \"1.0.0\"}\n",
        );
        write(dir.path(), "model/sub/A.sysml", "package A;\n");
        write(dir.path(), ".git/HEAD", "ref: refs/heads/main\n");
        fs::create_dir(dir.path().join("empty")).unwrap();
        dir
    }

    fn tree_of(dir: &Path) -> IncludedTree {
        read_included_tree(dir, JsonLimits::default()).unwrap()
    }

    /// Returns every entry below `root` as sorted relative paths, with directories ending in
    /// `/`. Links are listed, not followed. The list is empty if `root` doesn't exist.
    fn entries(root: &Path) -> Vec<String> {
        let mut found = Vec::new();
        if fs::symlink_metadata(root).is_err() {
            return found;
        }
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                let metadata = fs::symlink_metadata(&path).unwrap();
                if metadata.is_dir() {
                    found.push(format!("{relative}/"));
                    pending.push(path);
                } else {
                    found.push(relative);
                }
            }
        }
        found.sort();
        found
    }

    /// Returns a staging path in `parent`. Nothing is there yet.
    fn staging_in(parent: &TempDir) -> PathBuf {
        parent.path().join("staging")
    }

    // ---- the staging directory

    #[test]
    fn an_absent_staging_directory_is_created_and_holds_the_tree() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);

        write_tree(&tree, &staging, JsonLimits::default()).unwrap();
        assert_eq!(tree_of(&staging).digest, tree.digest);
        // Only members are written: no excluded entry, and no directory without a member.
        assert_eq!(
            entries(&staging),
            [".project.json", "model/", "model/sub/", "model/sub/A.sysml"]
        );
    }

    #[test]
    fn an_empty_staging_directory_is_used() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);
        fs::create_dir(&staging).unwrap();

        write_tree(&tree, &staging, JsonLimits::default()).unwrap();
        assert_eq!(tree_of(&staging).digest, tree.digest);
    }

    #[test]
    fn a_staging_directory_that_holds_something_is_refused_untouched() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);
        write(&staging, "old.txt", "old\n");

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::StagingNotEmpty { path }) => assert_eq!(path, staging),
            other => panic!("not staging-not-empty: {other:?}"),
        }
        assert_eq!(entries(&staging), ["old.txt"]);
        assert_eq!(
            fs::read_to_string(staging.join("old.txt")).unwrap(),
            "old\n"
        );
    }

    #[test]
    fn a_staging_directory_that_holds_only_an_empty_directory_is_refused() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);
        fs::create_dir_all(staging.join("empty")).unwrap();

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::StagingNotEmpty { path }) => assert_eq!(path, staging),
            other => panic!("not staging-not-empty: {other:?}"),
        }
        assert_eq!(entries(&staging), ["empty/"]);
    }

    #[test]
    fn a_file_at_the_staging_path_is_staging_not_empty() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);
        fs::write(&staging, "a file\n").unwrap();

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::StagingNotEmpty { path }) => assert_eq!(path, staging),
            other => panic!("not staging-not-empty: {other:?}"),
        }
        assert_eq!(fs::read_to_string(&staging).unwrap(), "a file\n");
    }

    #[test]
    fn a_staging_directory_whose_parent_is_missing_is_an_io_error() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = parent.path().join("missing/staging");

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::Io { path, .. }) => assert_eq!(path, staging),
            other => panic!("not an I/O error: {other:?}"),
        }
        assert!(!parent.path().join("missing").exists(), "parent created");
    }

    #[cfg(unix)]
    #[test]
    fn a_staging_link_to_an_empty_directory_is_refused() {
        use std::os::unix::fs::symlink;

        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let target = TempDir::new().unwrap();
        let staging = staging_in(&parent);
        symlink(target.path(), &staging).unwrap();

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::ManagedPathIsLink { path }) => assert_eq!(path, staging),
            other => panic!("not managed-path-is-link: {other:?}"),
        }
        assert!(
            entries(target.path()).is_empty(),
            "written through the link"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_staging_link_is_refused_and_creates_nothing() {
        use std::os::unix::fs::symlink;

        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("created");
        let staging = staging_in(&parent);
        symlink(&target, &staging).unwrap();

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::ManagedPathIsLink { path }) => assert_eq!(path, staging),
            other => panic!("not managed-path-is-link: {other:?}"),
        }
        assert!(fs::symlink_metadata(&target).is_err(), "target created");
    }

    // ---- members

    #[cfg(unix)]
    #[test]
    fn files_get_no_more_than_0644_whatever_the_source_mode() {
        use std::os::unix::fs::PermissionsExt;

        let source = source();
        let manifest = source.path().join(".project.json");
        let model = source.path().join("model/sub/A.sysml");
        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&model, fs::Permissions::from_mode(0o4777)).unwrap();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);

        write_tree(&tree, &staging, JsonLimits::default()).unwrap();
        for file in [".project.json", "model/sub/A.sysml"] {
            let mode = fs::metadata(staging.join(file))
                .unwrap()
                .permissions()
                .mode();
            // 0644 before the umask: no execute, set-id or sticky bit, and nothing beyond 0644.
            assert_eq!(mode & 0o7133, 0, "{file} is {mode:o}");
            assert_eq!(
                mode & 0o600,
                0o600,
                "{file} is {mode:o}: not readable by its owner"
            );
        }
    }

    #[test]
    fn an_existing_file_at_a_member_path_is_refused_and_kept() {
        // A file that appeared after the staging check is never replaced.
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);
        write(&staging, "model/sub/A.sysml", "someone else's\n");

        match write_members(&tree, &staging) {
            Err(TreeWriteError::Io { path, .. }) => {
                assert_eq!(path, staging.join("model/sub/A.sysml"));
            }
            other => panic!("not an I/O error: {other:?}"),
        }
        assert_eq!(
            fs::read_to_string(staging.join("model/sub/A.sysml")).unwrap(),
            "someone else's\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_a_member_path_is_never_written_through() {
        use std::os::unix::fs::symlink;

        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let victim = outside.path().join("victim.txt");
        fs::write(&victim, "keep\n").unwrap();
        let dangling = outside.path().join("created.txt");
        let staging = staging_in(&parent);
        fs::create_dir(&staging).unwrap();
        symlink(&victim, staging.join(".project.json")).unwrap();

        assert!(
            write_members(&tree, &staging).is_err(),
            "wrote through a link"
        );
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep\n");

        // The same with a dangling link: nothing appears at its target.
        let staging = parent.path().join("staging-2");
        fs::create_dir(&staging).unwrap();
        symlink(&dangling, staging.join(".project.json")).unwrap();
        assert!(
            write_members(&tree, &staging).is_err(),
            "wrote through a link"
        );
        assert!(fs::symlink_metadata(&dangling).is_err(), "target created");
    }

    // ---- the source

    #[test]
    fn a_source_file_changed_after_the_tree_was_read_gives_copy_differs() {
        let source = source();
        let tree = tree_of(source.path());
        fs::write(
            source.path().join("model/sub/A.sysml"),
            "package Changed;\n",
        )
        .unwrap();
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::CopyDiffers { .. }) => {}
            other => panic!("not copy-differs: {other:?}"),
        }
    }

    #[test]
    fn a_source_file_removed_after_the_tree_was_read_is_an_io_error_naming_it() {
        let source = source();
        let tree = tree_of(source.path());
        let removed = source.path().join("model/sub/A.sysml");
        fs::remove_file(&removed).unwrap();
        let parent = TempDir::new().unwrap();
        let staging = staging_in(&parent);

        match write_tree(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::Io { path, .. }) => assert_eq!(path, removed),
            other => panic!("not an I/O error: {other:?}"),
        }
    }

    // ---- the check after writing

    /// Copies the members of `tree` into a staging directory without `write_tree`, so a test can
    /// change the copy before it is checked.
    fn copied(tree: &IncludedTree, parent: &TempDir) -> PathBuf {
        let staging = staging_in(parent);
        for (member, file) in tree.members.iter().zip(&tree.files) {
            let destination = staging.join(&member.path);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::copy(file, destination).unwrap();
        }
        staging
    }

    #[test]
    fn a_copy_that_matches_the_tree_passes() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = copied(&tree, &parent);

        check_copy(&tree, &staging, JsonLimits::default()).unwrap();
    }

    #[test]
    fn a_copy_that_differs_from_the_tree_gives_both_digests() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = copied(&tree, &parent);
        fs::write(staging.join("model/sub/A.sysml"), "package B;\n").unwrap();

        match check_copy(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::CopyDiffers { expected, found }) => {
                assert_eq!(*expected, tree.digest);
                assert_eq!(*found, tree_of(&staging).digest);
            }
            other => panic!("not copy-differs: {other:?}"),
        }
    }

    // A backslash is a separator on Windows, so this name exists only on Unix.
    #[cfg(unix)]
    #[test]
    fn a_copy_with_tree_errors_gives_copy_invalid() {
        let source = source();
        let tree = tree_of(source.path());
        let parent = TempDir::new().unwrap();
        let staging = copied(&tree, &parent);
        fs::write(staging.join("model/A\\B.sysml"), "package B;\n").unwrap();

        match check_copy(&tree, &staging, JsonLimits::default()) {
            Err(TreeWriteError::CopyInvalid { errors }) => assert!(!errors.is_empty()),
            other => panic!("not copy-invalid: {other:?}"),
        }
    }
}
