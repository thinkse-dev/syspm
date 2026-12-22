//! The lock, `project-lock-v1` (docs/specs/lock.md): its types, and reading it with validation.
//!
//! Reading runs in the three stages of lock.md section 8. The shared reader parses the document.
//! The schema stage checks every value and builds loose records, which keep any combination of
//! properties the schema allows. The consistency stage checks the records and turns them into a
//! [`Lock`]. It runs the record rules on every closure, then the graph rules on every closure,
//! then the closure rules across closures, each only if the one before found nothing wrong.
//!
//! Writing builds the lock's JSON and writes it with [`write_json`], sorting each array as
//! lock.md section 9 says.

use crate::resolve::{Tree, Usage, UsageResult, cycle_components, result};
use crate::shared_formats::{JsonLimits, JsonObject, JsonValue, check_path, write_json};
use crate::sources::{
    Archive, ArchiveLocation, Binding, BindingOrigin, ContentDigest, FormatCode, FormatError,
    GitRef, InvalidDocument, Override, PathKind, Pointer, ProviderSetSelection,
    ReadFormatFileError, ResolvedOrigin, UsedBy, array, binding, content_digest, object,
    override_entry, path_kind, read_format, read_format_file, resolved_origin, selection, string,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// A checked `project-lock-v1` lock: one self-contained closure per resolved root (lock.md
/// section 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    /// The closures, keyed by root path. There is at least one.
    pub closures: BTreeMap<String, LockedClosure>,
}

/// What a lock records for one root: what this format would record for a workspace with that
/// root as its only root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedClosure {
    /// The root's tree and each live package's tree, keyed by workspace path (section 2).
    pub trees: BTreeMap<String, Tree>,
    /// Every package the root reaches, keyed by usage IRI (section 3).
    pub packages: BTreeMap<String, LockedPackage>,
    /// The effective binding of each package that came from a binding (section 6).
    pub bindings: Vec<Binding>,
    /// The overrides that apply in this closure (section 6).
    pub overrides: Vec<Override>,
    /// The root's effective provider-set selection (section 6).
    pub provider_set: Option<ProviderSetSelection>,
}

/// A package in a lock (lock.md section 3).
///
/// Unlike [`Package`](crate::Package), a captured package carries its content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockedPackage {
    /// From a live path binding. Its version and usages are in its tree.
    Live {
        /// The workspace path of the package's directory, which is also its key in
        /// [`LockedClosure::trees`].
        path: String,
    },
    /// From a captured binding.
    Captured {
        /// Where the content came from.
        origin: ResolvedOrigin,
        /// The version its `.project.json` declares.
        version: String,
        /// The `included-tree-v1` digest of its content.
        digest: ContentDigest,
        /// The usages in its `.project.json`.
        usages: Vec<Usage>,
    },
    /// From the root's provider set. Its usages are neither recorded nor followed.
    Provided {
        /// The origin given in the provider-set entry.
        origin: ResolvedOrigin,
        /// The version the entry declares.
        version: String,
        /// The content digest the entry declares.
        digest: ContentDigest,
    },
}

/// A closure as the schema stage reads it, with its packages still loose.
struct ClosureRecord {
    trees: BTreeMap<String, Tree>,
    packages: BTreeMap<String, PackageRecord>,
    bindings: Vec<Binding>,
    overrides: Vec<Override>,
    provider_set: Option<ProviderSetSelection>,
}

/// A package as the schema stage reads it. It keeps every combination the schema allows, such as
/// a live package with a digest, so that the consistency stage can report it.
struct PackageRecord {
    kind: PathKind,
    source: PackageSource,
    origin: ResolvedOrigin,
    version: Option<String>,
    digest: Option<ContentDigest>,
    usages: Option<Vec<Usage>>,
}

/// Where a package came from: a binding, or the root's provider set.
#[derive(Clone, Copy)]
enum PackageSource {
    Binding,
    ProviderSet,
}

/// The format name, in a lock's `format` and passed to the shared reader.
const FORMAT: &str = "project-lock-v1";

/// Reads and checks a `project-lock-v1` lock.
///
/// # Errors
///
/// An [`InvalidDocument`] listing every error found. If the document can't be parsed, there is a
/// single error at the root. The consistency rules run only if the schema finds nothing wrong.
pub fn read_lock(bytes: &[u8], limits: JsonLimits) -> Result<Lock, InvalidDocument> {
    read_format(bytes, FORMAT, limits, lock)
}

/// Reads and checks the `project-lock-v1` lock at `path`. Only a regular file is read.
///
/// # Errors
///
/// [`ReadFormatFileError::Io`] if `path` isn't a regular file or can't be read. Otherwise
/// [`ReadFormatFileError::Invalid`], listing every error found. A file bigger than
/// `limits.max_bytes` fails with `resource-limit:maxJsonBytes`.
pub fn read_lock_file(path: &Path, limits: JsonLimits) -> Result<Lock, ReadFormatFileError> {
    read_format_file(path, limits, read_lock)
}

