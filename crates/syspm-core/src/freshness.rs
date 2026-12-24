//! Checks a lock against the workspace (freshness.md): its freshness, the verification of its
//! captured packages, and the labels of a run.
//!
//! Freshness (sections 3, 4 and 6) says whether a lock still answers the current resolution
//! inputs, and if not, which inputs changed. It is offline. It reads the sources file and the
//! manifests of the roots and live packages, and never captured content, so it doesn't run
//! `resolve`. Each recorded input is recomputed from the current sources file and compared with
//! what the lock's closure records.
//!
//! Verification (section 5) reads captured content: each stored object, and each path source a
//! captured package came from. Labels (section 8) come from the sources file alone.

use crate::included_tree::{IncludedTreeError, TreeError, read_included_tree};
use crate::interchange::{PROJECT_MANIFEST, ReadManifestError, read_manifest};
use crate::lock::Lock;
use crate::resolve::{
    Closure, DeclaredUsage, Package, ResolveLimits, SOURCES_FILE, Usage, declared_usages,
    effective_bindings, effective_selection, first_link, read_project, result,
};
use crate::shared_formats::JsonLimits;
use crate::sources::{
    BindingOrigin, ContentDigest, InvalidDocument, Override, PathKind, ProviderSetSelection,
    ReadFormatFileError, ResolvedOrigin, SourcesFile, UsedBy, read_sources_file,
};
use crate::store::{ObjectState, StoreError, object_path, verify_object};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Why freshness couldn't be checked. This is the `error` result of freshness.md section 1: an
/// input can't be read. Each variant has the code `sources.md` section 6 gives the same failure.
#[derive(Debug, thiserror::Error)]
pub enum FreshnessError {
    /// The sources file was read but is not a valid `project-sources-v1` document.
    #[error("invalid sources file {}", path.display())]
    InvalidSources {
        path: PathBuf,
        source: InvalidDocument,
    },
    /// The sources file is not a regular file, or could not be read.
    #[error("cannot read sources file {}", path.display())]
    UnreadableSources { path: PathBuf, source: io::Error },
    /// A listed root that the lock has a closure for has no project manifest, or its manifest
    /// could not be read or is invalid.
    #[error("invalid project manifest for root {root}")]
    InvalidRootManifest {
        root: String,
        source: ReadManifestError,
    },
    /// A live package the lock records, with its binding unchanged, holds no project now
    /// (freshness.md section 4).
    #[error("{}, the live binding of {iri}, holds no project", path.display())]
    LivePackageMissing { iri: String, path: PathBuf },
    /// A live package's project manifest could not be read, or is invalid.
    #[error("invalid project manifest for {iri}, recorded in the closure of root {root}")]
    InvalidPackageManifest {
        root: String,
        iri: String,
        source: ReadManifestError,
    },
    /// A root or live package path passes through a symbolic link (safety.md section 4). `link`
    /// is the beginning of `path`, up to and including the segment that is a link.
    #[error("{path} passes through symbolic link {link}")]
    PathThroughLink { path: String, link: String },
}

impl FreshnessError {
    /// The code `sources.md` section 6 or `safety.md` gives this failure.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidSources { .. } => "invalid-sources",
            Self::UnreadableSources { .. } => "unreadable-sources",
            Self::InvalidRootManifest { .. } => "invalid-root-manifest",
            Self::LivePackageMissing { .. } => "live-package-missing",
            Self::InvalidPackageManifest { .. } => "invalid-package-manifest",
            Self::PathThroughLink { .. } => "path-through-link",
        }
    }
}

/// The freshness of one listed root (freshness.md section 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootFreshness {
    /// Its closure still answers the current inputs.
    Fresh,
    /// Some inputs of its closure changed. Never empty.
    Stale(Vec<Change>),
    /// The lock has no closure for it. When there is a lock, this is the `root-added` change of
    /// freshness.md section 6.
    Missing,
}

/// The freshness of a whole lock: a result for each listed root, and the changes that belong to
/// no one closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freshness {
    roots: BTreeMap<String, RootFreshness>,
    changes: Vec<Change>,
}

impl Freshness {
    /// The result for each listed root, keyed by root path.
    pub fn roots(&self) -> &BTreeMap<String, RootFreshness> {
        &self.roots
    }

