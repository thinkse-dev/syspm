//! Resolves a workspace's path bindings (docs/specs/sources.md section 6).
//!
//! Resolution reads the sources file, the provider-set descriptions it selects, and the projects
//! they point to. It produces one closure per listed root, or stops at the first error, checking
//! in the order section 6 gives. A closure holds what the lock will record for its root
//! (docs/specs/lock.md sections 2–6), including the digest of each captured package's included
//! tree.
//!
//! Every file it reads is held to the JSON limits of docs/specs/safety.md section 6, and each
//! closure to `maxPackages`. Each path it resolves is checked one segment at a time, refusing a
//! symbolic link in any segment (safety.md section 4).
//!
//! This module always resolves every listed root. Resolving only some of them would need the
//! other roots' closures from the existing lock, and this module doesn't read the lock.

use crate::included_tree::{IncludedTreeError, read_included_tree};
use crate::interchange::PROJECT_MANIFEST;
use crate::lock::Lock;
use crate::shared_formats::{JsonLimits, read_json_file};
use crate::sources::{
    Binding, BindingOrigin, ContentDigest, InvalidDocument, Override, PathKind, Provided,
    ProviderSetSelection, ReadFormatFileError, ResolvedOrigin, RootBinding, SourcesFile, UsedBy,
    read_provider_set, read_sources_file,
};
use crate::{
    ProjectManifest, ProviderSet, ReadManifestError, RootSelection, is_exact_constraint,
    read_manifest,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// The name of the sources file in a workspace (docs/specs/sources.md section 1).
pub(crate) const SOURCES_FILE: &str = ".project-sources.json";

/// The provisional default for `maxPackages` (docs/specs/safety.md section 6).
const DEFAULT_MAX_PACKAGES: usize = 10_000;

/// The result of resolving every listed root of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// One closure for each listed root, keyed by the root's path.
    pub(crate) closures: BTreeMap<String, Closure>,
    /// Each IRI that resolves to different packages in different closures, in UTF-8 order of the
    /// IRI (sources.md section 6).
    differences: Vec<Difference>,
}

/// The fields are read-only outside the crate, so a [`Lock`](crate::Lock) built from a
/// resolution is one that `resolve` made.
impl Resolution {
    /// One closure for each listed root, keyed by the root's path.
    pub fn closures(&self) -> &BTreeMap<String, Closure> {
        &self.closures
    }

    /// Each IRI that resolves to different packages in different closures, in UTF-8 order of the
    /// IRI (sources.md section 6).
    pub fn differences(&self) -> &[Difference] {
        &self.differences
    }
}

/// An IRI that two or more closures record as different packages (sources.md section 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// The IRI.
    pub iri: String,
    /// The packages recorded for it, at least two, in the order of the first root recording
    /// each.
    pub variants: Vec<Variant>,
}

/// One of the packages recorded for an IRI, and the closures that record it.
///
/// Two closures record the same package when it has the same kind, source, origin, version and
/// digest, and the same usages by resource and constraint (lock.md section 8). Results may
/// differ, since they depend on the versions each closure binds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// The package, as the first root recording it records it.
    pub package: Package,
    /// Each root whose closure records this package, with the input that chose it there.
    pub roots: BTreeMap<String, Choice>,
}

/// The input that chose a closure's package for an IRI. A difference always involves a root
/// binding or a root selection (sources.md section 2): where every closure uses the workspace's
/// inputs, they record the same package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The workspace binding for the IRI.
    WorkspaceBinding,
    /// The root's own binding for the IRI. It is in the closure's `bindings`.
    RootBinding,
    /// The workspace's provider-set selection.
    WorkspaceSelection,
    /// The root's own provider-set selection. It is the closure's `provider_set`.
    RootSelection,
}

/// The trees and packages one root reaches, and the inputs that chose them (lock.md section 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    /// The root's tree and each live package's tree, keyed by workspace path.
    pub trees: BTreeMap<String, Tree>,
    /// Every package the root reaches, keyed by usage IRI. Each IRI has exactly one package.
    pub packages: BTreeMap<String, Package>,
    /// The effective bindings the packages in this closure came from.
    pub bindings: Vec<Binding>,
    /// The overrides that apply to at least one usage in this closure, in sources-file order. The
    /// lock sorts them by `usedBy` and then `iri` when it is written (lock.md section 9).
    pub overrides: Vec<Override>,
    /// The root's effective provider-set selection.
    pub provider_set: Option<ProviderSetSelection>,
}

/// A live directory in a closure, either the root's or a live package's (lock.md section 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    /// The usages in the directory's `.project.json`, with duplicates removed.
    pub usages: Vec<Usage>,
    /// The version from `.project.json`. Set only when the directory is a live package in this
    /// closure.
    pub version: Option<String>,
}

/// One usage of a project and its result (lock.md section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// The IRI of the used project.
    pub resource: String,
    /// The constraint as written, if any.
    pub version_constraint: Option<String>,
    /// Whether the bound version meets the constraint.
    pub result: UsageResult,
}

/// Whether the version bound to a usage meets its constraint (docs/specs/package-identity.md
/// section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageResult {
    /// The constraint is exact, and the bound version equals it.
    Satisfied,
    /// The constraint is exact, the bound version differs, and an override accepts it.
    Overridden,
    /// The constraint is not exact, so syspm doesn't check it.
    Unsupported,
    /// The usage has no constraint.
    Unconstrained,
}

/// A package in a closure (lock.md section 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Package {
    /// From a live path binding, read in place every time. Its version and usages come from its
    /// tree.
    Live {
        /// The workspace path of the package's directory, which is also its key in
        /// [`Closure::trees`].
        path: String,
    },
    /// From a captured binding. Its content is fixed when it is captured.
    Captured {
        /// Where the content came from.
        origin: ResolvedOrigin,
        /// The version its `.project.json` declares.
        version: String,
        /// The usages in its `.project.json`, with duplicates removed.
        usages: Vec<Usage>,
        /// The `included-tree-v1` digest of its content.
        digest: ContentDigest,
    },
    /// From the root's provider set. Its usages are neither recorded nor followed (sources.md
    /// section 6).
    Provided {
        /// The origin given in the provider-set entry.
        origin: ResolvedOrigin,
        /// The version the entry declares.
        version: String,
        /// The content digest the entry declares.
        digest: ContentDigest,
    },
}

