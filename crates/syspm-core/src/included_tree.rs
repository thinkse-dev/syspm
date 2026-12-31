//! Computes a package's included tree: the files that make up its content, which its digest
//! covers (docs/specs/included-tree.md).
//!
//! [`read_included_tree`] reads a package from a directory. It walks the tree without following
//! links, applies selection policy `default-v1` (section 2) and the entry-type rules (section 4),
//! checks the paths that `.meta.json` records (S7), and then hashes the members.
//!
//! The steps are also public on their own. [`check_member_paths`] checks member paths (section
//! 3): their canonical form and order, the errors that keep a tree from having members, and the
//! portability warnings. [`tree_manifest`] and [`tree_digest`] write the `included-tree-v1`
//! manifest and digest of members that are already checked (section 5).

use crate::discover::is_project_root;
use crate::interchange::read_metadata;
use crate::shared_formats::{JsonLimits, ValueError, check_path_syntax};
use crate::sources::ContentDigest;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use unicase::UniCase;
use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// Characters that a Windows file name can't contain (the `windows-reserved-character` warning).
const WINDOWS_RESERVED_CHARACTERS: &[char] = &['<', '>', ':', '"', '|', '?', '*'];

/// Names that Windows reserves for devices, in upper case (the `windows-reserved-name` warning).
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "COM¹", "COM²", "COM³", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Version control metadata, excluded at any depth (S3).
const VERSION_CONTROL_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".bzr",
    ".jj",
    "_darcs",
    ".fslckout",
    "_FOSSIL_",
];

/// File-manager metadata, excluded at any depth (S4).
const FILE_MANAGER_NAMES: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini", "__MACOSX"];

/// Tool settings and shared resolution files, excluded only at the package root (S5).
const ROOT_ONLY_NAMES: &[&str] = &[
    "syspm.toml",
    ".project-sources.json",
    ".project-lock.json",
    ".syspm",
];

/// The file at the package root that holds recorded paths (S7).
const METADATA_FILE: &str = ".meta.json";

/// How many bytes of a member are read at a time while hashing it.
const HASH_BUFFER_BYTES: usize = 64 * 1024;

/// The longest segment, in UTF-8 bytes, that common file systems accept.
const MAX_SEGMENT_BYTES: usize = 255;

/// The digest format this module computes (docs/specs/included-tree.md section 5).
const DIGEST_FORMAT: &str = "included-tree-v1";

/// The selection policy this module applies (docs/specs/included-tree.md section 2).
const SELECTION_POLICY: &str = "default-v1";

/// The rule an included-tree error breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeErrorCode {
    /// A path isn't valid UTF-8 (P1).
    InvalidUtf8,
    /// A path breaks one of P2 to P5. These are the same checks, with the same codes, as for
    /// paths in the shared formats.
    Path(ValueError),
    /// Two member paths have the same NFC form.
    NormalizationCollision,
    /// Two paths, or directories, at the same place have equal case-folded keys.
    CaseCollision,
    /// A selected entry is a symbolic link (E1).
    SymbolicLink,
    /// A selected entry is neither a regular file, a directory nor a link, such as a named pipe
    /// (E2).
    UnsupportedEntry,
    /// `.meta.json` records a path at or below an entry that the rule excluded (S7).
    RecordedPathExcluded(SelectionRule),
}

impl TreeErrorCode {
    fn code(self) -> &'static str {
        match self {
            Self::InvalidUtf8 => "invalid-utf8",
            Self::Path(error) => error.code(),
            Self::NormalizationCollision => "normalization-collision",
            Self::CaseCollision => "case-collision",
            Self::SymbolicLink => "symbolic-link",
            Self::UnsupportedEntry => "unsupported-entry",
            Self::RecordedPathExcluded(_) => "recorded-path-excluded",
        }
    }
}

/// An error that keeps a tree from having members or a digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeError {
    code: TreeErrorCode,
    /// The paths the error names. A path that isn't UTF-8 is written in lowercase hexadecimal.
    /// A collision names two or more paths.
    paths: Vec<String>,
}