/// Writes `lock` in the fixed text of lock.md section 9.
///
/// Usages, bindings and overrides are written in section 9's order, whatever order `lock` holds
/// them in. Object keys follow shared-formats.md section 7, as [`write_json`] writes them.
///
/// `lock` isn't checked. It should be one [`read_lock`] accepts, as every lock read or built by
/// this library is. Otherwise, such as with no closures or a repeated usage, the text is written
/// but won't read back.
pub fn write_lock(lock: &Lock) -> String {
    let closures = lock
        .closures
        .iter()
        .map(|(root, closure)| (root.clone(), closure_json(closure)))
        .collect();
    write_json(&json_object([
        ("format", text(FORMAT)),
        ("closures", JsonValue::Object(closures)),
    ]))
}

/// Checks the lock in `value`, and returns it if it has no errors.
fn lock(value: &JsonValue, errors: &mut Vec<FormatError>) -> Option<Lock> {
    let at = Pointer::root();
    let document = object(value, &["format", "closures"], &[], &at, errors)?;
    let closures_at = at.key("closures");
    // `object` checked that `closures` exists, so `get` finds it.
    let property = document.get("closures")?;
    if matches!(property, JsonValue::Object(members) if members.is_empty()) {
        errors.push(FormatError::at(FormatCode::InvalidValue, &closures_at));
    }
    let records = map(property, &closures_at, errors, closure_record)?;
    if !errors.is_empty() {
        return None;
    }

    let mut closures = BTreeMap::new();
    for (root, closure) in records {
        if let Some(locked) = record_rules(&root, closure, &closures_at.key(&root), errors) {
            closures.insert(root, locked);
        }
    }

    // The graph rules need whole records, so they run only when every closure passed (lock.md
    // section 8).
    if !errors.is_empty() {
        return None;
    }
    for (root, closure) in &closures {
        graph_rules(root, closure, &closures_at.key(root), errors);
    }

    if !errors.is_empty() {
        return None;
    }
    closure_rules(&closures, &closures_at, errors);

    errors.is_empty().then_some(Lock { closures })
}

// ---- Schema

/// Returns the members of the object at `at`, by name, if every member is usable.
///
/// `member` checks one member at its own pointer and gets its name, so it can check the name too.
/// Every member is checked, even after one fails. A value that isn't an object is `invalid-type`.
/// Names are unique, since reading refuses a repeated name.
fn map<'a, T>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
    mut member: impl FnMut(&'a str, &'a JsonValue, &Pointer, &mut Vec<FormatError>) -> Option<T>,
) -> Option<BTreeMap<String, T>> {
    let JsonValue::Object(members) = value else {
        errors.push(FormatError::at(FormatCode::InvalidType, at));
        return None;
    };
    let mut complete = true;
    let mut checked = BTreeMap::new();
    for (name, property) in members {
        match member(name, property, &at.key(name), errors) {
            Some(item) => {
                checked.insert(name.clone(), item);
            }
            None => complete = false,
        }
    }
    complete.then_some(checked)
}

/// Returns the optional property `key` of `object`, checked by `check` if it is present.
///
/// The outer `Option` says whether the property is valid, and the inner one whether it is
/// present. An absent property is valid.
fn optional<'a, T>(
    object: &'a JsonObject,
    key: &str,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
    check: impl FnOnce(&'a JsonValue, &Pointer, &mut Vec<FormatError>) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        Some(property) => check(property, &at.key(key), errors).map(Some),
        None => Some(None),
    }
}

/// Returns the string at `at` as an owned `String`. It may be empty, as a `version` may be.
fn owned_string(value: &JsonValue, at: &Pointer, errors: &mut Vec<FormatError>) -> Option<String> {
    string(value, at, errors).map(str::to_owned)
}

/// Returns the usages at `at`, a tree's or a captured package's. A usage pair may appear once.
fn usages(value: &JsonValue, at: &Pointer, errors: &mut Vec<FormatError>) -> Option<Vec<Usage>> {
    array(value, at, errors, usage)
}

/// Reports `path` at `at` if it breaks the path rules. Closure and tree keys are paths.
fn check_key_path(path: &str, at: &Pointer, errors: &mut Vec<FormatError>) {
    if let Err(error) = check_path(path) {
        errors.push(FormatError::at(FormatCode::Value(error), at));
    }
}