/// Why a resolution failed (sources.md section 6). When it fails, no lock may be written.
///
/// The variants are in the order of the steps in section 6. Each message says what failed and
/// names the file. The underlying cause is in [`std::error::Error::source`], not repeated in the
/// message.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// The sources file is not a regular file, or could not be read.
    #[error("cannot read sources file {}", path.display())]
    UnreadableSources { path: PathBuf, source: io::Error },
    /// The sources file was read but is not a valid `project-sources-v1` document.
    #[error("invalid sources file {}", path.display())]
    InvalidSources {
        path: PathBuf,
        source: InvalidDocument,
    },
    /// A selected provider-set description does not exist, or is not a regular file.
    #[error("provider-set description {} is missing or not a regular file", path.display())]
    ProviderSetMissing { path: PathBuf, source: io::Error },
    /// A selected provider-set description doesn't have the SHA-256 the selection gives.
    #[error(
        "provider-set description {} has SHA-256 {actual}, not the selected {expected}",
        path.display()
    )]
    ProviderSetSha256Mismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    /// A selected provider-set description is not a valid `provider-set-v1` document.
    #[error("invalid provider-set description {}", path.display())]
    InvalidProviderSet {
        path: PathBuf,
        source: InvalidDocument,
    },
    /// A selected provider-set description exists but could not be read.
    #[error("cannot read provider-set description {}", path.display())]
    UnreadableProviderSet { path: PathBuf, source: io::Error },
    /// A provider-set entry's content can't be obtained. That means a Git or archive origin,
    /// which can't be read yet, a path that holds no project, or content whose included tree
    /// can't be read or breaks included-tree.md. `source` is the tree error in that last case,
    /// and `None` otherwise.
    #[error(
        "cannot obtain the content of {iri} in provider-set description {}",
        path.display()
    )]
    ProviderSetContentUnavailable {
        path: PathBuf,
        iri: String,
        source: Option<IncludedTreeError>,
    },
    /// A provider-set entry's project manifest could not be read, or is invalid.
    #[error(
        "invalid project manifest for {iri} in provider-set description {}",
        path.display()
    )]
    ProviderSetContentInvalid {
        path: PathBuf,
        iri: String,
        source: ReadManifestError,
    },
    /// A provider-set entry's version doesn't match what the entry declares.
    #[error(
        "{iri} in provider-set description {} declares version {declared}, and its content has \
         {found}",
        path.display()
    )]
    ProviderSetVersionMismatch {
        path: PathBuf,
        iri: String,
        declared: String,
        found: String,
    },
    /// A provider-set entry's content doesn't have the digest the entry declares.
    #[error(
        "{iri} in provider-set description {} declares digest {}, and its content has {}",
        path.display(),
        declared.sha256,
        found.sha256
    )]
    ProviderSetDigestMismatch {
        path: PathBuf,
        iri: String,
        declared: Box<ContentDigest>,
        found: Box<ContentDigest>,
    },
    /// A provided project uses an IRI its provider set does not provide.
    #[error(
        "{iri} in provider-set description {} uses {resource}, which the set does not provide",
        path.display()
    )]
    ProviderSetNotClosed {
        path: PathBuf,
        iri: String,
        resource: String,
    },
    /// A listed root both binds an IRI and gets it from its provider set.
    #[error(
        "{iri} is bound, and also provided by {} for root {root}",
        path.display()
    )]
    AmbiguousIri {
        root: String,
        iri: String,
        path: PathBuf,
    },
    /// A listed root has no project manifest, or its manifest could not be read or is invalid.
    #[error("invalid project manifest for root {root}")]
    InvalidRootManifest {
        root: String,
        source: ReadManifestError,
    },
    /// The walk from a root reached an IRI with no effective binding and no provider-set entry.
    ///
    /// In this variant and the next four, `via` is the path from the root to `iri`: the packages
    /// the walk went through, in order. The root uses the first, each uses the next, and the last
    /// uses `iri`. It is empty when the root uses `iri` itself.
    #[error(
        "{iri}, reached from root {root}{}, has no binding and no provider-set entry",
        through(via)
    )]
    UnboundIri {
        root: String,
        iri: String,
        via: Vec<String>,
    },
    /// The walk from a root reached a live binding whose directory holds no project.
    #[error(
        "{}, the live binding of {iri}, reached from root {root}{}, holds no project",
        path.display(),
        through(via)
    )]
    LivePackageMissing {
        root: String,
        iri: String,
        via: Vec<String>,
        path: PathBuf,
    },
    /// The walk from a root reached a binding whose content can't be obtained. That means a Git
    /// or archive origin, which can't be read yet, a captured path with no project, or captured
    /// content whose included tree can't be read or breaks included-tree.md. `source` is the tree
    /// error in that last case, and `None` otherwise.
    #[error(
        "cannot obtain the content of {iri}, reached from root {root}{}",
        through(via)
    )]
    UnavailableOrigin {
        root: String,
        iri: String,
        via: Vec<String>,
        source: Option<IncludedTreeError>,
    },
    /// Offline, the walk from a root reached a Git or archive binding that the kept lock doesn't
    /// pin, so its content would have to be fetched (modes.md section 2).
    #[error(
        "the content of {iri}, reached from root {root}{}, needs the network",
        through(via)
    )]
    NetworkRequired {
        root: String,
        iri: String,
        via: Vec<String>,
    },
    /// The walk from a root reached a bound package whose project manifest could not be read, or
    /// is invalid.
    #[error(
        "invalid project manifest for {iri}, reached from root {root}{}",
        through(via)
    )]
    InvalidPackageManifest {
        root: String,
        iri: String,
        via: Vec<String>,
        source: ReadManifestError,
    },
    /// A selection, an entry's path origin, a root, or a live or captured binding's path passes
    /// through a symbolic link (safety.md section 4). It is reported in the step that first
    /// resolves the path. `path` is as written, and `link` is its beginning, up to and including
    /// the segment that is a link, which is what has to change.
    #[error("{path} passes through symbolic link {link}")]
    PathThroughLink { path: String, link: String },
    /// The closure of `root` would record more than `limit` packages, provided ones included
    /// (safety.md section 6). It is a step 5 failure, met in the order of traversal.
    #[error("closure of root {root} has more than {limit} packages")]
    MaxPackages { root: String, limit: usize },
    /// A usage has an exact constraint that the version its root binds doesn't meet, and no
    /// override accepts it. Boxed, because its details are the largest of any variant.
    #[error("{0}")]
    VersionMismatch(Box<VersionMismatch>),
    /// Packages in the closure of `root` form a cycle, or a package uses itself. `packages` lists
    /// every package on any cycle in the closure, sorted. `cycles` has one cycle for each
    /// strongly connected component that is a cycle, in the order of their entries' IRIs.
    #[error("packages {} of root {root} form a cycle: {}", packages.join(", "), list_cycles(cycles))]
    PackageCycle {
        root: String,
        packages: Vec<String>,
        cycles: Vec<Cycle>,
    },
    /// An override applies in no root's closure. `overrides` lists every unused one, in
    /// sources-file order.
    #[error("overrides that apply in no closure: {}", list_overrides(overrides))]
    UnusedOverride { overrides: Vec<Override> },
    /// A root binding's IRI is no live or captured package in its root's closure. `bindings`
    /// lists every unused one, in sources-file order.
    #[error(
        "root bindings nothing in their root's closure uses: {}",
        list_bindings(bindings)
    )]
    UnusedRootBinding { bindings: Vec<RootBinding> },
}

impl ResolveError {
    /// The error code from sources.md section 6.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnreadableSources { .. } => "unreadable-sources",
            Self::InvalidSources { .. } => "invalid-sources",
            Self::ProviderSetMissing { .. } => "provider-set-missing",
            Self::ProviderSetSha256Mismatch { .. } => "provider-set-sha256-mismatch",
            Self::InvalidProviderSet { .. } => "invalid-provider-set",
            Self::UnreadableProviderSet { .. } => "unreadable-provider-set",
            Self::ProviderSetContentUnavailable { .. } => "provider-set-content-unavailable",
            Self::ProviderSetContentInvalid { .. } => "provider-set-content-invalid",
            Self::ProviderSetVersionMismatch { .. } | Self::ProviderSetDigestMismatch { .. } => {
                "provider-set-content-mismatch"
            }
            Self::ProviderSetNotClosed { .. } => "provider-set-not-closed",
            Self::AmbiguousIri { .. } => "ambiguous-iri",
            Self::InvalidRootManifest { .. } => "invalid-root-manifest",
            Self::UnboundIri { .. } => "unbound-iri",
            Self::LivePackageMissing { .. } => "live-package-missing",
            Self::UnavailableOrigin { .. } => "unavailable-origin",
            Self::NetworkRequired { .. } => "network-required",
            Self::InvalidPackageManifest { .. } => "invalid-package-manifest",
            Self::PathThroughLink { .. } => "path-through-link",
            Self::MaxPackages { .. } => "resource-limit:maxPackages",
            Self::VersionMismatch(_) => "version-mismatch",
            Self::PackageCycle { .. } => "package-cycle",
            Self::UnusedOverride { .. } => "unused-override",
            Self::UnusedRootBinding { .. } => "unused-root-binding",
        }
    }
}

/// The details of a [`ResolveError::VersionMismatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionMismatch {
    /// The root whose closure has the mismatch.
    pub root: String,
    /// Whose usage list it's in: a tree's path, or a captured package's IRI.
    pub owner: String,
    /// The path from the root to the owner, as for [`ResolveError::UnboundIri`], ending with the
    /// package that owns the list. Empty when the list is the root's own tree. When several live
    /// packages share the tree, it goes through the one with the shortest path, the first by IRI
    /// among equals.
    pub via: Vec<String>,
    /// The used IRI.
    pub iri: String,
    /// The constraint as written.
    pub constraint: String,
    /// The version the root binds for `iri`.
    pub bound: String,
    /// What chose the version bound to `iri`.
    pub chosen_by: Choice,
    /// Every usage of `iri` in the closure: trees in path order, then captured packages in IRI
    /// order. The usage at fault is among them.
    pub requirements: Vec<UsageRequirement>,
}

impl fmt::Display for VersionMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            root,
            owner,
            via,
            iri,
            constraint,
            bound,
            ..
        } = self;
        write!(
            f,
            "{owner} uses {iri} at {constraint}, and root {root} binds {bound}"
        )?;
        if !via.is_empty() {
            write!(f, " (root {root} reaches it{})", through(via))?;
        }
        Ok(())
    }
}