impl TreeError {
    /// Returns the error's code, as docs/specs/included-tree.md spells it, such as
    /// `case-collision`.
    pub fn code(&self) -> &'static str {
        self.code.code()
    }

    /// Returns the paths the error names.
    pub fn paths(&self) -> Vec<&str> {
        self.paths.iter().map(String::as_str).collect()
    }

    /// For `recorded-path-excluded`, returns the rule that excludes the path, such as `S2`.
    pub fn excluded_by(&self) -> Option<&'static str> {
        match self.code {
            TreeErrorCode::RecordedPathExcluded(rule) => Some(rule.id()),
            _ => None,
        }
    }
}

/// A portability problem with a member path (docs/specs/included-tree.md section 3). Warnings
/// never change members or the digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathWarningCode {
    /// The path contains a character that Windows doesn't allow in a name, such as `:` or `?`.
    WindowsReservedCharacter,
    /// A segment is a name Windows reserves for a device, such as `CON` or `com1.txt`.
    WindowsReservedName,
    /// A segment ends in `.` or a space, which Windows removes.
    WindowsTrailingDotOrSpace,
    /// A segment is longer than 255 UTF-8 bytes.
    SegmentTooLong,
    /// The path contains a format character (general category Cf), such as U+202E, which can
    /// make a name display differently from what it contains.
    FormatCharacter,
}

impl PathWarningCode {
    fn code(self) -> &'static str {
        match self {
            Self::WindowsReservedCharacter => "windows-reserved-character",
            Self::WindowsReservedName => "windows-reserved-name",
            Self::WindowsTrailingDotOrSpace => "windows-trailing-dot-or-space",
            Self::SegmentTooLong => "segment-too-long",
            Self::FormatCharacter => "format-character",
        }
    }
}

/// A warning about one member path. A path with several problems gets one warning for each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathWarning {
    code: PathWarningCode,
    path: String,
}

impl PathWarning {
    /// Returns the warning's code, such as `windows-reserved-name`.
    pub fn code(&self) -> &'static str {
        self.code.code()
    }

    /// Returns the canonical path the warning is about.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// The member paths of a tree that passed every path check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberPaths {
    /// The members in canonical order: by the bytes of their canonical path.
    pub members: Vec<MemberPath>,
    /// The portability warnings, in the order of the members they're about.
    pub warnings: Vec<PathWarning>,
}

/// One member's path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberPath {
    /// The canonical path: the NFC form of the path as the source gave it.
    pub path: String,
    /// The position of the source's path in the input. The source's path is needed to read the
    /// member, and it can differ from the canonical one.
    pub source: usize,
}

/// One member of an included tree: its canonical path and the SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The canonical path, as [`check_member_paths`] gives it.
    pub path: String,
    /// The SHA-256 of the member's bytes, as 64 lowercase hexadecimal digits.
    pub sha256: String,
}

/// A package's included tree, as [`read_included_tree`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludedTree {
    /// The members, in canonical order.
    pub members: Vec<Member>,
    /// The entries selection excluded, in order of their path bytes.
    pub excluded: Vec<Excluded>,
    /// The portability warnings, in the order of the members they're about.
    pub warnings: Vec<PathWarning>,
    /// The `included-tree-v1` digest of the members.
    pub digest: ContentDigest,
    /// The file on disk for each member, in member order. [`crate::capture`] copies from these.
    /// Equality compares them too, so the same tree read from two places isn't equal.
    pub(crate) files: Vec<PathBuf>,
}

/// An entry that selection excluded. The walk stops there, so nothing below it is listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excluded {
    /// The path relative to the package root, as the raw bytes of its names joined by `/`.
    bytes: Vec<u8>,
    /// The path as [`Excluded::path`] writes it.
    path: String,
    rule: SelectionRule,
}

impl Excluded {
    fn new(bytes: Vec<u8>, rule: SelectionRule) -> Self {
        Self {
            path: display_path(&bytes),
            bytes,
            rule,
        }
    }

    /// Returns the entry's path relative to the package root. A path that isn't UTF-8 is written
    /// in lowercase hexadecimal.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Returns the rule that excluded the entry: `S2`, `S3`, `S4` or `S5`.
    pub fn rule(&self) -> &'static str {
        self.rule.id()
    }
}

/// A selection rule that excludes entries (docs/specs/included-tree.md section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionRule {
    /// S2: a directory below the root that is another package's root.
    NestedProject,
    /// S3: version control metadata, such as `.git`.
    VersionControl,
    /// S4: file-manager metadata, such as `.DS_Store`.
    FileManager,
    /// S5: tool settings and shared resolution files at the package root.
    RootOnly,
}