/// A closure, keyed by its root path.
///
/// A bad root is reported, and the closure is still checked. A closure without all five
/// properties is checked no further. Otherwise each property is checked whatever is wrong with
/// the rest.
fn closure_record(
    root: &str,
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<ClosureRecord> {
    check_key_path(root, at, errors);
    let closure = object(
        value,
        &["trees", "packages", "bindings", "overrides", "providerSet"],
        &[],
        at,
        errors,
    )?;
    // `object` checked that all five exist, so each `get` finds its property.
    let trees = map(closure.get("trees")?, &at.key("trees"), errors, tree);
    let packages = map(
        closure.get("packages")?,
        &at.key("packages"),
        errors,
        package_record,
    );
    let bindings = array(
        closure.get("bindings")?,
        &at.key("bindings"),
        errors,
        binding,
    );
    // An override's `usedBy` names this closure's root or a package (vector
    // `override-names-other-root`).
    let overrides = array(
        closure.get("overrides")?,
        &at.key("overrides"),
        errors,
        |item, at, errors| override_entry(item, &[root], at, errors),
    );
    let provider_set = selection(closure.get("providerSet")?, &at.key("providerSet"), errors);
    Some(ClosureRecord {
        trees: trees?,
        packages: packages?,
        bindings: bindings?,
        overrides: overrides?,
        provider_set: provider_set?,
    })
}

/// A tree, keyed by its path: its usages and an optional version. A bad path is reported, and the
/// tree is still checked.
fn tree(
    path: &str,
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<Tree> {
    check_key_path(path, at, errors);
    let object = object(value, &["usages"], &["version"], at, errors)?;
    let version = optional(object, "version", at, errors, owned_string);
    let usages = object
        .get("usages")
        .and_then(|property| usages(property, &at.key("usages"), errors));
    Some(Tree {
        usages: usages?,
        version: version?,
    })
}

/// A usage, keyed by its resource and constraint.
///
/// `resource` and `versionConstraint` may be empty: `""` is a constraint, distinct from an absent
/// one (lock.md section 5). The usage is compared with the others whenever both can be read, even
/// if its result is invalid, as entries in the sources file are.
fn usage<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<(&'a str, Option<&'a str>)>, Option<Usage>) {
    let Some(object) = object(
        value,
        &["resource", "result"],
        &["versionConstraint"],
        at,
        errors,
    ) else {
        return (None, None);
    };
    let resource = object
        .get("resource")
        .and_then(|property| string(property, &at.key("resource"), errors));
    let constraint = optional(object, "versionConstraint", at, errors, string);
    let result = object
        .get("result")
        .and_then(|property| usage_result(property, &at.key("result"), errors));
    let key = resource.zip(constraint);
    let usage = match (resource, constraint, result) {
        (Some(resource), Some(constraint), Some(result)) => Some(Usage {
            resource: resource.to_owned(),
            version_constraint: constraint.map(str::to_owned),
            result,
        }),
        _ => None,
    };
    (key, usage)
}

/// A usage's `result`. A string outside the four results is `invalid-value`.
fn usage_result(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<UsageResult> {
    match string(value, at, errors)? {
        "satisfied" => Some(UsageResult::Satisfied),
        "overridden" => Some(UsageResult::Overridden),
        "unsupported" => Some(UsageResult::Unsupported),
        "unconstrained" => Some(UsageResult::Unconstrained),
        _ => {
            errors.push(FormatError::at(FormatCode::InvalidValue, at));
            None
        }
    }
}

/// A result as lock.md section 5 spells it. [`usage_result`] reads it.
fn result_text(result: UsageResult) -> &'static str {
    match result {
        UsageResult::Satisfied => "satisfied",
        UsageResult::Overridden => "overridden",
        UsageResult::Unsupported => "unsupported",
        UsageResult::Unconstrained => "unconstrained",
    }
}

/// A package's or a path binding's `kind`, as [`path_kind`] reads it.
fn kind_text(kind: PathKind) -> &'static str {
    match kind {
        PathKind::Live => "live",
        PathKind::Captured => "captured",
    }
}

/// A package's `source` as [`package_source`] reads it.
fn source_text(source: &PackageSource) -> &'static str {
    match source {
        PackageSource::Binding => "binding",
        PackageSource::ProviderSet => "providerSet",
    }
}