/// A usage of the mismatched IRI, for [`VersionMismatch::requirements`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRequirement {
    /// Whose usage list it's in: a tree's path, or a captured package's IRI, as for
    /// [`VersionMismatch::owner`].
    pub owner: String,
    /// The path from the root to the owner, as for [`VersionMismatch::via`].
    pub via: Vec<String>,
    /// The constraint as written, if any.
    pub version_constraint: Option<String>,
    /// The usage's result, or `None` when the bound version doesn't meet it.
    pub result: Option<UsageResult>,
}

/// One cycle of a package-cycle error, from its entry (sources.md section 6, Diagnostics). The
/// entry is the member of its component with the shortest path from the root, the first by IRI
/// among equals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cycle {
    /// The packages between the root and the entry, as for a walk error. Empty when the root
    /// uses the entry itself.
    pub via: Vec<String>,
    /// The way around, from the entry. Each package uses the next, and the last uses the entry.
    /// It is a shortest way, and the first compared usage by usage among equals. A package that
    /// uses itself is a way of one.
    pub path: Vec<String>,
}

/// The resource limits of docs/specs/safety.md section 6 that resolution applies. The default
/// is the provisional default of each.
#[derive(Debug, Clone, Copy)]
pub struct ResolveLimits {
    /// The limits for every JSON file resolution reads: the sources file, provider-set
    /// descriptions and `.project.json` files.
    pub json: JsonLimits,
    /// `maxPackages`: the most packages one closure may record, provided ones included.
    pub max_packages: usize,
}

impl Default for ResolveLimits {
    fn default() -> Self {
        Self {
            json: JsonLimits::default(),
            max_packages: DEFAULT_MAX_PACKAGES,
        }
    }
}

/// The packages between a root and a failure, for an error message: " through a -> b", or nothing
/// when there are none.
fn through(via: &[String]) -> String {
    if via.is_empty() {
        String::new()
    } else {
        format!(" through {}", via.join(" -> "))
    }
}