impl SelectionRule {
    /// Returns the rule's identifier, as the specification numbers it.
    fn id(self) -> &'static str {
        match self {
            Self::NestedProject => "S2",
            Self::VersionControl => "S3",
            Self::FileManager => "S4",
            Self::RootOnly => "S5",
        }
    }

    /// Returns the rule that excludes an entry by its name alone (S3 to S5), if any. S5 applies
    /// only to entries directly at the package root.
    fn for_name(name: &[u8], at_root: bool) -> Option<Self> {
        let listed = |names: &[&str]| names.iter().any(|listed| listed.as_bytes() == name);
        if listed(VERSION_CONTROL_NAMES) {
            Some(Self::VersionControl)
        } else if listed(FILE_MANAGER_NAMES) {
            Some(Self::FileManager)
        } else if at_root && listed(ROOT_ONLY_NAMES) {
            Some(Self::RootOnly)
        } else {
            None
        }
    }
}

/// An error from [`read_included_tree`].
///
/// The message names the path. Any underlying cause is in [`std::error::Error::source`].
#[derive(Debug, thiserror::Error)]
pub enum IncludedTreeError {
    /// A directory or a member couldn't be read.
    #[error("cannot read {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    /// The tree breaks one or more rules, so it has no members and no digest.
    #[error("included tree at {} has errors", root.display())]
    Invalid {
        root: PathBuf,
        errors: Vec<TreeError>,
    },
}

/// A regular file that selection keeps. It becomes a member if every check passes.
#[derive(Debug)]
struct Candidate {
    /// The path relative to the package root, as the raw bytes of its names joined by `/`.
    path: Vec<u8>,
    /// Where the file is on disk.
    file: PathBuf,
}

/// [`check_member_paths`] reads a candidate's relative path.
impl AsRef<[u8]> for Candidate {
    fn as_ref(&self) -> &[u8] {
        &self.path
    }
}

/// What a walk of the source tree found, before any bytes are read.
#[derive(Debug, Default)]
struct Walk {
    /// The regular files selection keeps, in order of their path bytes.
    candidates: Vec<Candidate>,
    /// The entries selection excluded.
    excluded: Vec<Excluded>,
    /// Links and unsupported entries among the selected ones (E1, E2).
    errors: Vec<TreeError>,
}

/// Checks the member paths of one tree (docs/specs/included-tree.md section 3), given as raw
/// bytes, relative to the package root and separated by `/`.
///
/// Each path must pass P1 to P5. Then no two paths can have the same NFC form, and no two paths
/// or directories at the same place can have equal case-folded keys. A path that fails P1 to P5
/// takes no part in the collision checks. Any error means the tree has no members, so every
/// error found is returned and the warnings are dropped.
///
/// A path with several faults gets one error, for the rule that comes first.
pub fn check_member_paths<P: AsRef<[u8]>>(paths: &[P]) -> Result<MemberPaths, Vec<TreeError>> {
    let mut errors = Vec::new();
    // Each canonical path, with the input positions and source paths that give it. A BTreeMap
    // keeps them in byte order, which is the canonical order.
    let mut canonical: BTreeMap<String, Vec<(usize, &str)>> = BTreeMap::new();

    for (index, item) in paths.iter().enumerate() {
        let bytes = item.as_ref();
        let Ok(path) = std::str::from_utf8(bytes) else {
            errors.push(TreeError {
                code: TreeErrorCode::InvalidUtf8,
                paths: vec![hex(bytes)],
            });
            continue;
        };
        if let Err(error) = check_path_syntax(path) {
            errors.push(TreeError {
                code: TreeErrorCode::Path(error),
                paths: vec![path.to_string()],
            });
            continue;
        }
        canonical
            .entry(path.nfc().collect())
            .or_default()
            .push((index, path));
    }

    for sources in canonical.values() {
        let distinct: BTreeSet<&str> = sources.iter().map(|&(_, path)| path).collect();
        if distinct.len() > 1 {
            errors.push(TreeError {
                code: TreeErrorCode::NormalizationCollision,
                paths: distinct.into_iter().map(str::to_string).collect(),
            });
        }
    }

    errors.extend(case_collisions(canonical.keys().map(String::as_str)));

    if !errors.is_empty() {
        return Err(errors);
    }

    let members: Vec<MemberPath> = canonical
        .into_iter()
        .map(|(path, sources)| MemberPath {
            path,
            // Without a normalization collision, every source of a canonical path is the same
            // path, so the first one stands for them all.
            source: sources[0].0,
        })
        .collect();
    let warnings = members
        .iter()
        .flat_map(|member| warnings(&member.path))
        .collect();
    Ok(MemberPaths { members, warnings })
}