    /// The changes of the lock as a whole: `root-removed`, in root order, then the workspace
    /// check's `unrecorded-override` and `unrecorded-root-binding`, each in sources-file order.
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Whether the lock is fresh: every listed root is, and the lock has no changes of its own.
    /// With no lock, every root is missing, so it isn't.
    pub fn is_fresh(&self) -> bool {
        self.changes.is_empty() && self.roots.values().all(|r| *r == RootFreshness::Fresh)
    }
}

/// One change a stale result names (freshness.md section 6). The changes of a closure don't name
/// its root: [`Freshness::roots`] is keyed by it.
///
/// In a closure they come in this order: the root's usages; then each recorded package in IRI
/// order, with its binding, then its version, then its usages; then the recorded overrides that
/// are removed or changed, then the added ones, each by (`usedBy`, `iri`); then the selection.
/// Usage changes for one package go by IRI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A usage pair is new. `package` is the root, or the live package, whose manifest has it.
    UsageAdded {
        package: UsedBy,
        iri: String,
        constraint: Option<String>,
    },
    /// A usage pair is gone.
    UsageRemoved {
        package: UsedBy,
        iri: String,
        constraint: Option<String>,
    },
    /// One usage pair for `iri` was removed and one added: its constraint changed.
    ConstraintChanged {
        package: UsedBy,
        iri: String,
        from: Option<String>,
        to: Option<String>,
    },
    /// A live package's own version changed.
    VersionChanged {
        package: UsedBy,
        from: String,
        to: String,
    },
    /// A recorded package with no binding, a provided one, now has one.
    BindingAdded { iri: String },
    /// A recorded package's binding is gone.
    BindingRemoved { iri: String },
    /// A recorded package's effective binding is different. Its other inputs aren't compared.
    BindingChanged { iri: String },
    /// A current override applies in the closure, which doesn't record it. `package` is its
    /// `usedBy`.
    OverrideAdded { package: UsedBy, iri: String },
    /// A recorded override is no longer in the sources file.
    OverrideRemoved { package: UsedBy, iri: String },
    /// A recorded override has other values in the sources file.
    OverrideChanged { package: UsedBy, iri: String },
    /// The root's effective provider-set selection changed. Either side can be absent.
    ProviderSetChanged {
        from: Option<ProviderSetSelection>,
        to: Option<ProviderSetSelection>,
    },
    /// The lock has a closure for a root that is no longer listed.
    RootRemoved { root: String },
    /// An override in the sources file reaches no closure.
    UnrecordedOverride { used_by: UsedBy, iri: String },
    /// A root binding for a root with a closure names an IRI that closure doesn't record.
    UnrecordedRootBinding { root: String, iri: String },
}

impl Change {
    /// The change's kind, as freshness.md section 6 names it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::UsageAdded { .. } => "usage-added",
            Self::UsageRemoved { .. } => "usage-removed",
            Self::ConstraintChanged { .. } => "constraint-changed",
            Self::VersionChanged { .. } => "version-changed",
            Self::BindingAdded { .. } => "binding-added",
            Self::BindingRemoved { .. } => "binding-removed",
            Self::BindingChanged { .. } => "binding-changed",
            Self::OverrideAdded { .. } => "override-added",
            Self::OverrideRemoved { .. } => "override-removed",
            Self::OverrideChanged { .. } => "override-changed",
            Self::ProviderSetChanged { .. } => "provider-set-changed",
            Self::RootRemoved { .. } => "root-removed",
            Self::UnrecordedOverride { .. } => "unrecorded-override",
            Self::UnrecordedRootBinding { .. } => "unrecorded-root-binding",
        }
    }
}

/// A usage as freshness compares it: the IRI, and the constraint or its absence (section 4).
type UsagePair = (String, Option<String>);

/// An override's key, its `usedBy` and `iri` (section 4).
type OverrideKey = (String, String);