/// Each of `cycles` for an error message, as its way around and back to the entry:
/// "a -> b -> a", separated by "; ".
fn list_cycles(cycles: &[Cycle]) -> String {
    cycles
        .iter()
        .map(|cycle| {
            let mut way = cycle.path.clone();
            way.extend(cycle.path.first().cloned());
            way.join(" -> ")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Lists overrides for an error message, as "iri for owner" joined by commas.
fn list_overrides(overrides: &[Override]) -> String {
    overrides
        .iter()
        .map(|o| format!("{} for {}", o.iri, o.used_by))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Lists root bindings for an error message, as "iri for root path" joined by commas.
fn list_bindings(bindings: &[RootBinding]) -> String {
    bindings
        .iter()
        .map(|rb| format!("{} for root {}", rb.binding.iri, rb.root))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolves every listed root of the workspace at `workspace`. Every file it reads is held to
/// `limits.json`, and each closure to `limits.max_packages`.
///
/// It runs all eight steps of sources.md section 6: the sources file, the provider-set
/// descriptions, entries, ambiguity, the walk, results, cycles and unused inputs. Each step runs
/// for every root before the next one starts.
pub fn resolve(workspace: &Path, limits: ResolveLimits) -> Result<Resolution, ResolveError> {
    resolve_with(workspace, limits, &Plan::default()).map(|(resolution, _)| resolution)
}

/// What a resolution keeps from an earlier lock, and which roots it resolves (modes.md section
/// 5). The default plan resolves every listed root from scratch.
#[derive(Debug, Default)]
pub(crate) struct Plan<'a> {
    /// The roots to resolve, each a listed root. `None` resolves every listed root.
    pub(crate) roots: Option<&'a [String]>,
    /// The lock to resolve against. Its captured packages are pinned, its provider-set
    /// selections are kept, and its closures of listed roots that aren't resolved are kept.
    pub(crate) kept: Option<&'a Lock>,
    /// IRIs whose captured packages aren't pinned, so they are read again (update).
    pub(crate) unpinned: BTreeSet<String>,
    /// Whether the network may not be used. A Git or archive binding that isn't pinned is then
    /// `network-required`.
    pub(crate) offline: bool,
}

/// A captured path package that a resolution read from its origin rather than took from a pin.
/// Its content is what the run captures into the store (modes.md section 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Read {
    /// The package's IRI.
    pub(crate) iri: String,
    /// The workspace path it was read from.
    pub(crate) path: String,
    /// The digest of its included tree.
    pub(crate) digest: ContentDigest,
}

/// The captured packages of a kept lock, by IRI, each with the binding its closure recorded and
/// in the walk's form: its recorded usages as declared, since step 6 works out their results
/// again. The same binding gives the same package, so a package is taken from here only when the
/// IRI's effective binding equals a recorded one.
type Pins = BTreeMap<String, Vec<(Binding, WalkPackage)>>;

/// The pins of `kept`: every captured package whose IRI isn't in `unpinned`, keyed by IRI and
/// the binding its closure recorded. A valid lock records one package for each binding, however
/// many closures record it (`inconsistent-closures`, lock.md section 8), so each key is kept once.
fn pins_from(kept: &Lock, unpinned: &BTreeSet<String>) -> Pins {
    let mut pins = Pins::new();
    for closure in kept.closures().values() {
        for binding in &closure.bindings {
            let Some(Package::Captured {
                origin,
                version,
                usages,
                digest,
            }) = closure.packages.get(&binding.iri)
            else {
                continue;
            };
            if unpinned.contains(&binding.iri) {
                continue;
            }
            let package = WalkPackage::Captured {
                origin: origin.clone(),
                version: version.clone(),
                usages: usages
                    .iter()
                    .map(|u| DeclaredUsage {
                        resource: u.resource.clone(),
                        version_constraint: u.version_constraint.clone(),
                    })
                    .collect(),
                digest: digest.clone(),
            };
            let recorded = pins.entry(binding.iri.clone()).or_default();
            if !recorded.iter().any(|(b, _)| b == binding) {
                recorded.push((binding.clone(), package));
            }
        }
    }
    pins
}

/// Resolves the workspace at `workspace` by `plan`, as [`resolve`] does for the default plan.
///
/// Every step reads the workspace as it is now, with these differences (modes.md section 5):
///
/// - a captured package that `plan.kept` records under the IRI's current effective binding is
///   pinned. The walk takes its origin, version, digest and usages from the lock, follows the
///   usages, and doesn't read the origin. Step 6 works out the usages' results again;
/// - step 2 reads every description, but step 3 skips a selection that `plan.kept` records;
/// - steps 5 to 7 run for the selected roots only. A listed root that isn't selected keeps its
///   closure from `plan.kept`, if it has one, and a root no longer listed gets none;
/// - step 8 counts the overrides of every closure, kept ones included, but checks only the
///   selected roots' root bindings.
///
/// It also returns each captured path package read from its origin, each (IRI, path) once, in
/// that order.
pub(crate) fn resolve_with(
    workspace: &Path,
    limits: ResolveLimits,
    plan: &Plan,
) -> Result<(Resolution, Vec<Read>), ResolveError> {
    let sources = read_sources_file(&workspace.join(SOURCES_FILE), limits.json).map_err(
        |error| match error {
            ReadFormatFileError::Invalid { path, source } => {
                ResolveError::InvalidSources { path, source }
            }
            ReadFormatFileError::Io { path, source } => {
                ResolveError::UnreadableSources { path, source }
            }
        },
    )?;

    let kept_selections: Vec<&ProviderSetSelection> = plan
        .kept
        .into_iter()
        .flat_map(|lock| lock.closures().values())
        .filter_map(|closure| closure.provider_set.as_ref())
        .collect();
    let selections = selections(&sources);
    let sets = selections
        .iter()
        .map(|selection| read_description(workspace, selection, limits.json))
        .collect::<Result<Vec<ProviderSet>, ResolveError>>()?; // step 2: every description first
    for (selection, set) in selections.iter().zip(&sets) {
        if !kept_selections.contains(selection) {
            check_entries(workspace, selection, set, limits.json)?; // step 3: then their entries
        }
    }

    check_ambiguity(workspace, &sources, &selections, &sets)?; // step 4

    let listed = listed_roots(&sources);
    let selected: Vec<&str> = match plan.roots {
        Some(roots) => listed
            .iter()
            .copied()
            .filter(|root| roots.iter().any(|r| r == root))
            .collect(),
        None => listed.clone(),
    };
    let pins = plan
        .kept
        .map(|lock| pins_from(lock, &plan.unpinned))
        .unwrap_or_default();

    // Step 5. Every root is walked before any results are checked, because step 6 needs all
    // the walks.
    let mut walks: BTreeMap<&str, Walk> = BTreeMap::new();
    for &root in &selected {
        let set = provider_set_for(&sources, &selections, &sets, root).map(|(_, set)| set);
        let found = walk(workspace, &sources, set, root, &pins, plan.offline, limits)?;
        walks.insert(root, found);
    }

    // Step 6. Roots go in UTF-8 order, so a mismatch is reported in the first root that has one.
    let mut closures = BTreeMap::new();
    for (&root, walk) in &walks {
        closures.insert(root.to_owned(), closure_of(&sources, root, walk)?);
    }

    // Step 7, only once every root's results are checked.
    // Both maps are in root order, so each closure meets its own walk.
    for ((root, closure), walk) in closures.iter().zip(walks.values()) {
        check_cycles(root, closure, &walk.reached_from)?;
    }

    // Listed roots that aren't resolved keep their closures. Roots no longer listed lose theirs.
    if let Some(kept) = plan.kept {
        for &root in &listed {
            if let (false, Some(closure)) = (walks.contains_key(root), kept.closures().get(root)) {
                closures.insert(root.to_owned(), closure.clone());
            }
        }
    }

    // Step 8. Unused overrides are reported before unused root bindings.
    check_unused_overrides(&sources.overrides, &closures)?;
    let resolved: Vec<RootBinding> = sources
        .root_bindings
        .iter()
        .filter(|rb| walks.contains_key(rb.root.as_str()))
        .cloned()
        .collect();
    check_unused_root_bindings(&resolved, &closures)?;

    let mut read: Vec<Read> = walks.into_values().flat_map(|walk| walk.read).collect();
    read.sort_by(|a, b| (&a.iri, &a.path).cmp(&(&b.iri, &b.path)));
    read.dedup_by(|a, b| a.iri == b.iri && a.path == b.path);

    let differences = differences(&sources, &closures);
    Ok((
        Resolution {
            closures,
            differences,
        },
        read,
    ))
}

/// The listed roots in UTF-8 byte order, which is the order section 6 checks them in.
fn listed_roots(sources: &SourcesFile) -> Vec<&str> {
    let mut roots: Vec<&str> = sources.roots.iter().map(String::as_str).collect();
    roots.sort();
    roots
}

// ---- Steps 2 and 3: the provider-set descriptions

/// Every provider-set selection in the sources file, without duplicates, in the order section 6
/// checks them. The workspace's selection comes first, then each root's, sorted by root.
///
/// This is an assumption: section 6 says it checks "each distinct effective selection", but this
/// returns every selection the file makes. The two differ only when every listed root has its
/// own entry in `rootProviderSets`. Then the workspace's selection applies to no root, and it is
/// still checked.
fn selections(sources: &SourcesFile) -> Vec<&ProviderSetSelection> {
    let mut out: Vec<&ProviderSetSelection> = Vec::new();

    if let Some(provider_set) = &sources.provider_set {
        out.push(provider_set);
    }

    let mut root_provider_sets: Vec<&RootSelection> = sources.root_provider_sets.iter().collect();
    root_provider_sets.sort_by(|a, b| a.root.cmp(&b.root));
    for root_provider in root_provider_sets {
        if let Some(selection) = &root_provider.provider_set
            && !out.contains(&selection)
        {
            out.push(selection);
        }
    }

    out
}

/// Step 2 for one selection. Checks that the description exists, has the selected SHA-256, and
/// is a valid `provider-set-v1` document.
///
/// A description larger than `maxJsonBytes` isn't hashed, because only part of it is read. The
/// reader reports it as `invalid-provider-set` with `resource-limit:maxJsonBytes`. This is an
/// assumption: the specification doesn't say which of the two checks comes first.
fn read_description(
    workspace: &Path,
    selection: &ProviderSetSelection,
    limits: JsonLimits,
) -> Result<ProviderSet, ResolveError> {
    check_no_link(workspace, &selection.path)?;
    let path = workspace.join(&selection.path);
    let bytes = match read_json_file(&path, limits) {
        Ok(bytes) => bytes,
        Err(source) if matches!(source.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
            return Err(ResolveError::ProviderSetMissing { path, source });
        }
        Err(source) => return Err(ResolveError::UnreadableProviderSet { path, source }),
    };
    if bytes.len() <= limits.max_bytes {
        let actual: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if actual != selection.sha256 {
            return Err(ResolveError::ProviderSetSha256Mismatch {
                path,
                expected: selection.sha256.clone(),
                actual,
            });
        }
    }
    read_provider_set(&bytes, limits)
        .map_err(|source| ResolveError::InvalidProviderSet { path, source })
}

/// Step 3 for one description. Checks every entry in array order, whether anything uses it or
/// not. For a path entry, the manifest is read first and then the included tree. The tree's
/// digest must be the declared one, the manifest's version must be the declared one, and every
/// usage in the manifest must name an IRI the set provides. Git and archive entries can't be read
/// yet, so they fail with `provider-set-content-unavailable`, as does a path that holds no project
/// or a tree that can't be read or breaks included-tree.md.
fn check_entries(
    workspace: &Path,
    selection: &ProviderSetSelection,
    set: &ProviderSet,
    limits: JsonLimits,
) -> Result<(), ResolveError> {
    let description = workspace.join(&selection.path);
    let provided: BTreeSet<&str> = set.provides.iter().map(|p| p.iri.as_str()).collect();
    for entry in &set.provides {
        let ResolvedOrigin::Path(path) = &entry.origin else {
            return Err(ResolveError::ProviderSetContentUnavailable {
                path: description,
                iri: entry.iri.clone(),
                source: None,
            });
        };
        check_no_link(workspace, path)?;
        let manifest = match read_project(&workspace.join(path), limits) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => {
                return Err(ResolveError::ProviderSetContentUnavailable {
                    path: description,
                    iri: entry.iri.clone(),
                    source: None,
                });
            }
            Err(source) => {
                return Err(ResolveError::ProviderSetContentInvalid {
                    path: description,
                    iri: entry.iri.clone(),
                    source,
                });
            }
        };
        let tree = match read_included_tree(&workspace.join(path), limits) {
            Ok(tree) => tree,
            Err(error) => {
                return Err(ResolveError::ProviderSetContentUnavailable {
                    path: description,
                    iri: entry.iri.clone(),
                    source: Some(error),
                });
            }
        };
        if tree.digest != entry.digest {
            return Err(ResolveError::ProviderSetDigestMismatch {
                path: description,
                iri: entry.iri.clone(),
                declared: Box::new(entry.digest.clone()),
                found: Box::new(tree.digest),
            });
        }
        if manifest.version != entry.version {
            return Err(ResolveError::ProviderSetVersionMismatch {
                path: description,
                iri: entry.iri.clone(),
                declared: entry.version.clone(),
                found: manifest.version,
            });
        }
        if let Some(usage) = manifest
            .usage
            .iter()
            .find(|u| !provided.contains(u.resource.as_str()))
        {
            return Err(ResolveError::ProviderSetNotClosed {
                path: description,
                iri: entry.iri.clone(),
                resource: usage.resource.clone(),
            });
        }
    }

    Ok(())
}

// ---- A root's effective inputs (sources.md sections 2 and 4)

/// The provider-set selection that applies to `root`. A root's own entry in `rootProviderSets`
/// wins, even when it is `null`. Otherwise the workspace's selection applies.
pub(crate) fn effective_selection<'a>(
    sources: &'a SourcesFile,
    root: &str,
) -> Option<&'a ProviderSetSelection> {
    match sources.root_provider_sets.iter().find(|s| s.root == root) {
        Some(entry) => entry.provider_set.as_ref(),
        None => sources.provider_set.as_ref(),
    }
}

/// The effective selection for `root` and its description, or `None` if the root has no
/// provider set. `sets[i]` is the description read for `selections[i]`.
fn provider_set_for<'a>(
    sources: &'a SourcesFile,
    selections: &[&ProviderSetSelection],
    sets: &'a [ProviderSet],
    root: &str,
) -> Option<(&'a ProviderSetSelection, &'a ProviderSet)> {
    let selection = effective_selection(sources, root)?;
    // Always found, since `selections` holds every selection in the file.
    let (_, set) = selections
        .iter()
        .zip(sets)
        .find(|(candidate, _)| **candidate == selection)?;
    Some((selection, set))
}

/// The effective binding of each IRI for `root`. A root binding replaces the workspace binding
/// for the same IRI.
pub(crate) fn effective_bindings<'a>(
    sources: &'a SourcesFile,
    root: &str,
) -> BTreeMap<&'a str, &'a Binding> {
    let mut bindings: BTreeMap<&str, &Binding> = sources
        .bindings
        .iter()
        .map(|binding| (binding.iri.as_str(), binding))
        .collect();
    for root_binding in sources.root_bindings.iter().filter(|rb| rb.root == root) {
        bindings.insert(root_binding.binding.iri.as_str(), &root_binding.binding);
    }
    bindings
}