/// Writes the `included-tree-v1` manifest (H1). Each member gets one line: its SHA-256, two
/// spaces and its path, ending in LF. That is the line format `sha256sum` reads, so `shasum -a 256
/// -c` can check a manifest in the package root (H2).
///
/// The members must already be in canonical order. The manifest keeps the order it's given.
pub fn tree_manifest(members: &[Member]) -> String {
    members
        .iter()
        .map(|Member { path, sha256 }| format!("{sha256}  {path}\n"))
        .collect()
}

/// Returns the digest of a tree: the SHA-256 of its manifest, with the format and policy recorded
/// beside the value rather than hashed into it (H3).
pub fn tree_digest(members: &[Member]) -> ContentDigest {
    let manifest = tree_manifest(members);
    ContentDigest {
        format: DIGEST_FORMAT.to_string(),
        policy: SELECTION_POLICY.to_string(),
        sha256: hex(&Sha256::digest(manifest.as_bytes())),
    }
}

/// Reads the included tree of the package whose root is the directory `root`
/// (docs/specs/included-tree.md).
///
/// The steps follow the specification's order of evaluation, except that member paths are
/// checked before bytes are read:
///
/// 1. Walk the tree without following links. Selection (S2 to S5) comes first, so an entry it
///    excludes is never checked.
/// 2. Report symbolic links (E1) and other entry types (E2) among the selected entries.
///    Directories aren't members (E3).
/// 3. Check the paths that `.meta.json` records (S7). It's read with `limits`. A `.meta.json`
///    that is missing or doesn't parse gives no S7 errors, because validation reports it.
/// 4. Check member paths (section 3).
/// 5. Hash each member's bytes. That happens only when no step found an error, so a broken tree
///    costs no file reads.
///
/// Every error found is returned together, in the order of the steps. The order within each step
/// is fixed too, and doesn't depend on how the file system lists a directory. The root itself
/// isn't checked to hold `.project.json`.
pub fn read_included_tree(
    root: &Path,
    limits: JsonLimits,
) -> Result<IncludedTree, IncludedTreeError> {
    let Walk {
        candidates,
        excluded,
        mut errors,
    } = walk(root)?;
    errors.extend(recorded_path_errors(&candidates, &excluded, limits));

    let member_paths = match check_member_paths(&candidates) {
        Ok(member_paths) if errors.is_empty() => member_paths,
        Ok(_) => return Err(invalid(root, errors)),
        Err(path_errors) => {
            errors.extend(path_errors);
            return Err(invalid(root, errors));
        }
    };

    let mut members = Vec::with_capacity(member_paths.members.len());
    let mut files = Vec::with_capacity(member_paths.members.len());
    for MemberPath { path, source } in member_paths.members {
        files.push(candidates[source].file.clone());
        let sha256 = hash_file(&candidates[source].file)?;
        members.push(Member { path, sha256 });
    }
    let digest = tree_digest(&members);
    Ok(IncludedTree {
        members,
        excluded,
        warnings: member_paths.warnings,
        digest,
        files,
    })
}

/// Finds the case collisions among canonical paths. Every path and every directory above it is
/// compared, and each collision is reported only at the shallowest level where it happens.
fn case_collisions<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<TreeError> {
    // Every path, and every directory that leads to one.
    let mut prefixes = BTreeSet::new();
    for path in paths {
        prefixes.extend(path.match_indices('/').map(|(end, _)| &path[..end]));
        prefixes.insert(path);
    }

    // The prefixes grouped by the keys of their segments. The keys stay a list. Joined into one
    // string, they could make prefixes of different depths look alike, because NFKC turns a
    // character such as U+FF0F (fullwidth solidus) into `/`.
    let mut groups: BTreeMap<Vec<String>, BTreeSet<&str>> = BTreeMap::new();
    for prefix in prefixes {
        let key = prefix.split('/').map(segment_key).collect();
        groups.entry(key).or_default().insert(prefix);
    }

    // If two prefixes in a group have different parents, their parents collide too, and that
    // shallower collision is the one reported.
    groups
        .into_values()
        .filter(|group| group.len() > 1)
        .filter(|group| {
            let parents: BTreeSet<&str> = group.iter().map(|prefix| parent(prefix)).collect();
            parents.len() == 1
        })
        .map(|group| TreeError {
            code: TreeErrorCode::CaseCollision,
            paths: group.into_iter().map(str::to_string).collect(),
        })
        .collect()
}

