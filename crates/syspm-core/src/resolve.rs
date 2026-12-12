//! Resolves a workspace's path bindings (docs/specs/sources.md section 6).
//!
//! Resolution reads the sources file, the provider-set descriptions it selects, and the projects
//! they point to. It produces one closure per listed root, or stops at the first error, checking
//! in the order section 6 gives. A closure holds what the lock will record for its root
//! (docs/specs/lock.md sections 2–6), except the digests of captured packages. Those are computed
//! later, when each package is stored.
//!
//! This module always resolves every listed root. Resolving only some of them would need the
//! other roots' closures from the existing lock, and this module doesn't read the lock.

use crate::interchange::PROJECT_MANIFEST;
use crate::shared_formats::JsonLimits;
use crate::sources::{
    Binding, BindingOrigin, ContentDigest, InvalidDocument, Override, PathKind, Provided,
    ProviderSetSelection, ReadFormatFileError, ResolvedOrigin, RootBinding, SourcesFile, UsedBy,
    read_json_file, read_provider_set, read_sources_file,
};
use crate::{
    ProjectManifest, ProviderSet, ReadManifestError, RootSelection, is_exact_constraint,
    read_manifest,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// The name of the sources file in a workspace (docs/specs/sources.md section 1).
const SOURCES_FILE: &str = ".project-sources.json";

/// The result of resolving every listed root of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// One closure for each listed root, keyed by the root's path.
    pub closures: BTreeMap<String, Closure>,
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
    /// A provider-set entry's content can't be obtained. For now that means a Git or archive
    /// origin, which syspm doesn't read yet, or a path that holds no project.
    #[error(
        "cannot obtain the content of {iri} in provider-set description {}",
        path.display()
    )]
    ProviderSetContentUnavailable { path: PathBuf, iri: String },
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
    /// A provider-set entry's content doesn't match what the entry declares. Until content
    /// digests are computed, only the version is compared.
    #[error(
        "{iri} in provider-set description {} declares version {declared}, and its content has \
         {found}",
        path.display()
    )]
    ProviderSetContentMismatch {
        path: PathBuf,
        iri: String,
        declared: String,
        found: String,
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
    #[error("{iri}, reached from root {root}, has no binding and no provider-set entry")]
    UnboundIri { root: String, iri: String },
    /// The walk from a root reached a live binding whose directory holds no project.
    #[error(
        "{}, the live binding of {iri} for root {root}, holds no project",
        path.display()
    )]
    LivePackageMissing {
        root: String,
        iri: String,
        path: PathBuf,
    },
    /// The walk from a root reached a binding whose content can't be obtained. For now that means
    /// a Git or archive origin, which syspm doesn't read yet, or a captured path with no project.
    #[error("cannot obtain the content of {iri}, reached from root {root}")]
    UnavailableOrigin { root: String, iri: String },
    /// The walk from a root reached a bound package whose project manifest could not be read, or
    /// is invalid.
    #[error("invalid project manifest for {iri}, reached from root {root}")]
    InvalidPackageManifest {
        root: String,
        iri: String,
        source: ReadManifestError,
    },
    /// A usage has an exact constraint that the version bound for `root` doesn't meet, and no
    /// override accepts it. `owner` is whose usage list it's in: a tree's path, or a captured
    /// package's IRI.
    #[error("{owner} uses {iri} at {constraint}, and root {root} binds {bound}")]
    VersionMismatch {
        root: String,
        owner: String,
        iri: String,
        constraint: String,
        bound: String,
    },
    /// Packages in the closure of `root` form a cycle, or a package uses itself. `packages` lists
    /// every package on any cycle in the closure, sorted.
    #[error("packages {} of root {root} form a cycle", packages.join(", "))]
    PackageCycle { root: String, packages: Vec<String> },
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
            Self::ProviderSetContentMismatch { .. } => "provider-set-content-mismatch",
            Self::ProviderSetNotClosed { .. } => "provider-set-not-closed",
            Self::AmbiguousIri { .. } => "ambiguous-iri",
            Self::InvalidRootManifest { .. } => "invalid-root-manifest",
            Self::UnboundIri { .. } => "unbound-iri",
            Self::LivePackageMissing { .. } => "live-package-missing",
            Self::UnavailableOrigin { .. } => "unavailable-origin",
            Self::InvalidPackageManifest { .. } => "invalid-package-manifest",
            Self::VersionMismatch { .. } => "version-mismatch",
            Self::PackageCycle { .. } => "package-cycle",
            Self::UnusedOverride { .. } => "unused-override",
            Self::UnusedRootBinding { .. } => "unused-root-binding",
        }
    }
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
/// `limits`.
///
/// It runs all eight steps of sources.md section 6: the sources file, the provider-set
/// descriptions, entries, ambiguity, the walk, results, cycles and unused inputs. Each step runs
/// for every root before the next one starts.
pub fn resolve(workspace: &Path, limits: JsonLimits) -> Result<Resolution, ResolveError> {
    let sources =
        read_sources_file(&workspace.join(SOURCES_FILE), limits).map_err(|error| match error {
            ReadFormatFileError::Invalid { path, source } => {
                ResolveError::InvalidSources { path, source }
            }
            ReadFormatFileError::Io { path, source } => {
                ResolveError::UnreadableSources { path, source }
            }
        })?;

    let selections = selections(&sources);
    let sets = selections
        .iter()
        .map(|selection| read_description(workspace, selection, limits))
        .collect::<Result<Vec<ProviderSet>, ResolveError>>()?; // step 2: every description first
    for (selection, set) in selections.iter().zip(&sets) {
        check_entries(workspace, selection, set)?; // step 3: then their entries
    }

    check_ambiguity(workspace, &sources, &selections, &sets)?; // step 4

    // Step 5. Every root is walked before any results are checked, because step 6 needs all
    // the walks.
    let mut walks: BTreeMap<&str, Walk> = BTreeMap::new();
    for root in listed_roots(&sources) {
        let set = provider_set_for(&sources, &selections, &sets, root).map(|(_, set)| set);
        walks.insert(root, walk(workspace, &sources, set, root)?);
    }

    // Step 6. Roots go in UTF-8 order, so a mismatch is reported in the first root that has one.
    let mut closures = BTreeMap::new();
    for (root, walk) in walks {
        closures.insert(root.to_owned(), closure_of(&sources, root, walk)?);
    }

    // Step 7, only once every root's results are checked.
    for (root, closure) in &closures {
        check_cycles(root, closure)?;
    }

    // Step 8. Unused overrides are reported before unused root bindings.
    check_unused_overrides(&sources.overrides, &closures)?;
    check_unused_root_bindings(&sources.root_bindings, &closures)?;

    Ok(Resolution { closures })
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
/// not. For a path entry, the declared version must match the one in its content, and every
/// usage in its content must name an IRI the set provides. Digests will be compared once they
/// are computed. Git and archive entries can't be read yet, so they fail with
/// `provider-set-content-unavailable`, as does a path that holds no project.
fn check_entries(
    workspace: &Path,
    selection: &ProviderSetSelection,
    set: &ProviderSet,
) -> Result<(), ResolveError> {
    let description = workspace.join(&selection.path);
    let provided: BTreeSet<&str> = set.provides.iter().map(|p| p.iri.as_str()).collect();
    for entry in &set.provides {
        let ResolvedOrigin::Path(path) = &entry.origin else {
            return Err(ResolveError::ProviderSetContentUnavailable {
                path: description,
                iri: entry.iri.clone(),
            });
        };
        let manifest = match read_project(&workspace.join(path)) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => {
                return Err(ResolveError::ProviderSetContentUnavailable {
                    path: description,
                    iri: entry.iri.clone(),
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
        if manifest.version != entry.version {
            return Err(ResolveError::ProviderSetContentMismatch {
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
fn effective_selection<'a>(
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
fn effective_bindings<'a>(sources: &'a SourcesFile, root: &str) -> BTreeMap<&'a str, &'a Binding> {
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
// `Requirement` where those have a `Usage`.

/// A usage as written in its manifest, before step 6 gives it a result.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Requirement {
    /// The IRI of the used project.
    resource: String,
    /// The constraint as written, if any.
    version_constraint: Option<String>,
}

/// Everything the walk from one root reached.
#[derive(Debug)]
struct Walk {
    /// The root's tree and each live package's tree, keyed by workspace path.
    trees: BTreeMap<String, WalkTree>,
    /// Every package reached, keyed by usage IRI.
    packages: BTreeMap<String, WalkPackage>,
}

/// A [`Tree`] before results.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WalkTree {
    /// The usages in the directory's `.project.json`, with duplicates removed.
    usages: Vec<Requirement>,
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
        usages: Vec<Requirement>,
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
/// usages, both read in place. Git and archive origins can't be read yet, so they fail with
/// `unavailable-origin`.
///
/// If a live package's path is the root's own path, the root's tree gets the package's version.
/// Paths are compared as plain strings. That assumes the path rules in shared-formats.md give
/// each directory only one spelling.
fn walk(
    workspace: &Path,
    sources: &SourcesFile,
    set: Option<&ProviderSet>,
    root: &str,
) -> Result<Walk, ResolveError> {
    let bindings = effective_bindings(sources, root);
    let provided: BTreeMap<&str, &Provided> = set
        .map(|set| set.provides.iter().map(|p| (p.iri.as_str(), p)).collect())
        .unwrap_or_default();

    // A root must have a manifest. `read_project` treats a missing one as "no project", so it
    // isn't used here.
    let root_manifest =
        read_manifest(&workspace.join(root).join(PROJECT_MANIFEST)).map_err(|source| {
            ResolveError::InvalidRootManifest {
                root: root.to_owned(),
                source,
            }
        })?;
    let usages = requirements(&root_manifest);
    let mut queue: VecDeque<String> = usages.iter().map(|u| u.resource.clone()).collect();
    let mut trees = BTreeMap::from([(
        root.to_owned(),
        WalkTree {
            usages,
            version: None,
        },
    )]);
    let mut packages = BTreeMap::new();

    while let Some(iri) = queue.pop_front() {
        if packages.contains_key(&iri) {
            continue;
        }

        if let Some(entry) = provided.get(iri.as_str()) {
            let package = WalkPackage::Provided {
                origin: entry.origin.clone(),
                version: entry.version.clone(),
                digest: entry.digest.clone(),
            };
            packages.insert(iri, package); // a provided package's usages aren't followed
            continue;
        }

        let Some(binding) = bindings.get(iri.as_str()) else {
            return Err(ResolveError::UnboundIri {
                root: root.to_owned(),
                iri,
            });
        };
        let BindingOrigin::Path { path, kind } = &binding.origin else {
            // A Git or archive origin.
            return Err(ResolveError::UnavailableOrigin {
                root: root.to_owned(),
                iri,
            });
        };
        let manifest = match read_project(&workspace.join(path)) {
            Ok(Some(manifest)) => manifest,
            Ok(None) => {
                return Err(match kind {
                    PathKind::Live => ResolveError::LivePackageMissing {
                        root: root.to_owned(),
                        iri,
                        path: workspace.join(path),
                    },
                    PathKind::Captured => ResolveError::UnavailableOrigin {
                        root: root.to_owned(),
                        iri,
                    },
                });
            }
            Err(source) => {
                return Err(ResolveError::InvalidPackageManifest {
                    root: root.to_owned(),
                    iri,
                    source,
                });
            }
        };

        let usages = requirements(&manifest);
        queue.extend(usages.iter().map(|u| u.resource.clone()));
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
            PathKind::Captured => WalkPackage::Captured {
                origin: ResolvedOrigin::Path(path.clone()),
                version: manifest.version,
                usages,
            },
        };
        packages.insert(iri, package);
    }

    Ok(Walk { trees, packages })
}

/// The usages in `manifest`, in order, with exact duplicates removed, since a usage list is a set
/// (lock.md section 5). The same resource with two different constraints counts as two usages.
fn requirements(manifest: &ProjectManifest) -> Vec<Requirement> {
    let mut out = Vec::new();
    for usage in &manifest.usage {
        let requirement = Requirement {
            resource: usage.resource.clone(),
            version_constraint: usage.version_constraint.clone(),
        };
        if !out.contains(&requirement) {
            out.push(requirement);
        }
    }
    out
}

// ---- Reading projects

/// The project manifest in `dir`, or `None` if there is no project there (no manifest, or one
/// that isn't a regular file). Any other failure is returned as an error.
fn read_project(dir: &Path) -> Result<Option<ProjectManifest>, ReadManifestError> {
    match read_manifest(&dir.join(PROJECT_MANIFEST)) {
        Ok(manifest) => Ok(Some(manifest)),
        Err(ReadManifestError::Io { source, .. })
            if matches!(source.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

// ---- Step 6, results (lock.md sections 5 and 6)

/// Builds the closure of `root` from its walk. Works out each usage's result, and records the
/// bindings, overrides and provider-set selection the closure used. Trees are checked first, in
/// path order, then captured packages in IRI order. The first version mismatch is returned as
/// the error.
fn closure_of(sources: &SourcesFile, root: &str, walk: Walk) -> Result<Closure, ResolveError> {
    let bound = bound_versions(&walk);
    let Walk {
        trees: walk_trees,
        packages: walk_packages,
    } = walk;
    let mut applied = BTreeSet::new();
    let mut check = |owner: &str, owners: &[UsedBy], requirements: Vec<Requirement>| {
        usages(
            sources,
            root,
            &bound,
            owner,
            owners,
            requirements,
            &mut applied,
        )
    };

    let mut trees = BTreeMap::new();
    for (path, tree) in walk_trees {
        let usages = check(&path, &owners(&walk_packages, root, &path), tree.usages)?;
        trees.insert(
            path,
            Tree {
                usages,
                version: tree.version,
            },
        );
    }

    let effective = effective_bindings(sources, root);
    let mut packages = BTreeMap::new();
    let mut bindings = Vec::new();
    for (iri, package) in walk_packages {
        let package = match package {
            WalkPackage::Live { path } => Package::Live { path },
            WalkPackage::Captured {
                origin,
                version,
                usages,
            } => {
                let usages = check(&iri, &[UsedBy::Package(iri.clone())], usages)?;
                Package::Captured {
                    origin,
                    version,
                    usages,
                }
            }
            WalkPackage::Provided {
                origin,
                version,
                digest,
            } => Package::Provided {
                origin,
                version,
                digest,
            },
        };
        // After step 4, a provided IRI can't also be bound, so every other package has a binding.
        if let Some(&binding) = effective.get(iri.as_str()) {
            bindings.push(binding.clone());
        }
        packages.insert(iri, package);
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

/// Gives each of `requirements` its result. They are the usage list of `owner` (a tree's path or
/// a captured package's IRI), and `owners` is everyone an override can name for it. Adds each
/// override that applies to `applied`, and fails on the first version mismatch.
fn usages(
    sources: &SourcesFile,
    root: &str,
    bound: &BTreeMap<String, String>,
    owner: &str,
    owners: &[UsedBy],
    requirements: Vec<Requirement>,
    applied: &mut BTreeSet<usize>,
) -> Result<Vec<Usage>, ResolveError> {
    requirements
        .into_iter()
        .map(|requirement| {
            // The walk binds every usage it records, so the version is always there.
            let bound = bound
                .get(&requirement.resource)
                .map(String::as_str)
                .unwrap_or_default();
            let Some(result) = result(&requirement, owners, bound, &sources.overrides, applied)
            else {
                return Err(ResolveError::VersionMismatch {
                    root: root.to_owned(),
                    owner: owner.to_owned(),
                    iri: requirement.resource,
                    constraint: requirement.version_constraint.unwrap_or_default(),
                    bound: bound.to_owned(),
                });
            };
            Ok(Usage {
                resource: requirement.resource,
                version_constraint: requirement.version_constraint,
                result,
            })
        })
        .collect()
}

/// The result of `requirement`, where `bound` is the version bound to its resource and `owners`
/// own its usage list. Returns `None` for a version mismatch. Adds the index of each override
/// that applies to `applied`.
fn result(
    requirement: &Requirement,
    owners: &[UsedBy],
    bound: &str,
    overrides: &[Override],
    applied: &mut BTreeSet<usize>,
) -> Option<UsageResult> {
    match requirement.version_constraint.as_deref() {
        None => Some(UsageResult::Unconstrained),
        Some(c) if !is_exact_constraint(c) => Some(UsageResult::Unsupported),
        Some(c) if c == bound => Some(UsageResult::Satisfied),
        Some(c) => {
            let matches: Vec<usize> = overrides
                .iter()
                .enumerate()
                .filter_map(|(i, o)| {
                    (owners.contains(&o.used_by)
                        && o.iri == requirement.resource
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

/// Step 7 for one root. Fails if any packages in `closure` form a cycle.
///
/// The edges come from usages. A live package uses what its tree uses, and a captured package
/// uses what its own usages name. A provided package has no edges, because its provider set
/// counts as one unit and cycles inside it aren't package cycles (sources.md section 6).
fn check_cycles(root: &str, closure: &Closure) -> Result<(), ResolveError> {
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

    let packages = cycle_members(&g);
    if packages.is_empty() {
        Ok(())
    } else {
        Err(ResolveError::PackageCycle {
            root: root.to_owned(),
            packages: packages.into_iter().map(str::to_owned).collect(),
        })
    }
}

/// Returns the packages in `graph` that are on a cycle. `graph` maps each package to the
/// packages it uses. A package is on a cycle if it uses itself, or if it shares a strongly
/// connected component with other packages. One that only leads into or out of a cycle isn't.
///
/// This is Tarjan's algorithm, using an explicit stack instead of recursion so that a chain as
/// long as `maxPackages` (safety.md section 6) can't overflow the call stack. The search starts
/// from each package in key order, though any order gives the same set.
fn cycle_members<'a>(graph: &BTreeMap<&'a str, Vec<&'a str>>) -> BTreeSet<&'a str> {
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
    let mut in_cycle = BTreeSet::new();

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
                        for id in component {
                            in_cycle.insert(nodes[id]);
                        }
                    }
                }
            }
        }
    }

    in_cycle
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

#[cfg(test)]
mod tests;