// ---- Step 4: ambiguity

/// Step 4. For each listed root, in UTF-8 byte order, checks that no binding the root sees names
/// an IRI its provider set also provides. A binding the root sees is a workspace binding or one of
/// its own root bindings. It counts even if nothing uses the IRI.
///
/// The first conflict is reported, looking at workspace bindings first and then root bindings,
/// each in array order. This order is an assumption: the specification only orders the roots.
fn check_ambiguity(
    workspace: &Path,
    sources: &SourcesFile,
    selections: &[&ProviderSetSelection],
    sets: &[ProviderSet],
) -> Result<(), ResolveError> {
    for root in listed_roots(sources) {
        let Some((selection, set)) = provider_set_for(sources, selections, sets, root) else {
            continue;
        };
        let provided: BTreeSet<&str> = set.provides.iter().map(|p| p.iri.as_str()).collect();
        let workspace_iris = sources.bindings.iter().map(|b| &b.iri);
        let root_iris = sources
            .root_bindings
            .iter()
            .filter(|rb| rb.root == root)
            .map(|rb| &rb.binding.iri);
        if let Some(iri) = workspace_iris
            .chain(root_iris)
            .find(|iri| provided.contains(iri.as_str()))
        {
            return Err(ResolveError::AmbiguousIri {
                root: root.to_owned(),
                iri: iri.clone(),
                path: workspace.join(&selection.path),
            });
        }
    }
    Ok(())
}

// ---- Step 5: the walk

// The walk records what it finds before step 6 works out each usage's result, which can only
// happen once every root is walked. These types mirror `Tree` and `Package`, with a
// `DeclaredUsage` where those have a `Usage`.

/// A usage as written in its manifest, before step 6 gives it a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaredUsage {
    /// The IRI of the used project.
    pub(crate) resource: String,
    /// The constraint as written, if any.
    pub(crate) version_constraint: Option<String>,
}

/// Everything the walk from one root reached.
#[derive(Debug)]
struct Walk {
    /// The root's tree and each live package's tree, keyed by workspace path.
    trees: BTreeMap<String, WalkTree>,
    /// Every package reached, keyed by usage IRI.
    packages: BTreeMap<String, WalkPackage>,
    /// For each package reached, the package whose usage the walk followed to it first, or
    /// `None` if that was a usage of the root. Following these back gives a shortest path from
    /// the root, since the walk is breadth first.
    reached_from: BTreeMap<String, Option<String>>,
    /// Each captured path package read from its origin, in the order the walk read them.
    read: Vec<Read>,
}

/// The path from the root to a usage of `from`'s list: the packages the walk went through to
/// reach `from`, then `from` itself. Empty when `from` is `None`, the root.
fn via(reached_from: &BTreeMap<String, Option<String>>, from: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut next = from;
    // Every entry was reached from one recorded before it, so this ends at the root.
    while let Some(iri) = next {
        out.push(iri.to_owned());
        next = reached_from.get(iri).and_then(Option::as_deref);
    }
    out.reverse();
    out
}

/// A [`Tree`] before results.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WalkTree {
    /// The usages in the directory's `.project.json`, with duplicates removed.
    usages: Vec<DeclaredUsage>,
    /// The version from `.project.json`. Set only when the directory is a live package.
    version: Option<String>,
}

/// A [`Package`] before results.
#[derive(Debug, Clone, PartialEq, Eq)]
enum WalkPackage {
    Live {
        path: String,
    },
    Captured {
        origin: ResolvedOrigin,
        version: String,
        usages: Vec<DeclaredUsage>,
        digest: ContentDigest,
    },
    Provided {
        origin: ResolvedOrigin,
        version: String,
        digest: ContentDigest,
    },
}

/// Step 5 for one root. Finds every package reachable from the root's usages, using its
/// effective bindings and its provider set, if it has one.
///
/// The walk is breadth first and follows each manifest's usages in order. That order decides
/// which error comes first, and the shared test vectors expect it. Each IRI is looked up once.
/// If `set` provides it, the entry is used and its usages aren't followed. Otherwise its
/// effective binding is used: a live path records a tree, and a captured path records its
/// usages and the digest of its included tree, all read in place. The tree is read after the
/// manifest, and a tree that can't be read or breaks included-tree.md is `unavailable-origin`
/// (sources.md section 6). Git and archive origins can't be read yet, so they fail with
/// `unavailable-origin`.
///
/// If a live package's path is the root's own path, the root's tree gets the package's version.
/// Paths are compared as plain strings. That assumes the path rules in shared-formats.md give
/// each directory only one spelling.
///
/// A binding that isn't live, and that `pins` records for its IRI, gives the pinned package
/// without reading its origin, even a Git or archive one. Its recorded usages are followed. A Git
/// or archive binding that isn't pinned is `network-required` when `offline`.
fn walk(
    workspace: &Path,
    sources: &SourcesFile,
    set: Option<&ProviderSet>,
    root: &str,
    pins: &Pins,
    offline: bool,
    limits: ResolveLimits,
) -> Result<Walk, ResolveError> {
    let bindings = effective_bindings(sources, root);
    let provided: BTreeMap<&str, &Provided> = set
        .map(|set| set.provides.iter().map(|p| (p.iri.as_str(), p)).collect())
        .unwrap_or_default();

    check_no_link(workspace, root)?;
    // A root must have a manifest. `read_project` treats a missing one as "no project", so it
    // isn't used here.
    let root_manifest = read_manifest(&workspace.join(root).join(PROJECT_MANIFEST), limits.json)
        .map_err(|source| ResolveError::InvalidRootManifest {
            root: root.to_owned(),
            source,
        })?;
    let usages = declared_usages(&root_manifest);
    // Each entry is an IRI to look up and the package whose usage named it, `None` for the root.
    let mut queue: VecDeque<(String, Option<String>)> =
        usages.iter().map(|u| (u.resource.clone(), None)).collect();
    let mut trees = BTreeMap::from([(
        root.to_owned(),
        WalkTree {
            usages,
            version: None,
        },
    )]);
    let mut packages = BTreeMap::new();
    let mut reached_from = BTreeMap::new();
    let mut read = Vec::new();

    while let Some((iri, from)) = queue.pop_front() {
        if packages.contains_key(&iri) {
            continue;
        }
        // Only computed on the way to an error.
        let path_to =
            |reached_from: &BTreeMap<String, Option<String>>| via(reached_from, from.as_deref());

        if let Some(entry) = provided.get(iri.as_str()) {
            let package = WalkPackage::Provided {
                origin: entry.origin.clone(),
                version: entry.version.clone(),
                digest: entry.digest.clone(),
            };
            reached_from.insert(iri.clone(), from);
            // A provided package's usages aren't followed.
            insert_package(&mut packages, iri, package, root, limits.max_packages)?;
            continue;
        }

        let Some(binding) = bindings.get(iri.as_str()) else {
            return Err(ResolveError::UnboundIri {
                root: root.to_owned(),
                iri,
                via: path_to(&reached_from),
            });
        };
        let live = matches!(
            binding.origin,
            BindingOrigin::Path {
                kind: PathKind::Live,
                ..
            }
        );
        let pinned = pins
            .get(&iri)
            .and_then(|recorded| recorded.iter().find(|(b, _)| b == *binding));
        if let (false, Some((_, pinned))) = (live, pinned) {
            if let WalkPackage::Captured { usages, .. } = pinned {
                queue.extend(
                    usages
                        .iter()
                        .map(|u| (u.resource.clone(), Some(iri.clone()))),
                );
            }
            reached_from.insert(iri.clone(), from);
            insert_package(
                &mut packages,
                iri,
                pinned.clone(),
                root,
                limits.max_packages,
            )?;
            continue;
        }
        let BindingOrigin::Path { path, kind } = &binding.origin else {
            // A Git or archive origin.
            let via = path_to(&reached_from);
            let root = root.to_owned();
            return Err(if offline {
                ResolveError::NetworkRequired { root, iri, via }
            } else {
                ResolveError::UnavailableOrigin {
                    root,
                    iri,
                    via,
                    source: None,
                }
            });
        };
        check_no_link(workspace, path)?;
        let manifest = match read_project(&workspace.join(path), limits.json) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => {
                return Err(match kind {
                    PathKind::Live => ResolveError::LivePackageMissing {
                        root: root.to_owned(),
                        iri,
                        via: path_to(&reached_from),
                        path: workspace.join(path),
                    },
                    PathKind::Captured => ResolveError::UnavailableOrigin {
                        root: root.to_owned(),
                        iri,
                        via: path_to(&reached_from),
                        source: None,
                    },
                });
            }
            Err(source) => {
                return Err(ResolveError::InvalidPackageManifest {
                    root: root.to_owned(),
                    iri,
                    via: path_to(&reached_from),
                    source,
                });
            }
        };

        let usages = declared_usages(&manifest);
        queue.extend(
            usages
                .iter()
                .map(|u| (u.resource.clone(), Some(iri.clone()))),
        );
        let package = match kind {
            PathKind::Live => {
                // If this is the root's own tree, keep its entry and just add the version.
                trees
                    .entry(path.clone())
                    .or_insert(WalkTree {
                        usages,
                        version: None,
                    })
                    .version = Some(manifest.version);
                WalkPackage::Live { path: path.clone() }
            }
            PathKind::Captured => {
                let tree = match read_included_tree(&workspace.join(path), limits.json) {
                    Ok(tree) => tree,
                    Err(error) => {
                        return Err(ResolveError::UnavailableOrigin {
                            root: root.to_owned(),
                            iri,
                            via: path_to(&reached_from),
                            source: Some(error),
                        });
                    }
                };
                read.push(Read {
                    iri: iri.clone(),
                    path: path.clone(),
                    digest: tree.digest.clone(),
                });
                WalkPackage::Captured {
                    origin: ResolvedOrigin::Path(path.clone()),
                    version: manifest.version,
                    usages,
                    digest: tree.digest,
                }
            }
        };
        reached_from.insert(iri.clone(), from);
        insert_package(&mut packages, iri, package, root, limits.max_packages)?;
    }

    Ok(Walk {
        trees,
        packages,
        reached_from,
        read,
    })
}