/// Returns the key that decides whether two segments collide: `NFC(toCasefold(toNFKC(segment)))`,
/// with full case folding. The NFC at the end matters, because folding can leave text that isn't
/// normalized.
fn segment_key(segment: &str) -> String {
    let compatible: String = segment.nfkc().collect();
    UniCase::new(compatible).to_folded_case().nfc().collect()
}

/// Returns the directory part of a path, or the empty string for a path at the root.
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// Returns the portability warnings for one canonical path, at most one of each kind.
fn warnings(path: &str) -> Vec<PathWarning> {
    let segments = || path.split('/');
    let found = [
        (
            PathWarningCode::WindowsReservedCharacter,
            path.contains(WINDOWS_RESERVED_CHARACTERS),
        ),
        (
            PathWarningCode::WindowsReservedName,
            segments().any(is_windows_reserved_name),
        ),
        (
            PathWarningCode::WindowsTrailingDotOrSpace,
            segments().any(|segment| segment.ends_with(['.', ' '])),
        ),
        (
            PathWarningCode::SegmentTooLong,
            segments().any(|segment| segment.len() > MAX_SEGMENT_BYTES),
        ),
        (
            PathWarningCode::FormatCharacter,
            path.chars()
                .any(|c| c.general_category() == GeneralCategory::Format),
        ),
    ];
    found
        .into_iter()
        .filter(|&(_, present)| present)
        .map(|(code, _)| PathWarning {
            code,
            path: path.to_string(),
        })
        .collect()
}

/// Checks whether Windows reserves a segment for a device. Windows looks only at the part before
/// the first `.`, in any letter case, so `con.sysml` is reserved and `CONSOLE.sysml` isn't.
fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    WINDOWS_RESERVED_NAMES.contains(&stem.to_uppercase().as_str())
}

/// Walks the source tree below `root`, applying selection and the entry-type rules (steps 1 and
/// 2 of [`read_included_tree`]).
///
/// `DirEntry::file_type` doesn't follow links, so a link is reported as itself, as `lstat`
/// would. Candidates, excluded entries and errors are sorted by path bytes, because a directory
/// lists its entries in no fixed order. Sorting the candidates also fixes the order of the errors
/// that [`check_member_paths`] finds.
fn walk(root: &Path) -> Result<Walk, IncludedTreeError> {
    let mut walk = Walk::default();
    // The links and unsupported entries, by their raw path, so they can be sorted by its bytes.
    let mut entry_errors: Vec<(Vec<u8>, TreeErrorCode)> = Vec::new();
    // The directories still to read: each one's path relative to the root, and on disk.
    let mut pending = vec![(Vec::new(), root.to_path_buf())];

    while let Some((relative, directory)) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(io_error(&directory))? {
            let entry = entry.map_err(io_error(&directory))?;
            let file_name = entry.file_name();
            let name = file_name.as_encoded_bytes();
            let path = child_path(&relative, name);

            if let Some(rule) = SelectionRule::for_name(name, relative.is_empty()) {
                walk.excluded.push(Excluded::new(path, rule));
                continue;
            }

            let file = entry.path();
            let kind = entry.file_type().map_err(io_error(&file))?;
            if kind.is_dir() {
                if is_project_root(&file) {
                    walk.excluded
                        .push(Excluded::new(path, SelectionRule::NestedProject));
                } else {
                    pending.push((path, file));
                }
            } else if kind.is_file() {
                walk.candidates.push(Candidate { path, file });
            } else {
                let code = if kind.is_symlink() {
                    TreeErrorCode::SymbolicLink
                } else {
                    TreeErrorCode::UnsupportedEntry
                };
                entry_errors.push((path, code));
            }
        }
    }

    walk.candidates.sort_by(|a, b| a.path.cmp(&b.path));
    walk.excluded.sort_by(|a, b| a.bytes.cmp(&b.bytes));
    entry_errors.sort_by(|a, b| a.0.cmp(&b.0));
    walk.errors = entry_errors
        .into_iter()
        .map(|(path, code)| TreeError {
            code,
            paths: vec![display_path(&path)],
        })
        .collect();
    Ok(walk)
}