/// A package's `source`, `binding` or `providerSet`. Any other string is `invalid-value`.
fn package_source(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<PackageSource> {
    match string(value, at, errors)? {
        "binding" => Some(PackageSource::Binding),
        "providerSet" => Some(PackageSource::ProviderSet),
        _ => {
            errors.push(FormatError::at(FormatCode::InvalidValue, at));
            None
        }
    }
}

/// A package, keyed by its usage IRI.
///
/// An empty IRI is `invalid-value` at the package, and the package is still checked. Every
/// property is checked whatever is wrong with the others. Which properties a package needs
/// depends on its kind and source, so that is left to [`locked_package`].
fn package_record(
    iri: &str,
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<PackageRecord> {
    if iri.is_empty() {
        errors.push(FormatError::at(FormatCode::InvalidValue, at));
    }
    let object = object(
        value,
        &["kind", "origin", "source"],
        &["version", "digest", "usages"],
        at,
        errors,
    )?;
    let kind = object
        .get("kind")
        .and_then(|property| path_kind(property, &at.key("kind"), errors));
    let source = object
        .get("source")
        .and_then(|property| package_source(property, &at.key("source"), errors));
    let origin = object
        .get("origin")
        .and_then(|property| resolved_origin(property, &at.key("origin"), errors));
    let version = optional(object, "version", at, errors, owned_string);
    let digest = optional(object, "digest", at, errors, content_digest);
    let usages = optional(object, "usages", at, errors, usages);
    Some(PackageRecord {
        kind: kind?,
        source: source?,
        origin: origin?,
        version: version?,
        digest: digest?,
        usages: usages?,
    })
}

// ---- Record rules

/// Checks one closure against the record rules of lock.md section 8, and returns it in its strict
/// form if it breaks none.
///
/// Each fault gives one error. So a live package's path origin counts as using its tree even when
/// the package is otherwise inconsistent, and a package is compared with its binding only if it
/// fits a [`LockedPackage`].
fn record_rules(
    root: &str,
    closure: ClosureRecord,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<LockedClosure> {
    let ClosureRecord {
        trees,
        packages,
        bindings,
        overrides,
        provider_set,
    } = closure;
    let error_count = errors.len();
    let trees_at = at.key("trees");
    let packages_at = at.key("packages");
    let bindings_at = at.key("bindings");

    if !trees.contains_key(root) {
        errors.push(FormatError::at(FormatCode::MissingTree, at));
    }

    // The schema stage refused repeated IRIs, so each binding keeps its own entry.
    let bindings_by_iri: BTreeMap<&str, &Binding> = bindings
        .iter()
        .map(|binding| (binding.iri.as_str(), binding))
        .collect();

    // Check this before the loop below consumes `packages`. A binding for a package that is
    // inconsistent, or that comes from the provider set, is still used.
    for (index, binding) in bindings.iter().enumerate() {
        if !packages.contains_key(&binding.iri) {
            errors.push(FormatError::at(
                FormatCode::UnusedBinding,
                &bindings_at.index(index),
            ));
        }
    }

    let mut live_trees = BTreeSet::new();
    let mut locked_packages = BTreeMap::new();
    for (iri, record) in packages {
        let package_at = packages_at.key(&iri);
        let source_at = package_at.key("source");
        // `locked_package` consumes the record, so read what the rules need from it first.
        let source = record.source;
        if let (PathKind::Live, ResolvedOrigin::Path(path)) = (record.kind, &record.origin) {
            if !trees.contains_key(path) {
                errors.push(FormatError::at(
                    FormatCode::MissingTree,
                    &package_at.key("origin").key("path"),
                ));
            }
            live_trees.insert(path.clone());
        }

        let package = locked_package(record);
        if package.is_none() {
            errors.push(FormatError::at(
                FormatCode::InconsistentPackage,
                &package_at,
            ));
        }

        let binding = bindings_by_iri.get(iri.as_str());
        match source {
            PackageSource::Binding => match binding {
                None => errors.push(FormatError::at(FormatCode::MissingBinding, &source_at)),
                Some(binding) => {
                    if let Some(package) = &package
                        && !binding_agrees(&binding.origin, package)
                    {
                        errors.push(FormatError::at(FormatCode::BindingMismatch, &package_at));
                    }
                }
            },
            PackageSource::ProviderSet => {
                if binding.is_some() {
                    errors.push(FormatError::at(FormatCode::AmbiguousIri, &source_at));
                }
                if provider_set.is_none() {
                    errors.push(FormatError::at(FormatCode::MissingProviderSet, &source_at));
                }
            }
        }

        if let Some(package) = package {
            locked_packages.insert(iri, package);
        }
    }

    for (path, tree) in &trees {
        let live = live_trees.contains(path);
        // An unused tree is reported once, whatever its version.
        if path != root && !live {
            errors.push(FormatError::at(FormatCode::UnusedTree, &trees_at.key(path)));
        } else if tree.version.is_some() != live {
            errors.push(FormatError::at(
                FormatCode::InconsistentTree,
                &trees_at.key(path),
            ));
        }
    }

    if errors.len() > error_count {
        return None;
    }
    Some(LockedClosure {
        trees,
        packages: locked_packages,
        bindings,
        overrides,
        provider_set,
    })
}

/// Returns whether `package` is what a binding with `origin` resolves to (lock.md section 8,
/// `binding-mismatch`).
///
/// The package must have the binding's kind, and its origin must be the binding's. A Git binding
/// at a commit needs that commit. At a tag or a branch, any commit agrees. The package records the
/// commit it was resolved to, and the requested tag or branch stays in the binding (section 4).
fn binding_agrees(origin: &BindingOrigin, package: &LockedPackage) -> bool {
    match (origin, package) {
        (
            BindingOrigin::Path {
                path,
                kind: PathKind::Live,
            },
            LockedPackage::Live { path: recorded },
        ) => recorded == path,
        (
            BindingOrigin::Path {
                path,
                kind: PathKind::Captured,
            },
            LockedPackage::Captured {
                origin: ResolvedOrigin::Path(recorded),
                ..
            },
        ) => recorded == path,
        (
            BindingOrigin::Git(request),
            LockedPackage::Captured {
                origin: ResolvedOrigin::Git(recorded),
                ..
            },
        ) => {
            request.url == recorded.url
                && request.subdirectory == recorded.subdirectory
                && match &request.git_ref {
                    GitRef::Commit(commit) => *commit == recorded.commit,
                    GitRef::Tag(_) | GitRef::Branch(_) => true,
                }
        }
        (
            BindingOrigin::Archive(archive),
            LockedPackage::Captured {
                origin: ResolvedOrigin::Archive(recorded),
                ..
            },
        ) => recorded == archive,
        _ => false,
    }
}

/// The package `record` describes, or `None` if it fits no variant, which is
/// `inconsistent-package` (lock.md section 8).
///
/// A live package comes from a binding, has a path origin, and has no version, digest or usages.
/// A captured package from a binding has all three. A provider-set package has a version and a
/// digest, but no usages.
fn locked_package(record: PackageRecord) -> Option<LockedPackage> {
    match record {
        PackageRecord {
            kind: PathKind::Live,
            source: PackageSource::Binding,
            origin: ResolvedOrigin::Path(path),
            version: None,
            digest: None,
            usages: None,
        } => Some(LockedPackage::Live { path }),
        PackageRecord {
            kind: PathKind::Captured,
            source: PackageSource::Binding,
            origin,
            version: Some(version),
            digest: Some(digest),
            usages: Some(usages),
        } => Some(LockedPackage::Captured {
            origin,
            version,
            digest,
            usages,
        }),
        PackageRecord {
            kind: PathKind::Captured,
            source: PackageSource::ProviderSet,
            origin,
            version: Some(version),
            digest: Some(digest),
            usages: None,
        } => Some(LockedPackage::Provided {
            origin,
            version,
            digest,
        }),
        _ => None,
    }
}

// ---- Graph rules

/// Checks the graph rules of lock.md section 8 on one closure whose records passed the record
/// rules. `root` is the closure's root and `at` points to it.
///
/// Each usage must name a recorded package and record the result section 5 gives. Each override
/// must apply, which is checked only when every usage names a known package. Each package must be
/// reachable from the root's tree, and no package may be on a cycle.
fn graph_rules(root: &str, closure: &LockedClosure, at: &Pointer, errors: &mut Vec<FormatError>) {
    let trees_at = at.key("trees");
    let packages_at = at.key("packages");

    // Each usage list with the pointer to its `usages` and its owners (section 5). The record
    // rules leave every tree as the root's or a live package's, so these are all the lists.
    let mut usage_lists = Vec::new();
    for (path, tree) in &closure.trees {
        let mut owners = Vec::new();
        if path == root {
            owners.push(UsedBy::Root(path.clone()));
        }
        for (iri, package) in &closure.packages {
            if let LockedPackage::Live { path: origin } = package
                && origin == path
            {
                owners.push(UsedBy::Package(iri.clone()));
            }
        }
        usage_lists.push((trees_at.key(path).key("usages"), owners, &tree.usages));
    }
    for (iri, package) in &closure.packages {
        if let LockedPackage::Captured { usages, .. } = package {
            usage_lists.push((
                packages_at.key(iri).key("usages"),
                vec![UsedBy::Package(iri.clone())],
                usages,
            ));
        }
    }

    // The overrides the computed results use, whatever result is recorded.
    let mut applied = BTreeSet::new();
    let mut unknown = false;
    for (list_at, owners, usages) in usage_lists {
        for (i, usage) in usages.iter().enumerate() {
            if !closure.packages.contains_key(&usage.resource) {
                errors.push(FormatError::at(
                    FormatCode::UnknownPackage,
                    &list_at.index(i).key("resource"),
                ));
                unknown = true;
                continue;
            }
            let Some(bound) = bound_version(closure, &usage.resource) else {
                continue; // the record rules give every known package a version
            };
            let computed = result(
                &usage.resource,
                usage.version_constraint.as_deref(),
                &owners,
                bound,
                &closure.overrides,
                &mut applied,
            );
            if computed != Some(usage.result) {
                errors.push(FormatError::at(
                    FormatCode::InconsistentResult,
                    &list_at.index(i).key("result"),
                ));
            }
        }
    }

    if !unknown {
        let overrides_at = at.key("overrides");
        for i in (0..closure.overrides.len()).filter(|i| !applied.contains(i)) {
            errors.push(FormatError::at(
                FormatCode::UnusedOverride,
                &overrides_at.index(i),
            ));
        }
    }

    // Each package's uses. A live package uses what its tree uses. A provided package has no
    // edges, because its provider set counts as one unit (sources.md section 6).
    let mut uses = BTreeMap::<&str, Vec<&str>>::new();
    for (iri, package) in &closure.packages {
        let usages = match package {
            LockedPackage::Live { path } => match closure.trees.get(path) {
                Some(tree) => &tree.usages,
                None => continue,
            },
            LockedPackage::Captured { usages, .. } => usages,
            LockedPackage::Provided { .. } => continue,
        };
        uses.insert(iri, known_packages(closure, usages));
    }

    for iri in cycle_components(&uses).into_iter().flatten() {
        errors.push(FormatError::at(
            FormatCode::PackageCycle,
            &packages_at.key(iri),
        ));
    }

    // Walk from what the root's tree uses. A stack, not recursion, so a long chain can't
    // overflow the call stack.
    if let Some(root_tree) = closure.trees.get(root) {
        let mut stack = known_packages(closure, &root_tree.usages);
        let mut seen = BTreeSet::new();
        while let Some(iri) = stack.pop() {
            if seen.insert(iri)
                && let Some(next) = uses.get(iri)
            {
                stack.extend(next);
            }
        }
        for iri in closure
            .packages
            .keys()
            .filter(|iri| !seen.contains(iri.as_str()))
        {
            errors.push(FormatError::at(
                FormatCode::UnreachablePackage,
                &packages_at.key(iri),
            ));
        }
    }
}

/// The resources of `usages` that are packages recorded in `closure`. An unknown resource is
/// already an `unknown-package` error, so it has no place in the graph.
fn known_packages<'a>(closure: &LockedClosure, usages: &'a [Usage]) -> Vec<&'a str> {
    usages
        .iter()
        .map(|usage| usage.resource.as_str())
        .filter(|&resource| closure.packages.contains_key(resource))
        .collect()
}

/// The version bound to `iri` in `closure`: a live package's tree's version, or the package's own.
fn bound_version<'a>(closure: &'a LockedClosure, iri: &str) -> Option<&'a str> {
    match closure.packages.get(iri)? {
        LockedPackage::Live { path } => closure.trees.get(path)?.version.as_deref(),
        LockedPackage::Captured { version, .. } | LockedPackage::Provided { version, .. } => {
            Some(version)
        }
    }
}