/// The usages in `manifest`, in order, with exact duplicates removed, since a usage list is a set
/// (lock.md section 5). The same resource with two different constraints counts as two usages.
pub(crate) fn declared_usages(manifest: &ProjectManifest) -> Vec<DeclaredUsage> {
    let mut out = Vec::new();
    for usage in &manifest.usage {
        let declared = DeclaredUsage {
            resource: usage.resource.clone(),
            version_constraint: usage.version_constraint.clone(),
        };
        if !out.contains(&declared) {
            out.push(declared);
        }
    }
    out
}

// ---- Reading projects

/// Adds `package` to the closure of `root`. Fails with `resource-limit:maxPackages` if the closure
/// then has more than `max_packages` packages.
fn insert_package(
    packages: &mut BTreeMap<String, WalkPackage>,
    iri: String,
    package: WalkPackage,
    root: &str,
    max_packages: usize,
) -> Result<(), ResolveError> {
    packages.insert(iri, package);
    if packages.len() > max_packages {
        return Err(ResolveError::MaxPackages {
            root: root.to_owned(),
            limit: max_packages,
        });
    }
    Ok(())
}

/// The project manifest in `dir`, or `None` if there is no project there (no manifest, or one
/// that isn't a regular file). Any other failure is returned as an error.
pub(crate) fn read_project(
    dir: &Path,
    limits: JsonLimits,
) -> Result<Option<ProjectManifest>, ReadManifestError> {
    match read_manifest(&dir.join(PROJECT_MANIFEST), limits) {
        Ok(manifest) => Ok(Some(manifest)),
        Err(ReadManifestError::Io { source, .. })
            if matches!(source.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Checks each segment of `path`, a workspace path as written, without following it
/// (safety.md section 4). A segment that is a symbolic link is `path-through-link`, wherever it
/// points. `.` has no segments to check.
///
/// A missing segment ends the check without error, and the caller goes on as before, so a
/// missing directory still gets its step's own code. Any other I/O error also ends the check,
/// and the read that follows reports it.
fn check_no_link(workspace: &Path, path: &str) -> Result<(), ResolveError> {
    if path == "." {
        return Ok(());
    }
    if let Some(prefix) = first_link(workspace, path) {
        return Err(ResolveError::PathThroughLink {
            path: path.to_owned(),
            link: prefix.to_owned(),
        });
    }
    Ok(())
}

/// The beginning of `path`, a workspace path as written, up to and including its first segment
/// that is a symbolic link, or `None` if no segment is. A missing segment, or any other I/O error,
/// ends the search with `None`.
pub(crate) fn first_link(workspace: &Path, path: &str) -> Option<String> {
    let mut end = 0;
    for segment in path.split('/') {
        end += segment.len();
        let prefix = &path[..end];
        match fs::symlink_metadata(workspace.join(prefix)) {
            Ok(metadata) if metadata.is_symlink() => {
                return Some(prefix.to_string());
            }
            Ok(_) => end += 1, // past the `/`
            Err(_) => return None,
        }
    }
    None
}

// ---- Step 6, results (lock.md sections 5 and 6)

/// Builds the closure of `root` from its walk. Works out each usage's result, and records the
/// bindings, overrides and provider-set selection the closure used. Trees are checked first, in
/// path order, then captured packages in IRI order. The first version mismatch is returned as
/// the error.
fn closure_of(sources: &SourcesFile, root: &str, walk: &Walk) -> Result<Closure, ResolveError> {
    let bound = bound_versions(walk);
    let mut applied = BTreeSet::new();
    let mut check = |owner: &str, owners: &[UsedBy], declared: &[DeclaredUsage]| {
        usages(sources, &bound, owners, declared, &mut applied).map_err(|mismatch| {
            let provided = walk
                .packages
                .get(&mismatch.iri)
                .is_some_and(|p| matches!(p, WalkPackage::Provided { .. }));
            let chosen_by = choice(sources, root, &mismatch.iri, provided);
            let requirements = requirements_of(sources, root, walk, &mismatch.iri, &mismatch.bound);
            ResolveError::VersionMismatch(Box::new(VersionMismatch {
                root: root.to_owned(),
                owner: owner.to_owned(),
                via: owner_via(&walk.reached_from, owners),
                iri: mismatch.iri,
                constraint: mismatch.constraint,
                bound: mismatch.bound,
                chosen_by,
                requirements,
            }))
        })
    };

    let mut trees = BTreeMap::new();
    for (path, tree) in &walk.trees {
        let usages = check(path, &owners(&walk.packages, root, path), &tree.usages)?;
        trees.insert(
            path.clone(),
            Tree {
                usages,
                version: tree.version.clone(),
            },
        );
    }

    let effective = effective_bindings(sources, root);
    let mut packages = BTreeMap::new();
    let mut bindings = Vec::new();
    for (iri, package) in &walk.packages {
        let package = match package {
            WalkPackage::Live { path } => Package::Live { path: path.clone() },
            WalkPackage::Captured {
                origin,
                version,
                usages,
                digest,
            } => {
                let usages = check(iri, &[UsedBy::Package(iri.clone())], usages)?;
                Package::Captured {
                    origin: origin.clone(),
                    version: version.clone(),
                    usages,
                    digest: digest.clone(),
                }
            }
            WalkPackage::Provided {
                origin,
                version,
                digest,
            } => Package::Provided {
                origin: origin.clone(),
                version: version.clone(),
                digest: digest.clone(),
            },
        };
        // After step 4, a provided IRI can't also be bound, so every other package has a binding.
        if let Some(&binding) = effective.get(iri.as_str()) {
            bindings.push(binding.clone());
        }
        packages.insert(iri.clone(), package);
    }

    let overrides = sources
        .overrides
        .iter()
        .enumerate()
        .filter(|(index, _)| applied.contains(index))
        .map(|(_, used)| used.clone())
        .collect();
    Ok(Closure {
        trees,
        packages,
        bindings,
        overrides,
        provider_set: effective_selection(sources, root).cloned(),
    })
}

/// Every usage of `iri` in the closure of `root`, for a version mismatch: trees in path order,
/// then captured packages in IRI order, each with its result against `bound`.
fn requirements_of(
    sources: &SourcesFile,
    root: &str,
    walk: &Walk,
    iri: &str,
    bound: &str,
) -> Vec<UsageRequirement> {
    let mut out = Vec::new();
    let mut add = |owner: &str, owners: &[UsedBy], usages: &[DeclaredUsage]| {
        let via = owner_via(&walk.reached_from, owners);
        for usage in usages.iter().filter(|u| u.resource == iri) {
            // `applied` is the caller's, and `check` holds it, so this uses a set of its own.
            let result = result(
                &usage.resource,
                usage.version_constraint.as_deref(),
                owners,
                bound,
                &sources.overrides,
                &mut BTreeSet::new(),
            );
            out.push(UsageRequirement {
                owner: owner.to_owned(),
                via: via.clone(),
                version_constraint: usage.version_constraint.clone(),
                result,
            });
        }
    };
    for (path, tree) in &walk.trees {
        add(path, &owners(&walk.packages, root, path), &tree.usages);
    }
    for (package_iri, package) in &walk.packages {
        if let WalkPackage::Captured { usages, .. } = package {
            add(package_iri, &[UsedBy::Package(package_iri.clone())], usages);
        }
    }
    out
}

/// The version bound to each package in `walk`, by IRI. A live package's version comes from its
/// tree.
fn bound_versions(walk: &Walk) -> BTreeMap<String, String> {
    walk.packages
        .iter()
        .filter_map(|(iri, package)| {
            let version = match package {
                WalkPackage::Live { path } => walk
                    .trees
                    .get(path)
                    .and_then(|tree| tree.version.as_deref()),
                WalkPackage::Captured { version, .. } | WalkPackage::Provided { version, .. } => {
                    Some(version.as_str())
                }
            };
            version.map(|version| (iri.clone(), version.to_owned()))
        })
        .collect()
}

/// Who owns the usage list of the tree at `path`, for matching overrides. The root owns its own
/// tree, and each live package in `packages` owns the tree at its path.
fn owners(packages: &BTreeMap<String, WalkPackage>, root: &str, path: &str) -> Vec<UsedBy> {
    let root_owner = (path == root).then(|| UsedBy::Root(path.to_owned()));
    let package_owners = packages.iter().filter_map(|(iri, package)| match package {
        WalkPackage::Live { path: at } if at == path => Some(UsedBy::Package(iri.clone())),
        _ => None,
    });
    root_owner.into_iter().chain(package_owners).collect()
}

/// The path from the root to the owner of a usage list, given everyone who owns it. Empty if the
/// root owns it. Otherwise the shortest path to one of the owning packages, the first by IRI
/// among equals, ending with that package.
fn owner_via(reached_from: &BTreeMap<String, Option<String>>, owners: &[UsedBy]) -> Vec<String> {
    if owners.iter().any(|owner| matches!(owner, UsedBy::Root(_))) {
        return Vec::new();
    }
    owners
        .iter()
        .filter_map(|owner| match owner {
            UsedBy::Package(iri) => Some(via(reached_from, Some(iri))),
            UsedBy::Root(_) => None,
        })
        .min_by_key(Vec::len) // the first of the shortest, and owners are in IRI order
        .unwrap_or_default()
}

/// A usage whose exact constraint the bound version doesn't meet, with no override.
struct Mismatch {
    iri: String,
    constraint: String,
    bound: String,
}

/// Gives each of `declared` its result. They are one usage list, and `owners` is everyone an
/// override can name for it. Adds each override that applies to `applied`, and fails on the first
/// version mismatch.
fn usages(
    sources: &SourcesFile,
    bound: &BTreeMap<String, String>,
    owners: &[UsedBy],
    declared: &[DeclaredUsage],
    applied: &mut BTreeSet<usize>,
) -> Result<Vec<Usage>, Mismatch> {
    declared
        .iter()
        .map(|usage| {
            // The walk binds every usage it records, so the version is always there.
            let bound = bound
                .get(&usage.resource)
                .map(String::as_str)
                .unwrap_or_default();
            let Some(result) = result(
                &usage.resource,
                usage.version_constraint.as_deref(),
                owners,
                bound,
                &sources.overrides,
                applied,
            ) else {
                return Err(Mismatch {
                    iri: usage.resource.clone(),
                    constraint: usage.version_constraint.clone().unwrap_or_default(),
                    bound: bound.to_owned(),
                });
            };
            Ok(Usage {
                resource: usage.resource.clone(),
                version_constraint: usage.version_constraint.clone(),
                result,
            })
        })
        .collect()
}

/// The result of a usage of `resource` with `version_constraint`, where `bound` is the version
/// bound to `resource` and `owners` own the usage list. Returns `None` for a version mismatch.
/// Adds the index of each override that applies to `applied`.
pub(crate) fn result(
    resource: &str,
    version_constraint: Option<&str>,
    owners: &[UsedBy],
    bound: &str,
    overrides: &[Override],
    applied: &mut BTreeSet<usize>,
) -> Option<UsageResult> {
    match version_constraint {
        None => Some(UsageResult::Unconstrained),
        Some(c) if !is_exact_constraint(c) => Some(UsageResult::Unsupported),
        Some(c) if c == bound => Some(UsageResult::Satisfied),
        Some(c) => {
            let matches: Vec<usize> = overrides
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    (owners.contains(&o.used_by)
                        && o.iri == resource
                        && o.constraint == c
                        && o.accept == bound)
                        .then_some(i)
                })
                .collect();

            if matches.is_empty() {
                None
            } else {
                applied.extend(matches);
                Some(UsageResult::Overridden)
            }
        }
    }
}

// ---- Step 7: cycles

/// Step 7 for one root. Fails if any packages in `closure` form a cycle, naming one cycle for each
/// component. `reached_from` is the walk's, and gives the path to each entry.
///
/// The edges come from usages. A live package uses what its tree uses, and a captured package
/// uses what its own usages name. A provided package has no edges, because its provider set
/// counts as one unit and cycles inside it aren't package cycles (sources.md section 6).
fn check_cycles(
    root: &str,
    closure: &Closure,
    reached_from: &BTreeMap<String, Option<String>>,
) -> Result<(), ResolveError> {
    let mut g = BTreeMap::<&str, Vec<&str>>::new();
    for (iri, package) in &closure.packages {
        match package {
            Package::Live { path } => {
                if let Some(tree) = closure.trees.get(path) {
                    g.insert(
                        iri.as_str(),
                        tree.usages.iter().map(|r| r.resource.as_str()).collect(),
                    );
                }
            }
            Package::Captured { usages, .. } => {
                g.insert(
                    iri.as_str(),
                    usages.iter().map(|r| r.resource.as_str()).collect(),
                );
            }
            Package::Provided { .. } => {} // no edges
        }
    }

    let components = cycle_components(&g);
    if components.is_empty() {
        return Ok(());
    }

    let depths = depths(reached_from);
    let mut cycles = Vec::new();
    for component in &components {
        // Every member was reached by the walk, so each has a depth.
        let Some(entry) = component
            .iter()
            .copied()
            .min_by_key(|member| (depths.get(member).copied().unwrap_or(usize::MAX), *member))
        else {
            continue; // a component is never empty
        };
        let mut via = via(reached_from, Some(entry));
        via.pop(); // `via` ends with the entry, which the cycle names on its own
        let members: BTreeSet<&str> = component.iter().copied().collect();
        cycles.push(Cycle {
            via,
            path: way_around(&g, &members, entry)
                .into_iter()
                .map(str::to_owned)
                .collect(),
        });
    }
    // Each component has its own entry, so this is the order of the entries' IRIs.
    cycles.sort_by(|a, b| a.path.first().cmp(&b.path.first()));

    let mut packages: Vec<String> = components
        .into_iter()
        .flatten()
        .map(str::to_owned)
        .collect();
    packages.sort();
    Err(ResolveError::PackageCycle {
        root: root.to_owned(),
        packages,
        cycles,
    })
}

/// The number of packages between the root and each package in `reached_from`: 0 for a package
/// the root uses itself. Each depth is worked out once, so this takes linear time even for a
/// long chain.
fn depths(reached_from: &BTreeMap<String, Option<String>>) -> BTreeMap<&str, usize> {
    let mut depths = BTreeMap::new();
    for iri in reached_from.keys() {
        // Climb towards the root until a package whose depth is known, then fill in the depths
        // of the packages passed on the way.
        let mut climbed = Vec::new();
        let mut next = Some(iri.as_str());
        let mut depth = loop {
            match next {
                None => break 0,
                Some(at) => match depths.get(at) {
                    Some(&known) => break known + 1,
                    None => {
                        climbed.push(at);
                        next = reached_from.get(at).and_then(Option::as_deref);
                    }
                },
            }
        };
        for at in climbed.into_iter().rev() {
            depths.insert(at, depth);
            depth += 1;
        }
    }
    depths
}

/// The way around the cycle through `entry` inside `members`: the packages from the entry, each
/// using the next, and the last using the entry.
///
/// This is a breadth-first search from the entry that follows each package's usages in order.
/// It takes packages from its queue in order of their shortest way from the entry, and among
/// equals the first compared usage by usage. So the first package it finds that uses the entry
/// ends the way that sources.md section 6 names. It uses a queue, not recursion.
fn way_around<'a>(
    graph: &BTreeMap<&'a str, Vec<&'a str>>,
    members: &BTreeSet<&'a str>,
    entry: &'a str,
) -> Vec<&'a str> {
    // Each package the search has reached, and the package it came from.
    let mut came_from: BTreeMap<&'a str, &'a str> = BTreeMap::new();
    let mut queue = VecDeque::from([entry]);
    while let Some(at) = queue.pop_front() {
        for &used in graph.get(at).into_iter().flatten() {
            if used == entry {
                let mut way = vec![at];
                let mut back = at;
                while let Some(&before) = came_from.get(back) {
                    way.push(before);
                    back = before;
                }
                way.reverse();
                return way;
            }
            if members.contains(used) && !came_from.contains_key(used) {
                came_from.insert(used, at);
                queue.push_back(used);
            }
        }
    }
    // Every member of a component that is a cycle reaches the entry, so the search always
    // returns above.
    vec![entry]
}