/// Finds the paths that `.meta.json` records, in `index` or `checksum`, that name an excluded
/// entry (S7, step 3 of [`read_included_tree`]).
///
/// - `.meta.json` is read only when it's a candidate at the root, with
///   [`read_metadata`] and `limits`. If that fails, there are no S7 errors.
/// - Recorded paths are compared in NFC with the NFC form of each excluded entry's path, for the
///   entries whose path is UTF-8. A recorded path matches if it is that path or lies below it,
///   whether or not a file is there. `.gitignore` doesn't lie below `.git`.
/// - Each error names the recorded path as `.meta.json` writes it, and carries the rule of the
///   entry it matched.
fn recorded_path_errors(
    candidates: &[Candidate],
    excluded: &[Excluded],
    limits: JsonLimits,
) -> Vec<TreeError> {
    let Some(metadata_file) = candidates
        .iter()
        .find(|candidate| candidate.path == METADATA_FILE.as_bytes())
    else {
        return Vec::new();
    };
    let Ok(metadata) = read_metadata(&metadata_file.file, limits) else {
        return Vec::new();
    };

    // A set drops a path that both `index` and `checksum` record, and keeps path-byte order.
    let recorded: BTreeSet<String> = metadata
        .index
        .into_values()
        .chain(metadata.checksum.into_keys())
        .collect();
    // A JSON string can't name a path that isn't UTF-8, so such an entry is left out. Its hex
    // form must not match a recorded path that happens to spell it.
    let excluded: Vec<(String, SelectionRule)> = excluded
        .iter()
        .filter_map(|entry| {
            let path = std::str::from_utf8(&entry.bytes).ok()?;
            Some((path.nfc().collect(), entry.rule))
        })
        .collect();

    recorded
        .into_iter()
        .filter_map(|path| {
            let canonical: String = path.nfc().collect();
            let &(_, rule) = excluded
                .iter()
                .find(|(entry, _)| is_at_or_below(&canonical, entry))?;
            Some(TreeError {
                code: TreeErrorCode::RecordedPathExcluded(rule),
                paths: vec![path],
            })
        })
        .collect()
}

/// Returns the SHA-256 of the file at `path`, as 64 lowercase hexadecimal digits (step 5 of
/// [`read_included_tree`]).
///
/// The file is read [`HASH_BUFFER_BYTES`] at a time, so a member is never held in memory whole.
/// `sha2` doesn't implement `io::Write`, so `io::copy` can't feed it. A read that is interrupted
/// is tried again. The buffer is on the heap, so the function needs little stack.
///
/// The walk found a regular file here, and opening it follows links. So this protects against
/// what the tree contains, not against another process replacing the file in between.
fn hash_file(path: &Path) -> Result<String, IncludedTreeError> {
    let mut reader = File::open(path).map_err(io_error(path))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(io_error(path)(error)),
        }
    }
    Ok(hex(&hasher.finalize()))
}

/// Checks whether `path` is `entry` or lies below it. Both are relative paths separated by `/`,
/// so `.gitignore` doesn't lie below `.git`.
fn is_at_or_below(path: &str, entry: &str) -> bool {
    path.strip_prefix(entry)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Returns the path of an entry named `name` in the directory at `parent`, both relative to the
/// root. An entry at the root has no parent, so it gets no `/`.
fn child_path(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = parent.to_vec();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}

/// Writes a relative path for a report. A path that isn't UTF-8 is written in hexadecimal, as P1
/// requires.
fn display_path(bytes: &[u8]) -> String {
    std::str::from_utf8(bytes).map_or_else(|_| hex(bytes), str::to_string)
}

/// Returns a function that turns an I/O error into [`IncludedTreeError::Io`] naming `path`.
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> IncludedTreeError + '_ {
    move |source| IncludedTreeError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Returns the error for a tree at `root` that breaks one or more rules.
fn invalid(root: &Path, errors: Vec<TreeError>) -> IncludedTreeError {
    IncludedTreeError::Invalid {
        root: root.to_path_buf(),
        errors,
    }
}

/// Writes bytes as lowercase hexadecimal. That's how an error names a path that isn't UTF-8, and
/// how a SHA-256 is written.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