// ---- Closure rules

/// What a package in a closure was resolved from: its effective binding, or the root's
/// provider-set selection (lock.md section 6). Two packages with equal inputs come from the same
/// kind of source and the same binding or selection.
#[derive(PartialEq)]
enum Input<'a> {
    Binding(&'a Binding),
    Selection(&'a ProviderSetSelection),
}

/// Checks the closure rules of lock.md section 8 on closures that passed the record and graph
/// rules. `at` points to `closures`.
///
/// The closures are taken in UTF-8 byte order of their roots, which is the order of the map.
/// Each is compared with the first earlier closure that records the same tree, the first that
/// records a version for it, or the first that records the same input for a package. A
/// difference is reported at the later closure, so one fault is reported once, where it is.
fn closure_rules(
    closures: &BTreeMap<String, LockedClosure>,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) {
    let mut first_trees = BTreeMap::new();
    let mut first_versions = BTreeMap::new();
    let mut earlier_closures = Vec::<&LockedClosure>::new();
    for (root, closure) in closures {
        let root_at = at.key(root);
        let trees_at = root_at.key("trees");
        for (path, tree) in &closure.trees {
            let first = first_trees.entry(path).or_insert(tree);
            let usages_differ = usages_as_set(&tree.usages) != usages_as_set(&first.usages);
            let version_differs = tree
                .version
                .as_ref()
                .is_some_and(|version| first_versions.entry(path).or_insert(version) != &version);
            if usages_differ || version_differs {
                errors.push(FormatError::at(
                    FormatCode::InconsistentTree,
                    &trees_at.key(path),
                ));
            }
        }

        let packages_at = root_at.key("packages");
        for (iri, package) in &closure.packages {
            let Some(current) = input(closure, iri, package) else {
                continue; // the record rules give every package its input
            };
            let first = earlier_closures.iter().find_map(|earlier| {
                let recorded = earlier.packages.get(iri)?;
                (input(earlier, iri, recorded).as_ref() == Some(&current)).then_some(recorded)
            });
            if first.is_some_and(|recorded| !record_matches(recorded, package)) {
                errors.push(FormatError::at(
                    FormatCode::InconsistentClosures,
                    &packages_at.key(iri),
                ));
            }
        }
        earlier_closures.push(closure);
    }
}

/// The input of `package`, recorded for `iri` in `closure`: the binding for `iri` for a live or
/// captured package, and the closure's selection for a provided one.
fn input<'a>(closure: &'a LockedClosure, iri: &str, package: &LockedPackage) -> Option<Input<'a>> {
    match package {
        LockedPackage::Live { .. } | LockedPackage::Captured { .. } => closure
            .bindings
            .iter()
            .find(|b| b.iri == iri)
            .map(Input::Binding),
        LockedPackage::Provided { .. } => closure.provider_set.as_ref().map(Input::Selection),
    }
}