/// Checks whether `lock` still answers the inputs of the workspace at `workspace`
/// (freshness.md section 3). With no lock, every listed root is missing.
///
/// Each closure is checked in root order. The first input that can't be read stops the check.
/// Every file it reads is held to `limits.json`.
pub fn check_freshness(
    workspace: &Path,
    lock: Option<&Lock>,
    limits: ResolveLimits,
) -> Result<Freshness, FreshnessError> {
    let mut roots = BTreeMap::new();
    let mut changes = Vec::new();
    let sources = read_sources_file(&workspace.join(SOURCES_FILE), limits.json).map_err(
        |error| match error {
            ReadFormatFileError::Invalid { path, source } => {
                FreshnessError::InvalidSources { path, source }
            }
            ReadFormatFileError::Io { path, source } => {
                FreshnessError::UnreadableSources { path, source }
            }
        },
    )?;

    let Some(lock) = lock else {
        for root in &sources.roots {
            roots.insert(root.clone(), RootFreshness::Missing);
        }
        return Ok(Freshness { roots, changes });
    };

    let union: BTreeSet<&str> = lock
        .closures()
        .keys()
        .map(String::as_str)
        .chain(sources.roots.iter().map(String::as_str))
        .collect();

    // The override keys some closure records, or in which an override is added.
    let mut reached = BTreeSet::new();
    for root in union {
        let listed = sources.roots.iter().any(|r| r == root);
        match (lock.closures().get(root), listed) {
            (None, _) => {
                roots.insert(root.to_owned(), RootFreshness::Missing);
            }
            (Some(_), false) => changes.push(Change::RootRemoved {
                root: root.to_owned(),
            }),
            (Some(closure), true) => {
                let found = check_closure(
                    workspace,
                    &sources,
                    root,
                    closure,
                    limits.json,
                    &mut reached,
                )?;
                let result = if found.is_empty() {
                    RootFreshness::Fresh
                } else {
                    RootFreshness::Stale(found)
                };
                roots.insert(root.to_owned(), result);
            }
        }
    }

    // The workspace check: every override and every root binding must reach some closure.
    for o in &sources.overrides {
        if !reached.contains(&override_key(o)) {
            changes.push(Change::UnrecordedOverride {
                used_by: o.used_by.clone(),
                iri: o.iri.clone(),
            });
        }
    }
    for rb in &sources.root_bindings {
        let listed = sources.roots.contains(&rb.root);
        if listed
            && let Some(closure) = lock.closures().get(&rb.root)
            && !closure.packages.contains_key(&rb.binding.iri)
        {
            changes.push(Change::UnrecordedRootBinding {
                root: rb.root.clone(),
                iri: rb.binding.iri.clone(),
            });
        }
    }

    Ok(Freshness { roots, changes })
}

/// The live trees of a closure as they are now: for each workspace path, its usages and, for a
/// live package, its version. Used to decide which new overrides apply.
type CurrentTrees = BTreeMap<String, (BTreeSet<UsagePair>, Option<String>)>;

/// The changes in the closure of `root`, in the order [`Change`] gives. Adds to `reached` the key
/// of each override the closure records, and of each one added in it.
fn check_closure(
    workspace: &Path,
    sources: &SourcesFile,
    root: &str,
    closure: &Closure,
    limits: JsonLimits,
    reached: &mut BTreeSet<OverrideKey>,
) -> Result<Vec<Change>, FreshnessError> {
    let mut changes = Vec::new();
    let mut current: CurrentTrees = closure
        .trees
        .iter()
        .map(|(path, tree)| {
            (
                path.clone(),
                (recorded_pairs(&tree.usages), tree.version.clone()),
            )
        })
        .collect();

    // The root's usages. A root must have a manifest, so a missing one is an error.
    check_no_link(workspace, root)?;
    let manifest =
        read_manifest(&workspace.join(root).join(PROJECT_MANIFEST), limits).map_err(|source| {
            FreshnessError::InvalidRootManifest {
                root: root.to_owned(),
                source,
            }
        })?;
    let now = declared_pairs(declared_usages(&manifest));
    if let Some((usages, _)) = current.get_mut(root) {
        changes.extend(usage_changes(&UsedBy::Root(root.to_owned()), usages, &now));
        *usages = now;
    }

    // Each recorded package's binding, and a live package's own inputs when its binding is the
    // same.
    let recorded: BTreeMap<&str, _> = closure
        .bindings
        .iter()
        .map(|b| (b.iri.as_str(), b))
        .collect();
    let effective = effective_bindings(sources, root);
    for (iri, package) in &closure.packages {
        let change = match (recorded.get(iri.as_str()), effective.get(iri.as_str())) {
            (None, Some(_)) => Some(Change::BindingAdded { iri: iri.clone() }),
            (Some(_), None) => Some(Change::BindingRemoved { iri: iri.clone() }),
            (Some(before), Some(after)) if before != after => {
                Some(Change::BindingChanged { iri: iri.clone() })
            }
            _ => None,
        };
        if let Some(change) = change {
            changes.push(change);
            continue;
        }
        if let Package::Live { path } = package {
            changes.extend(check_live(
                workspace,
                root,
                iri,
                path,
                limits,
                &mut current,
            )?);
        }
    }

    changes.extend(check_overrides(sources, root, closure, &current, reached));

    let selection = effective_selection(sources, root);
    if selection != closure.provider_set.as_ref() {
        changes.push(Change::ProviderSetChanged {
            from: closure.provider_set.clone(),
            to: selection.cloned(),
        });
    }

    Ok(changes)
}