/// Returns the strongly connected components of `graph` that are cycles, each with its packages
/// sorted. `graph` maps each package to the packages it uses. A component is a cycle if it has
/// more than one package, or if its one package uses itself. A package that only leads into or
/// out of a cycle is in no such component.
///
/// This is Tarjan's algorithm, using an explicit stack instead of recursion so that a chain as
/// long as `maxPackages` (safety.md section 6) can't overflow the call stack. The search starts
/// from each package in key order, though any order gives the same components.
pub(crate) fn cycle_components<'a>(graph: &BTreeMap<&'a str, Vec<&'a str>>) -> Vec<Vec<&'a str>> {
    // 1. Give every package a number, including packages that only appear as a usage.
    let mut all_nodes = BTreeSet::new();
    for (&node, deps) in graph {
        all_nodes.insert(node);
        all_nodes.extend(deps.iter().copied());
    }

    let nodes: Vec<&'a str> = all_nodes.into_iter().collect();
    let id_of: BTreeMap<&'a str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, &name)| (name, i))
        .collect();

    // 2. List each package's usages by number.
    let adj: Vec<Vec<usize>> = nodes
        .iter()
        .map(|&name| {
            graph
                .get(name)
                .map(|deps| deps.iter().map(|&dep| id_of[dep]).collect())
                .unwrap_or_default()
        })
        .collect();

    // 3. Run the search. `indices[v]` stays `None` until the search reaches `v`.
    let n = nodes.len();
    let mut index_counter = 0;
    let mut indices: Vec<Option<usize>> = vec![None; n];
    let mut lowlink = vec![0; n];
    let mut on_stack = vec![false; n];

    let mut scc_stack = Vec::new();
    let mut call_stack = Vec::new();
    let mut cycles = Vec::new();

    for start in 0..n {
        if indices[start].is_some() {
            continue;
        }

        indices[start] = Some(index_counter);
        lowlink[start] = index_counter;
        index_counter += 1;
        scc_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some(&mut (v, ref mut edge_idx)) = call_stack.last_mut() {
            if *edge_idx < adj[v].len() {
                let w = adj[v][*edge_idx];
                *edge_idx += 1;

                match indices[w] {
                    None => {
                        indices[w] = Some(index_counter);
                        lowlink[w] = index_counter;
                        index_counter += 1;
                        scc_stack.push(w);
                        on_stack[w] = true;
                        call_stack.push((w, 0));
                    }
                    Some(index) if on_stack[w] => lowlink[v] = lowlink[v].min(index),
                    Some(_) => {} // already finished, and its component already popped
                }
            } else {
                call_stack.pop();

                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }

                if Some(lowlink[v]) == indices[v] {
                    let mut component = Vec::new();
                    while let Some(node) = scc_stack.pop() {
                        on_stack[node] = false;
                        component.push(node);
                        if node == v {
                            break;
                        }
                    }

                    // The component is a cycle if it has more than one package, or if `v`
                    // uses itself.
                    if component.len() > 1 || adj[v].contains(&v) {
                        let mut members: Vec<&'a str> =
                            component.into_iter().map(|id| nodes[id]).collect();
                        members.sort_unstable();
                        cycles.push(members);
                    }
                }
            }
        }
    }

    cycles
}