/// The usages as a set of `resource` and constraint pairs. Closure rules compare usages this
/// way, so neither their order nor their results count.
fn usages_as_set(usages: &[Usage]) -> BTreeSet<(&str, Option<&str>)> {
    usages
        .iter()
        .map(|u| (u.resource.as_str(), u.version_constraint.as_deref()))
        .collect()
}

/// Whether two packages recorded for the same input are the same package: the same kind and
/// source, and the same `origin`, `version`, `digest` and usages (lock.md section 8). A live
/// package records only its path. Its version and usages are its tree's, which the tree rule
/// compares.
fn record_matches(a: &LockedPackage, b: &LockedPackage) -> bool {
    match (a, b) {
        (LockedPackage::Live { path: a_path }, LockedPackage::Live { path: b_path }) => {
            a_path == b_path
        }
        (
            LockedPackage::Captured {
                origin: a_origin,
                version: a_version,
                digest: a_digest,
                usages: a_usages,
            },
            LockedPackage::Captured {
                origin: b_origin,
                version: b_version,
                digest: b_digest,
                usages: b_usages,
            },
        ) => {
            a_origin == b_origin
                && a_version == b_version
                && a_digest == b_digest
                && usages_as_set(a_usages) == usages_as_set(b_usages)
        }
        (
            LockedPackage::Provided {
                origin: a_origin,
                version: a_version,
                digest: a_digest,
            },
            LockedPackage::Provided {
                origin: b_origin,
                version: b_version,
                digest: b_digest,
            },
        ) => a_origin == b_origin && a_version == b_version && a_digest == b_digest,
        _ => false,
    }
}