/// The version and usage changes of the live package `iri` at `path`, whose binding is
/// unchanged. Updates its entry in `current`. A live package at the root's own path has its
/// usages compared as the root's, so only its version is compared here.
fn check_live(
    workspace: &Path,
    root: &str,
    iri: &str,
    path: &str,
    limits: JsonLimits,
    current: &mut CurrentTrees,
) -> Result<Vec<Change>, FreshnessError> {
    check_no_link(workspace, path)?;
    let manifest = match read_project(&workspace.join(path), limits) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => {
            return Err(FreshnessError::LivePackageMissing {
                iri: iri.to_owned(),
                path: workspace.join(path),
            });
        }
        Err(source) => {
            return Err(FreshnessError::InvalidPackageManifest {
                root: root.to_owned(),
                iri: iri.to_owned(),
                source,
            });
        }
    };

    let mut changes = Vec::new();
    let package = UsedBy::Package(iri.to_owned());
    let Some((usages, version)) = current.get_mut(path) else {
        return Ok(changes); // `read_lock` and `resolve` always record a live package's tree
    };
    if version.as_deref() != Some(manifest.version.as_str()) {
        changes.push(Change::VersionChanged {
            package: package.clone(),
            from: version.clone().unwrap_or_default(),
            to: manifest.version.clone(),
        });
        *version = Some(manifest.version.clone());
    }
    if path != root {
        let now = declared_pairs(declared_usages(&manifest));
        changes.extend(usage_changes(&package, usages, &now));
        *usages = now;
    }
    Ok(changes)
}

/// The override changes of a closure. A recorded override that is gone is removed, and one with
/// other values is changed. A current override the closure doesn't record is added when it
/// applies with the current usages and bound versions (freshness.md section 3).
fn check_overrides(
    sources: &SourcesFile,
    root: &str,
    closure: &Closure,
    current: &CurrentTrees,
    reached: &mut BTreeSet<OverrideKey>,
) -> Vec<Change> {
    let mut changes = Vec::new();
    let now: BTreeMap<OverrideKey, &Override> = sources
        .overrides
        .iter()
        .map(|o| (override_key(o), o))
        .collect();
    let recorded: BTreeMap<OverrideKey, &Override> = closure
        .overrides
        .iter()
        .map(|o| (override_key(o), o))
        .collect();
    for (key, before) in &recorded {
        reached.insert(key.clone());
        match now.get(key) {
            None => changes.push(Change::OverrideRemoved {
                package: before.used_by.clone(),
                iri: before.iri.clone(),
            }),
            Some(after) if after != before => changes.push(Change::OverrideChanged {
                package: before.used_by.clone(),
                iri: before.iri.clone(),
            }),
            Some(_) => {}
        }
    }

    let candidates: Vec<Override> = sources
        .overrides
        .iter()
        .filter(|o| !recorded.contains_key(&override_key(o)))
        .cloned()
        .collect();
    let mut applied = BTreeSet::new();
    let bound = bound_versions(closure, current);
    for (owners, usages) in usage_lists(root, closure, current) {
        for (iri, constraint) in &usages {
            if let Some(version) = bound.get(iri.as_str()) {
                // Only `applied` matters here, not the usage's result.
                let _ = result(
                    iri,
                    constraint.as_deref(),
                    &owners,
                    version,
                    &candidates,
                    &mut applied,
                );
            }
        }
    }
    let mut added: Vec<&Override> = applied.iter().map(|&i| &candidates[i]).collect();
    added.sort_by_key(|o| override_key(o));
    for o in added {
        reached.insert(override_key(o));
        changes.push(Change::OverrideAdded {
            package: o.used_by.clone(),
            iri: o.iri.clone(),
        });
    }
    changes
}