// ---- Step 8: unused inputs

/// Step 8 for overrides. Fails if an override applies in no root's closure, listing every such
/// override in sources-file order.
fn check_unused_overrides(
    overrides: &[Override],
    closures: &BTreeMap<String, Closure>,
) -> Result<(), ResolveError> {
    let unused: Vec<Override> = overrides
        .iter()
        .filter(|o| {
            !closures
                .values()
                .any(|closure| closure.overrides.contains(o))
        })
        .cloned()
        .collect();

    if unused.is_empty() {
        Ok(())
    } else {
        Err(ResolveError::UnusedOverride { overrides: unused })
    }
}

/// Step 8 for root bindings. A root binding is used when its IRI is a live or captured package in
/// its own root's closure. Fails if any isn't, listing every unused one in sources-file order.
fn check_unused_root_bindings(
    root_bindings: &[RootBinding],
    closures: &BTreeMap<String, Closure>,
) -> Result<(), ResolveError> {
    let unused: Vec<RootBinding> = root_bindings
        .iter()
        .filter(|rb| match closures.get(&rb.root) {
            Some(closure) => match closure.packages.get(&rb.binding.iri) {
                Some(Package::Live { .. } | Package::Captured { .. }) => false,
                None | Some(Package::Provided { .. }) => true,
            },
            // Every listed root has a closure, so this can't happen.
            None => true,
        })
        .cloned()
        .collect();

    if unused.is_empty() {
        Ok(())
    } else {
        Err(ResolveError::UnusedRootBinding { bindings: unused })
    }
}

// ---- Differences between closures

/// Each IRI that the closures record as different packages, in IRI order. Roots are taken in
/// UTF-8 order, so each variant's package is the first root's record of it.
fn differences(sources: &SourcesFile, closures: &BTreeMap<String, Closure>) -> Vec<Difference> {
    let mut by_iri: BTreeMap<&str, Vec<Variant>> = BTreeMap::new();
    for (root, closure) in closures {
        for (iri, package) in &closure.packages {
            let variants = by_iri.entry(iri).or_default();
            let provided = matches!(package, Package::Provided { .. });
            let choice = choice(sources, root, iri, provided);
            match variants
                .iter_mut()
                .find(|v| same_package(&v.package, package))
            {
                Some(variant) => {
                    variant.roots.insert(root.clone(), choice);
                }
                None => variants.push(Variant {
                    package: package.clone(),
                    roots: BTreeMap::from([(root.clone(), choice)]),
                }),
            }
        }
    }

    by_iri
        .into_iter()
        .filter(|(_, variants)| variants.len() > 1)
        .map(|(iri, variants)| Difference {
            iri: iri.to_owned(),
            variants,
        })
        .collect()
}

/// What chose `package` for `iri` in the closure of `root`.
fn choice(sources: &SourcesFile, root: &str, iri: &str, provided: bool) -> Choice {
    if provided {
        if sources.root_provider_sets.iter().any(|s| s.root == root) {
            Choice::RootSelection
        } else {
            Choice::WorkspaceSelection
        }
    } else if sources
        .root_bindings
        .iter()
        .any(|rb| rb.root == root && rb.binding.iri == iri)
    {
        Choice::RootBinding
    } else {
        Choice::WorkspaceBinding
    }
}

/// Whether two closures' records of an IRI are the same package (lock.md section 8). Usages are
/// compared by resource and constraint, not result. A live package's version and usages are in
/// its tree, which is the same in every closure that records its path.
fn same_package(a: &Package, b: &Package) -> bool {
    let requested = |usages: &[Usage]| -> Vec<(String, Option<String>)> {
        usages
            .iter()
            .map(|u| (u.resource.clone(), u.version_constraint.clone()))
            .collect()
    };
    match (a, b) {
        (Package::Live { path: a }, Package::Live { path: b }) => a == b,
        (
            Package::Captured {
                origin: a_origin,
                version: a_version,
                usages: a_usages,
                digest: a_digest,
            },
            Package::Captured {
                origin: b_origin,
                version: b_version,
                usages: b_usages,
                digest: b_digest,
            },
        ) => {
            a_origin == b_origin
                && a_version == b_version
                && requested(a_usages) == requested(b_usages)
                && a_digest == b_digest
        }
        (Package::Provided { .. }, Package::Provided { .. }) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