// ---- Writing
//
// Each function builds the JSON for one part of the lock, the reverse of the reader of the same
// name. Only arrays are sorted here. `write_json` sorts every object's keys.

/// A JSON object with these members.
fn json_object<const N: usize>(members: [(&str, JsonValue); N]) -> JsonValue {
    JsonValue::Object(
        members
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

/// A JSON string.
fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

/// A closure, with its bindings sorted by `iri` and its overrides by `usedBy`, then `iri`.
fn closure_json(closure: &LockedClosure) -> JsonValue {
    let trees = closure
        .trees
        .iter()
        .map(|(path, tree)| (path.clone(), tree_json(tree)))
        .collect();
    let packages = closure
        .packages
        .iter()
        .map(|(iri, package)| (iri.clone(), package_json(package)))
        .collect();
    let mut bindings: Vec<&Binding> = closure.bindings.iter().collect();
    bindings.sort_by(|a, b| a.iri.cmp(&b.iri));
    let mut overrides: Vec<&Override> = closure.overrides.iter().collect();
    overrides.sort_by(|a, b| override_key(a).cmp(&override_key(b)));
    json_object([
        ("trees", JsonValue::Object(trees)),
        ("packages", JsonValue::Object(packages)),
        (
            "bindings",
            JsonValue::Array(bindings.into_iter().map(binding_json).collect()),
        ),
        (
            "overrides",
            JsonValue::Array(overrides.into_iter().map(override_json).collect()),
        ),
        ("providerSet", selection_json(closure.provider_set.as_ref())),
    ])
}

/// A tree: its usages, and its version if it is a live package's directory.
fn tree_json(tree: &Tree) -> JsonValue {
    let mut members = JsonObject::from([("usages".to_owned(), usages_json(&tree.usages))]);
    if let Some(version) = &tree.version {
        members.insert("version".to_owned(), text(version));
    }
    JsonValue::Object(members)
}

/// Usages, sorted by resource and then constraint, with an absent constraint first.
fn usages_json(usages: &[Usage]) -> JsonValue {
    let mut sorted: Vec<&Usage> = usages.iter().collect();
    sorted.sort_by(|a, b| usage_key(a).cmp(&usage_key(b)));
    JsonValue::Array(sorted.into_iter().map(usage_json).collect())
}

/// A usage's key: its resource, then its constraint (lock.md sections 5 and 9). `None` sorts
/// before any `Some`, so an absent constraint comes first.
fn usage_key(usage: &Usage) -> (&str, Option<&str>) {
    (&usage.resource, usage.version_constraint.as_deref())
}

/// A usage. `versionConstraint` is written only if the usage has one, since `""` is a constraint.
fn usage_json(usage: &Usage) -> JsonValue {
    let mut members = JsonObject::from([
        ("resource".to_owned(), text(&usage.resource)),
        ("result".to_owned(), text(result_text(usage.result))),
    ]);
    if let Some(constraint) = &usage.version_constraint {
        members.insert("versionConstraint".to_owned(), text(constraint));
    }
    JsonValue::Object(members)
}

/// A package, with the properties its kind and source need (lock.md section 3).
fn package_json(package: &LockedPackage) -> JsonValue {
    match package {
        LockedPackage::Live { path } => json_object([
            ("kind", text(kind_text(PathKind::Live))),
            ("source", text(source_text(&PackageSource::Binding))),
            ("origin", json_object([("path", text(path))])),
        ]),
        LockedPackage::Captured {
            origin,
            version,
            digest,
            usages,
        } => json_object([
            ("kind", text(kind_text(PathKind::Captured))),
            ("source", text(source_text(&PackageSource::Binding))),
            ("origin", resolved_origin_json(origin)),
            ("version", text(version)),
            ("digest", digest_json(digest)),
            ("usages", usages_json(usages)),
        ]),
        LockedPackage::Provided {
            origin,
            version,
            digest,
        } => json_object([
            ("kind", text(kind_text(PathKind::Captured))),
            ("source", text(source_text(&PackageSource::ProviderSet))),
            ("origin", resolved_origin_json(origin)),
            ("version", text(version)),
            ("digest", digest_json(digest)),
        ]),
    }
}

/// A resolved origin: a path, Git at a commit, or an archive (lock.md section 4).
fn resolved_origin_json(origin: &ResolvedOrigin) -> JsonValue {
    match origin {
        ResolvedOrigin::Path(path) => json_object([("path", text(path))]),
        ResolvedOrigin::Git(git) => json_object([(
            "git",
            json_object([
                ("url", text(&git.url)),
                ("subdirectory", text(&git.subdirectory)),
                ("commit", text(&git.commit)),
            ]),
        )]),
        ResolvedOrigin::Archive(archive) => json_object([("archive", archive_json(archive))]),
    }
}

/// An archive: its path or URL, and the SHA-256 of the archive file.
fn archive_json(archive: &Archive) -> JsonValue {
    let (name, location) = match &archive.location {
        ArchiveLocation::Path(path) => ("path", path),
        ArchiveLocation::Url(url) => ("url", url),
    };
    json_object([(name, text(location)), ("sha256", text(&archive.sha256))])
}

/// A content digest. Its algorithm is always SHA-256.
fn digest_json(digest: &ContentDigest) -> JsonValue {
    json_object([
        ("format", text(&digest.format)),
        ("policy", text(&digest.policy)),
        ("algorithm", text("sha256")),
        ("value", text(&digest.sha256)),
    ])
}

/// A binding with the shape of a workspace binding: `iri` and `origin`, and `kind` for a path
/// origin (lock.md section 6). A Git binding keeps the commit, tag or branch it asked for.
fn binding_json(binding: &Binding) -> JsonValue {
    let iri = text(&binding.iri);
    match &binding.origin {
        BindingOrigin::Path { path, kind } => json_object([
            ("iri", iri),
            ("kind", text(kind_text(*kind))),
            ("origin", json_object([("path", text(path))])),
        ]),
        BindingOrigin::Git(git) => {
            let (name, reference) = match &git.git_ref {
                GitRef::Commit(commit) => ("commit", commit),
                GitRef::Tag(tag) => ("tag", tag),
                GitRef::Branch(branch) => ("branch", branch),
            };
            let git = json_object([
                ("url", text(&git.url)),
                ("subdirectory", text(&git.subdirectory)),
                (name, text(reference)),
            ]);
            json_object([("iri", iri), ("origin", json_object([("git", git)]))])
        }
        BindingOrigin::Archive(archive) => json_object([
            ("iri", iri),
            ("origin", json_object([("archive", archive_json(archive))])),
        ]),
    }
}

/// An override's key: its `usedBy`, then its `iri` (lock.md section 9).
fn override_key(entry: &Override) -> (&str, &str) {
    (entry.used_by.as_str(), &entry.iri)
}

/// An override, as in the sources file.
fn override_json(entry: &Override) -> JsonValue {
    json_object([
        ("usedBy", text(entry.used_by.as_str())),
        ("iri", text(&entry.iri)),
        ("constraint", text(&entry.constraint)),
        ("accept", text(&entry.accept)),
        ("reason", text(&entry.reason)),
    ])
}

/// A provider-set selection, or `null` for none.
fn selection_json(selection: Option<&ProviderSetSelection>) -> JsonValue {
    match selection {
        Some(selection) => json_object([
            ("path", text(&selection.path)),
            ("sha256", text(&selection.sha256)),
        ]),
        None => JsonValue::Null,
    }
}