/// The version bound to each package IRI in the closure: a live package's current version, or a
/// captured or provided package's recorded one.
fn bound_versions<'a>(
    closure: &'a Closure,
    current: &'a CurrentTrees,
) -> BTreeMap<&'a str, &'a str> {
    closure
        .packages
        .iter()
        .filter_map(|(iri, package)| {
            let version = match package {
                Package::Live { path } => current.get(path)?.1.as_deref()?,
                Package::Captured { version, .. } | Package::Provided { version, .. } => version,
            };
            Some((iri.as_str(), version))
        })
        .collect()
}

/// Every usage list in the closure with its owners: each live tree, owned by `root` when it is
/// the root's and by each live package at its path, then each captured package's recorded usages,
/// owned by the package. A provided package's usages aren't recorded.
fn usage_lists(
    root: &str,
    closure: &Closure,
    current: &CurrentTrees,
) -> Vec<(Vec<UsedBy>, BTreeSet<UsagePair>)> {
    let mut lists = Vec::new();
    for (path, (usages, _)) in current {
        let mut owners = Vec::new();
        if path == root {
            owners.push(UsedBy::Root(path.clone()));
        }
        owners.extend(
            closure
                .packages
                .iter()
                .filter_map(|(iri, package)| match package {
                    Package::Live { path: at } if at == path => Some(UsedBy::Package(iri.clone())),
                    _ => None,
                }),
        );
        lists.push((owners, usages.clone()));
    }
    for (iri, package) in &closure.packages {
        if let Package::Captured { usages, .. } = package {
            lists.push((vec![UsedBy::Package(iri.clone())], recorded_pairs(usages)));
        }
    }
    lists
}

/// The changes from the usage set `before` to `after` in the manifest of `package`. For each IRI,
/// one pair removed and one added is a changed constraint. Anything else is reported as the pairs
/// removed, then the pairs added.
fn usage_changes(
    package: &UsedBy,
    before: &BTreeSet<UsagePair>,
    after: &BTreeSet<UsagePair>,
) -> Vec<Change> {
    let removed: Vec<&UsagePair> = before.difference(after).collect();
    let added: Vec<&UsagePair> = after.difference(before).collect();
    let iris: BTreeSet<&str> = removed
        .iter()
        .chain(&added)
        .map(|(iri, _)| iri.as_str())
        .collect();

    let mut changes = Vec::new();
    for iri in iris {
        let constraints = |pairs: &[&UsagePair]| -> Vec<Option<String>> {
            pairs
                .iter()
                .filter(|(i, _)| i == iri)
                .map(|(_, c)| c.clone())
                .collect()
        };
        let (from, to) = (constraints(&removed), constraints(&added));
        if let ([from], [to]) = (from.as_slice(), to.as_slice()) {
            changes.push(Change::ConstraintChanged {
                package: package.clone(),
                iri: iri.to_owned(),
                from: from.clone(),
                to: to.clone(),
            });
            continue;
        }
        for constraint in from {
            changes.push(Change::UsageRemoved {
                package: package.clone(),
                iri: iri.to_owned(),
                constraint,
            });
        }
        for constraint in to {
            changes.push(Change::UsageAdded {
                package: package.clone(),
                iri: iri.to_owned(),
                constraint,
            });
        }
    }
    changes
}

/// The usages a lock records, as a set of pairs.
fn recorded_pairs(usages: &[Usage]) -> BTreeSet<UsagePair> {
    usages
        .iter()
        .map(|u| (u.resource.clone(), u.version_constraint.clone()))
        .collect()
}

/// The usages a manifest declares, as a set of pairs.
fn declared_pairs(usages: Vec<DeclaredUsage>) -> BTreeSet<UsagePair> {
    usages
        .into_iter()
        .map(|u| (u.resource, u.version_constraint))
        .collect()
}

/// The key overrides are compared by: `usedBy` as written, and `iri`.
fn override_key(o: &Override) -> OverrideKey {
    (o.used_by.as_str().to_owned(), o.iri.clone())
}

/// Refuses a workspace path that passes through a symbolic link, as `resolve` does.
fn check_no_link(workspace: &Path, path: &str) -> Result<(), FreshnessError> {
    match first_link(workspace, path) {
        Some(link) => Err(FreshnessError::PathThroughLink {
            path: path.to_owned(),
            link,
        }),
        None => Ok(()),
    }
}

/// The two results of verifying one captured or provided package (freshness.md section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verification {
    /// What the stored object holds now.
    pub object: ObjectResult,
    /// What the package's origin gives now.
    pub origin: OriginResult,
}

/// The state of a package's stored object, against the digest the lock records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectResult {
    /// Its digest equals the recorded one.
    Verified,
    /// Its digest differs from the recorded one. This is an integrity failure.
    ContentChanged {
        /// The digest the object gives now.
        found: ContentDigest,
        /// Whether its `.project.json` still has the recorded version: the content changed but
        /// the version didn't. A manifest that can't be read or is invalid
        /// counts as a changed version.
        version_unchanged: bool,
    },
    /// The store holds no object for the recorded digest.
    Missing,
    /// The object breaks included-tree.md, so it has no digest. Holds the tree errors.
    Invalid(Vec<TreeError>),
}

impl ObjectResult {
    /// The name freshness.md section 5 gives this result.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::ContentChanged { .. } => "content-changed",
            Self::Missing => "missing",
            Self::Invalid { .. } => "invalid",
        }
    }
}

/// The state of a package's origin, against the digest the lock records. Only a path origin is
/// read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginResult {
    /// The path origin still gives the recorded digest, so a missing object can be captured
    /// again from it.
    SourceUnchanged,
    /// The path origin now gives another digest. The stored object is still good, and a refresh
    /// is available.
    SourceChanged {
        /// The digest the source gives now.
        found: ContentDigest,
    },
    /// The path origin holds no package: its `.project.json` is gone or is not a regular file.
    SourceMissing,
    /// The path origin holds a package that breaks included-tree.md, so it gives no digest.
    /// Holds the tree errors. A missing object can't be captured again from it.
    SourceInvalid(Vec<TreeError>),
    /// A Git commit or an archive. It is never read again.
    Immutable,
}

impl OriginResult {
    /// The name freshness.md section 5 gives this result.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::SourceUnchanged => "source-unchanged",
            Self::SourceChanged { .. } => "source-changed",
            Self::SourceMissing => "source-missing",
            Self::SourceInvalid { .. } => "source-invalid",
            Self::Immutable => "immutable",
        }
    }
}

/// Why verification couldn't be done. A finding about an object or a source is a result, not an
/// error: this is only for a store or a source that can't be read safely.
#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    /// The store couldn't be read, or one of its managed paths is a link.
    #[error("cannot verify a stored object")]
    Store(#[from] StoreError),
    /// A source path passes through a symbolic link (safety.md section 4). `link` is the
    /// beginning of `path`, up to and including the segment that is a link.
    #[error("{path} passes through symbolic link {link}")]
    PathThroughLink { path: String, link: String },
    /// A source directory or one of its files couldn't be read.
    #[error("cannot read {}", path.display())]
    Io { path: PathBuf, source: io::Error },
}

/// Verifies each captured and provided package the lock records (freshness.md section 5). It
/// reads the package's stored object from `store`, and its source when the origin is a path in
/// `workspace`. Live packages are skipped. The lock is never changed.
///
/// The results are keyed by root path, then by package IRI. Every closure of the lock has an
/// entry, which is empty when the closure has no captured or provided package. An object that
/// several closures share is read once, and so is a source, unless the closures record different
/// digests for it.
///
/// A changed, missing or invalid object or source is a result, not an error. The first store or
/// source that can't be read safely stops verification with an error.
pub fn verify_captured(
    workspace: &Path,
    store: &Path,
    lock: &Lock,
    limits: JsonLimits,
) -> Result<BTreeMap<String, BTreeMap<String, Verification>>, VerifyError> {
    let mut objects: BTreeMap<String, ObjectResult> = BTreeMap::new(); // by digest.sha256
    // By path and recorded SHA-256: two closures can record one path with different digests.
    let mut sources: BTreeMap<(String, String), OriginResult> = BTreeMap::new();
    let mut out = BTreeMap::new();

    for (root, closure) in lock.closures() {
        let mut results = BTreeMap::new();
        for (iri, package) in &closure.packages {
            let (origin, version, digest) = match package {
                Package::Captured {
                    origin,
                    version,
                    digest,
                    ..
                }
                | Package::Provided {
                    origin,
                    version,
                    digest,
                } => (origin, version, digest),
                Package::Live { .. } => continue,
            };

            let object = match objects.get(&digest.sha256) {
                Some(found) => found.clone(),
                None => {
                    let found = check_object(store, digest, version, limits)?;
                    objects.insert(digest.sha256.clone(), found.clone());
                    found
                }
            };

            let origin = match origin {
                ResolvedOrigin::Archive(_) | ResolvedOrigin::Git(_) => OriginResult::Immutable,
                ResolvedOrigin::Path(path) => {
                    let key = (path.clone(), digest.sha256.clone());
                    match sources.get(&key) {
                        Some(found) => found.clone(),
                        None => {
                            let found = check_source(workspace, path, digest, limits)?;
                            sources.insert(key, found.clone());
                            found
                        }
                    }
                }
            };

            results.insert(iri.clone(), Verification { object, origin });
        }
        out.insert(root.clone(), results);
    }
    Ok(out)
}

/// The state of the stored object for `digest`. When its content changed, its `.project.json` is
/// read to see whether it still has `version`.
fn check_object(
    store: &Path,
    digest: &ContentDigest,
    version: &str,
    limits: JsonLimits,
) -> Result<ObjectResult, VerifyError> {
    match verify_object(store, digest, limits)? {
        ObjectState::Verified => Ok(ObjectResult::Verified),
        ObjectState::Missing => Ok(ObjectResult::Missing),
        ObjectState::Invalid(tree_errors) => Ok(ObjectResult::Invalid(tree_errors)),
        ObjectState::ContentChanged { found } => {
            let path = object_path(store, digest)?;
            let version_unchanged =
                matches!(read_project(&path, limits), Ok(Some(m)) if m.version == version);
            Ok(ObjectResult::ContentChanged {
                found,
                version_unchanged,
            })
        }
    }
}

/// The state of the path source at `path`, against `digest`. A path through a link is an error.
/// A source without a regular `.project.json` is missing. Otherwise its included tree is read, and
/// its digest compared.
fn check_source(
    workspace: &Path,
    path: &str,
    digest: &ContentDigest,
    limits: JsonLimits,
) -> Result<OriginResult, VerifyError> {
    if let Some(link) = first_link(workspace, path) {
        return Err(VerifyError::PathThroughLink {
            path: path.to_owned(),
            link,
        });
    }

    let dir = workspace.join(path);
    match fs::symlink_metadata(dir.join(PROJECT_MANIFEST)) {
        Ok(metadata) if metadata.is_file() => match read_included_tree(&dir, limits) {
            Ok(tree) if tree.digest == *digest => Ok(OriginResult::SourceUnchanged),
            Ok(tree) => Ok(OriginResult::SourceChanged { found: tree.digest }),
            Err(IncludedTreeError::Invalid { errors, .. }) => {
                Ok(OriginResult::SourceInvalid(errors))
            }
            Err(IncludedTreeError::Io { path, source }) => Err(VerifyError::Io { path, source }),
        },
        _ => Ok(OriginResult::SourceMissing),
    }
}

/// The labels for a run with this sources file (freshness.md section 8): `mutable <root>` for
/// each listed root, and `mutable <iri>` for each live path binding, workspace or root, whether
/// or not anything uses it. Each label appears once, in byte order.
///
/// `local-substitution` labels need machine-local settings, which don't exist yet.
pub fn labels(sources: &SourcesFile) -> Vec<String> {
    let mut out = BTreeSet::<String>::new();
    out.extend(sources.roots.iter().map(|r| format!("mutable {r}")));

    let bindings = sources
        .bindings
        .iter()
        .chain(sources.root_bindings.iter().map(|r| &r.binding));
    out.extend(
        bindings
            .filter(|b| {
                matches!(
                    b.origin,
                    BindingOrigin::Path {
                        kind: PathKind::Live,
                        ..
                    }
                )
            })
            .map(|b| format!("mutable {}", b.iri)),
    );

    out.into_iter().collect()
}
