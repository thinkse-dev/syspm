//! The operations of modes.md: resolve, use, check and update, each run for a selection of the
//! listed roots in one of the four modes. They share the order of checks of section 3: the selection,
//! then the lock (section 4), then freshness, then resolving (section 5), then obtaining and
//! verifying (section 7). Each ends in a [`Report`] or one [`OperationError`].

use crate::freshness::{
    Change, FreshnessError, ObjectResult, OriginResult, RootFreshness, VerifyError,
    check_freshness, labels, verify_captured,
};
use crate::lock::{LOCK_FILE, Lock, LockFile, LockFileError, read_lock_in, write_lock_file};
use crate::resolve::{Package, Plan, ResolveError, ResolveLimits, SOURCES_FILE, resolve_with};
use crate::sources::{
    ContentDigest, InvalidDocument, ReadFormatFileError, ResolvedOrigin, SourcesFile,
    read_sources_file,
};
use crate::store::{StoreError, capture};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

/// The two switches of modes.md section 1. The default is neither: the default mode. Both
/// together are frozen.
#[derive(Debug, Clone, PartialEq, Eq, Copy, Default)]
pub struct Mode {
    /// The lock must exist, be valid and be fresh, and is never written.
    pub locked: bool,
    /// No network request is made. Content comes from the workspace or the object store.
    pub offline: bool,
}

/// What an operation runs on, and how.
#[derive(Debug, Clone, Copy)]
pub struct RunOptions<'a> {
    /// The workspace directory, holding `.project-sources.json` and `.project-lock.json`.
    pub workspace: &'a Path,
    /// The object store directory.
    pub store: &'a Path,
    /// The mode to run in.
    pub mode: Mode,
    /// The selected roots, each a listed root. `None` selects every listed root (modes.md
    /// section 2).
    pub roots: Option<&'a [String]>,
    /// The limits for every file read, and for each closure.
    pub limits: ResolveLimits,
}

/// What a successful run did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    /// Whether the lock file was written. It is written only when its text changes.
    pub lock_written: bool,
    /// The IRIs whose objects this run wrote to the store, in IRI order.
    pub store_written: Vec<String>,
    /// The warnings, in the order the run found them (modes.md section 11).
    pub warnings: Vec<Warning>,
    /// The labels every run carries (modes.md section 9, freshness.md section 8).
    pub labels: Vec<String>,
    /// Update only: each package whose `origin`, `version` or `digest` the run changed (modes.md
    /// section 8). Empty for the other operations, and when update had no lock to compare with.
    pub preview: Vec<PreviewEntry>,
}

/// One package an update changed, in one closure (modes.md section 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEntry {
    /// The root whose closure records the package.
    pub root: String,
    /// The package's IRI.
    pub iri: String,
    /// The fields that changed, among `digest`, `origin` and `version`, in that order.
    pub changed: Vec<&'static str>,
    /// The package the lock recorded, if it recorded one.
    pub old: Option<Package>,
    /// The package the lock records now, if it still records one.
    pub new: Option<Package>,
}

/// A warning of modes.md section 11. Warnings never change the outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// A captured path package's source now gives another digest. The stored object is used,
    /// and a refresh is available.
    SourceChanged { iri: String },
    /// A captured path package's source holds no package. The stored object is used.
    SourceMissing { iri: String },
    /// A listed root that isn't selected has a stale or missing closure, which the run leaves as
    /// it is.
    ClosureStale { root: String },
    /// In locked mode, the run wrote this IRI's object to the store.
    StoreWritten { iri: String },
}

impl Warning {
    /// The warning's code from modes.md section 11.
    pub fn code(&self) -> &'static str {
        match self {
            Self::SourceChanged { .. } => "source-changed",
            Self::SourceMissing { .. } => "source-missing",
            Self::ClosureStale { .. } => "closure-stale",
            Self::StoreWritten { .. } => "store-written",
        }
    }
}

/// The code, then the IRI or root it names: `source-changed <iri>`.
impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceChanged { iri }
            | Self::SourceMissing { iri }
            | Self::StoreWritten { iri } => {
                write!(f, "{} {iri}", self.code())
            }
            Self::ClosureStale { root } => {
                write!(f, "{} {root}", self.code())
            }
        }
    }
}

/// Why an operation failed. A failed run never writes the lock (modes.md section 3).
#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    /// A selected root isn't listed in the sources file. A usage error.
    #[error("root {root} is not listed in the sources file")]
    RootNotListed { root: String },
    /// There is no lock, and the operation needs one: locked mode, or check.
    #[error("no lock at {}", path.display())]
    LockMissing { path: PathBuf },
    /// The lock isn't fresh for the selection, and the operation may not resolve: locked mode,
    /// or check. `roots` are the selected roots that aren't fresh, in root order. It is empty
    /// when only the workspace check fails.
    #[error("the lock at {} is stale for the selected roots", path.display())]
    LockStale { path: PathBuf, roots: Vec<String> },
    /// The lock fails validation, and the operation may not replace it (modes.md section 4).
    #[error("the lock at {} is invalid", path.display())]
    LockInvalid {
        path: PathBuf,
        source: InvalidDocument,
    },
    /// The lock's `format` is unknown. No operation replaces it.
    #[error("the lock at {} has an unsupported format", path.display())]
    LockUnsupported {
        path: PathBuf,
        source: InvalidDocument,
    },
    /// Freshness couldn't be checked: an input can't be read.
    #[error(transparent)]
    Freshness(#[from] FreshnessError),
    /// Resolution failed.
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    /// Verification couldn't be done: the store or a source can't be read safely.
    #[error(transparent)]
    Verify(#[from] VerifyError),
    /// An object couldn't be written to the store.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The lock file couldn't be read or written.
    #[error(transparent)]
    LockFile(#[from] LockFileError),
    /// Offline, a package's content needs the network.
    #[error("the content of {iri} needs the network")]
    NetworkRequired { iri: String },
    /// A captured package's object is missing and can't be obtained as recorded.
    #[error("the stored object of {iri} is missing and cannot be obtained as recorded")]
    ObjectMissing { iri: String },
    /// A stored object doesn't have the recorded digest. This is an integrity failure.
    #[error("the stored object of {iri} doesn't have the recorded digest")]
    ObjectContentChanged { iri: String },
    /// Update can't run in locked mode, which never writes the lock (modes.md section 8). A usage
    /// error, given before anything is read.
    #[error("update can't run in locked mode")]
    UpdateInLockedMode,
}

impl OperationError {
    /// The error's code from modes.md section 11, or the code of the error it wraps. A root that
    /// isn't listed and an I/O error have no code in the specifications.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::RootNotListed { .. } | Self::Verify(VerifyError::Io { .. }) => None,
            Self::LockMissing { .. } => Some("lock-missing"),
            Self::LockStale { .. } => Some("lock-stale"),
            Self::LockInvalid { .. } => Some("lock-invalid"),
            Self::LockUnsupported { .. } => Some("lock-unsupported"),
            Self::Freshness(error) => Some(error.code()),
            Self::Resolve(error) => Some(error.code()),
            Self::Verify(VerifyError::Store(error)) | Self::Store(error) => error.code(),
            Self::Verify(VerifyError::PathThroughLink { .. }) => Some("path-through-link"),
            Self::LockFile(error) => error.code(),
            Self::NetworkRequired { .. } => Some("network-required"),
            Self::ObjectMissing { .. } => Some("object-missing"),
            Self::ObjectContentChanged { .. } => Some("object-content-changed"),
            Self::UpdateInLockedMode => Some("update-in-locked-mode"),
        }
    }

    /// Whether this is a usage error, exit code 2, rather than a failure, exit code 1.
    pub fn is_usage(&self) -> bool {
        matches!(self, Self::RootNotListed { .. } | Self::UpdateInLockedMode)
    }
}

/// Which operation is running, for the rules of modes.md section 4 that differ by operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    /// Makes the lock answer the current inputs. Only it replaces an invalid lock.
    Resolve,
    /// Resolves if needed and allowed, then obtains and verifies the selected closures' objects.
    Use,
    /// Reports freshness and verification. It never resolves, so it needs a fresh lock.
    Check,
    /// Resolves again with named captured bindings, or all, no longer kept as recorded.
    Update,
}

/// The lock as the operation finds it, once the shared checks pass.
enum Start {
    /// Fresh for the selection: nothing to resolve.
    Fresh(Lock),
    /// Stale for the selection: resolve the selected roots against it.
    Stale(Lock),
    /// No lock: resolve every listed root.
    Missing,
    /// An invalid lock that this explicit resolve replaces: every listed root, from scratch.
    Invalid,
}

/// What the shared checks found.
struct Prepared {
    /// The sources file, for the labels and for update.
    sources: SourcesFile,
    /// The selected roots, in UTF-8 byte order, without duplicates. Each is listed.
    selected: Vec<String>,
    /// The lock as found.
    start: Start,
    /// The listed roots that aren't selected and aren't fresh, in root order. Each is a
    /// `closure-stale` warning unless the run resolves it. Empty without a valid lock.
    others: Vec<String>,
}

/// Runs the checks every operation shares, modes.md sections 3 and 4, up to resolving.
///
/// In order: the lock is read, and an unsupported lock, an invalid one that `operation` may not
/// replace, or a missing one that it needs, stops the run. Then the sources file is read and the
/// selection checked: every selected root must be listed. Then, with a valid lock, freshness is
/// checked: an error stops the run, and a lock that isn't fresh for the selection is
/// `lock-stale` for check or in locked mode.
///
/// Two consequences of that order. The lock's own outcome comes before the sources file is read,
/// so an unsupported lock wins over a broken sources file, and a missing lock in locked mode wins
/// over an unlisted root. Freshness runs only with a valid lock: with no
/// lock, a missing live package is found later by resolution, with the same code.
fn prepare(options: &RunOptions, operation: Operation) -> Result<Prepared, OperationError> {
    let RunOptions {
        workspace,
        mode,
        roots,
        limits,
        ..
    } = *options;
    let path = workspace.join(LOCK_FILE);

    // Section 4 first, so the lock's own outcome doesn't depend on anything else.
    // A valid lock, or the start to use without one.
    let lock = match read_lock_in(workspace, limits.json)? {
        LockFile::Unsupported(source) => {
            return Err(OperationError::LockUnsupported { path, source });
        }
        LockFile::Invalid(source) if operation != Operation::Resolve || mode.locked => {
            return Err(OperationError::LockInvalid { path, source });
        }
        LockFile::Absent if operation == Operation::Check || mode.locked => {
            return Err(OperationError::LockMissing { path });
        }
        LockFile::Invalid(_) => Err(Start::Invalid),
        LockFile::Absent => Err(Start::Missing),
        LockFile::Valid(lock) => Ok(lock),
    };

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

    let mut selected: Vec<String> = roots.map_or_else(|| sources.roots.clone(), <[String]>::to_vec);
    selected.sort();
    selected.dedup();
    if let Some(root) = selected.iter().find(|root| !sources.roots.contains(*root)) {
        return Err(OperationError::RootNotListed { root: root.clone() });
    }

    let lock = match lock {
        Ok(lock) => lock,
        Err(start) => {
            return Ok(Prepared {
                sources,
                selected,
                start,
                others: Vec::new(),
            });
        }
    };

    let freshness = check_freshness(workspace, Some(&lock), limits)?;
    let not_fresh = |root: &String| freshness.roots().get(root) != Some(&RootFreshness::Fresh);
    let stale: Vec<String> = selected.iter().filter(|r| not_fresh(r)).cloned().collect();
    let workspace_check_fails = freshness.changes().iter().any(|change| {
        matches!(
            change,
            Change::UnrecordedOverride { .. } | Change::UnrecordedRootBinding { .. }
        )
    });
    let others: Vec<String> = freshness
        .roots()
        .keys()
        .filter(|root| !selected.contains(root) && not_fresh(root))
        .cloned()
        .collect();

    let start = if stale.is_empty() && !workspace_check_fails {
        Start::Fresh(lock)
    } else if operation == Operation::Check || mode.locked {
        return Err(OperationError::LockStale { path, roots: stale });
    } else {
        Start::Stale(lock)
    };
    Ok(Prepared {
        sources,
        selected,
        start,
        others,
    })
}

/// Resolves by `plan`, captures every captured path package it read, and writes the lock if its
/// text changed. Returns the new lock.
fn resolve_and_write(
    options: &RunOptions,
    plan: &Plan,
    report: &mut Report,
) -> Result<Lock, OperationError> {
    let RunOptions {
        workspace,
        store,
        limits,
        ..
    } = options;
    let (resolution, read) = resolve_with(workspace, *limits, plan)?;
    for entry in read {
        if capture(
            store,
            &workspace.join(&entry.path),
            &entry.digest,
            limits.json,
        )? {
            report.store_written.push(entry.iri);
        }
    }
    report.store_written.dedup();

    let lock = Lock::from(resolution);
    report.lock_written = write_lock_file(workspace, &lock, limits.json)?;

    Ok(lock)
}

/// Resolves when `start` needs it (modes.md section 5), captures what resolution read, and
/// writes the lock if its text changed. Returns the lock the run goes on with.
///
/// A stale lock is resolved again minimally, for the selected roots only. A missing or invalid
/// one is resolved from scratch, for every listed root. Every captured path package resolution
/// read is captured before the lock is written, so a failure leaves the lock as it was. There
/// is no locked branch: [`prepare`] has already refused a lock that locked mode can't use.
fn resolve_if_needed(
    options: &RunOptions,
    start: Start,
    selected: &[String],
    report: &mut Report,
) -> Result<Lock, OperationError> {
    let RunOptions { mode, .. } = options;

    let kept = match start {
        Start::Fresh(lock) => return Ok(lock),
        Start::Stale(lock) => Some(lock),
        Start::Missing | Start::Invalid => None,
    };
    let plan = Plan {
        // Against a kept lock, only the selection. From scratch, every listed root.
        roots: kept.as_ref().map(|_| selected),
        kept: kept.as_ref(),
        offline: mode.offline,
        ..Plan::default()
    };

    resolve_and_write(options, &plan, report)
}

/// Makes the lock answer the current inputs for the selected roots (modes.md section 5).
///
/// A lock fresh for the selection is left alone. Otherwise it is resolved again, minimally, or
/// from scratch when it is missing or invalid, and written only if its text changed. Locked mode
/// never resolves: a missing or stale lock is `lock-missing` or `lock-stale`. A stale closure of
/// a root that isn't selected is the warning `closure-stale <root>`.
pub fn resolve_lock(options: &RunOptions) -> Result<Report, OperationError> {
    let Prepared {
        sources,
        selected,
        start,
        others,
    } = prepare(options, Operation::Resolve)?;
    let mut report = Report {
        labels: labels(&sources),
        ..Report::default()
    };
    resolve_if_needed(options, start, &selected, &mut report)?;
    report.warnings.extend(
        others
            .into_iter()
            .map(|root| Warning::ClosureStale { root }),
    );
    Ok(report)
}

/// Every captured and provided package of the selected closures, each (IRI, digest) once, in
/// IRI order, with the root it was taken from (modes.md section 7).
fn packages_to_verify<'a>(
    lock: &'a Lock,
    selected: &'a [String],
) -> Vec<(&'a str, &'a str, &'a ResolvedOrigin, &'a ContentDigest)> {
    let mut result = Vec::new();

    for root in selected {
        let Some(closure) = lock.closures().get(root) else {
            continue;
        };

        result.extend(
            closure
                .packages
                .iter()
                .filter_map(|(iri, package)| match package {
                    Package::Captured { origin, digest, .. }
                    | Package::Provided { origin, digest, .. } => {
                        Some((iri.as_str(), root.as_str(), origin, digest))
                    }
                    Package::Live { .. } => None,
                }),
        );
    }

    result.sort_by_key(|&(iri, root, _, _)| (iri, root));
    result.dedup_by(|a, b| a.0 == b.0 && a.3.sha256 == b.3.sha256);

    result
}

/// Obtains and verifies every captured and provided package of the selected closures (modes.md
/// section 7), in IRI order. The first package that fails stops the run.
///
/// A verified object is used. Only then is a changed or missing path source reported, as the
/// warning `source-changed` or `source-missing`. A changed or invalid object is
/// `object-content-changed`. A missing object is captured again from a path source that still
/// gives the recorded digest, with `store-written` in locked mode. From any other path source it
/// is `object-missing`. A missing Git object is `network-required` offline, and otherwise
/// `object-missing`, since Git content can't be fetched yet. A missing archive object is
/// `object-missing` too.
fn obtain_and_verify(
    options: &RunOptions,
    lock: &Lock,
    selected: &[String],
    report: &mut Report,
) -> Result<(), OperationError> {
    let RunOptions {
        workspace,
        store,
        mode,
        limits,
        ..
    } = options;
    let results = verify_captured(workspace, store, lock, limits.json)?;
    for (iri, root, origin, digest) in packages_to_verify(lock, selected) {
        // Can't panic: every closure has an entry, with a result for each captured or provided
        // package.
        let verification = &results[root][iri];
        match (&verification.object, origin) {
            (ObjectResult::Verified, _) => report
                .warnings
                .extend(source_warning(iri, &verification.origin)),
            (ObjectResult::ContentChanged { .. } | ObjectResult::Invalid(_), _) => {
                return Err(OperationError::ObjectContentChanged {
                    iri: iri.to_owned(),
                });
            }
            (ObjectResult::Missing, ResolvedOrigin::Path(path)) => {
                if verification.origin != OriginResult::SourceUnchanged {
                    return Err(OperationError::ObjectMissing {
                        iri: iri.to_owned(),
                    });
                }
                if capture(store, &workspace.join(path), digest, limits.json)? {
                    report.store_written.push(iri.to_owned());
                    if mode.locked {
                        report.warnings.push(Warning::StoreWritten {
                            iri: iri.to_owned(),
                        });
                    }
                }
            }
            (ObjectResult::Missing, ResolvedOrigin::Git(_)) if mode.offline => {
                return Err(OperationError::NetworkRequired {
                    iri: iri.to_owned(),
                });
            }
            // Neither Git nor archive content can be fetched yet.
            (ObjectResult::Missing, ResolvedOrigin::Git(_) | ResolvedOrigin::Archive(_)) => {
                return Err(OperationError::ObjectMissing {
                    iri: iri.to_owned(),
                });
            }
        }
    }

    // Resolving may already have written some objects.
    report.store_written.sort();
    report.store_written.dedup();
    Ok(())
}

/// Resolves if needed and allowed, as [`resolve_lock`] does, then obtains and verifies every
/// captured and provided package of the selected closures (modes.md section 7).
///
/// A missing object is captured again from a path source that still gives the recorded digest.
/// In locked mode each object written to the store is the warning `store-written <iri>`. A
/// verified object whose path source changed or is gone is used, with the warning
/// `source-changed` or `source-missing`. A changed object, or a missing one that can't be
/// obtained as recorded, fails the run.
pub fn use_lock(options: &RunOptions) -> Result<Report, OperationError> {
    let Prepared {
        sources,
        selected,
        start,
        others,
    } = prepare(options, Operation::Use)?;
    let mut report = Report {
        labels: labels(&sources),
        ..Report::default()
    };
    let lock = resolve_if_needed(options, start, &selected, &mut report)?;
    obtain_and_verify(options, &lock, &selected, &mut report)?;
    report.warnings.extend(
        others
            .into_iter()
            .map(|root| Warning::ClosureStale { root }),
    );
    Ok(report)
}

/// The warning for a verified object's origin: `source-changed` or `source-missing` for a path
/// source that no longer gives the recorded digest, and none otherwise.
fn source_warning(iri: &str, origin: &OriginResult) -> Option<Warning> {
    match origin {
        // A source with tree errors no longer gives the recorded digest (modes.md section 7).
        OriginResult::SourceChanged { .. } | OriginResult::SourceInvalid(_) => {
            Some(Warning::SourceChanged {
                iri: iri.to_owned(),
            })
        }
        OriginResult::SourceMissing => Some(Warning::SourceMissing {
            iri: iri.to_owned(),
        }),
        OriginResult::SourceUnchanged | OriginResult::Immutable => None,
    }
}

/// Reports freshness and verification for the selected roots (modes.md sections 2 and 7). It
/// never resolves, obtains or writes anything, and behaves the same in every mode.
///
/// A lock that isn't fresh for the selection is `lock-missing` or `lock-stale`. Then every
/// captured and provided package of the selected closures is verified, in IRI order: a missing
/// object is `object-missing`, and a changed one `object-content-changed`. A changed or missing
/// path source is only a warning, and so is a stale closure of a root that isn't selected.
pub fn check_lock(options: &RunOptions) -> Result<Report, OperationError> {
    let RunOptions {
        workspace,
        store,
        limits,
        ..
    } = options;
    let Prepared {
        sources,
        selected,
        start,
        others,
    } = prepare(options, Operation::Check)?;
    let Start::Fresh(lock) = start else {
        unreachable!("prepare gives check only a fresh lock");
    };
    let mut report = Report {
        labels: labels(&sources),
        ..Report::default()
    };
    let results = verify_captured(workspace, store, &lock, limits.json)?;
    for (iri, root, _, _) in packages_to_verify(&lock, &selected) {
        let verification = &results[root][iri];
        match verification.object {
            ObjectResult::Verified => report
                .warnings
                .extend(source_warning(iri, &verification.origin)),
            ObjectResult::ContentChanged { .. } | ObjectResult::Invalid(_) => {
                return Err(OperationError::ObjectContentChanged {
                    iri: iri.to_owned(),
                });
            }
            ObjectResult::Missing => {
                // Check never obtains, so a missing object fails, whatever its origin.
                return Err(OperationError::ObjectMissing {
                    iri: iri.to_owned(),
                });
            }
        }
    }
    report.warnings.extend(
        others
            .into_iter()
            .map(|root| Warning::ClosureStale { root }),
    );
    Ok(report)
}

/// Resolves again with the captured bindings of `targets`, or of every bound IRI when `None`, no
/// longer kept as recorded, and previews the result (modes.md section 8).
///
/// In locked mode it is a usage error, before anything is read. An invalid or unsupported lock
/// stops it, and with no lock it resolves every listed root from scratch, without a preview.
/// Otherwise it always resolves, fresh lock or not: the selected roots, and every listed root
/// whose closure records a binding of a target, so that one binding never gives two packages. A
/// root that holds the target with its own root binding is left alone. The lock is written only
/// if its text changed. A target that no binding names unpins nothing (an assumption: the
/// specification doesn't say).
pub fn update_lock(
    options: &RunOptions,
    targets: Option<&[String]>,
) -> Result<Report, OperationError> {
    let RunOptions { mode, .. } = options;

    if mode.locked {
        return Err(OperationError::UpdateInLockedMode);
    }

    let Prepared {
        sources,
        selected,
        start,
        others,
    } = prepare(options, Operation::Update)?;

    let unpinned: BTreeSet<String> = match targets {
        Some(targets) => targets.iter().cloned().collect(),
        None => sources
            .bindings
            .iter()
            .map(|b| b.iri.clone())
            .chain(
                sources
                    .root_bindings
                    .iter()
                    .map(|rb| rb.binding.iri.clone()),
            )
            .collect(),
    };

    let kept = match start {
        Start::Fresh(lock) | Start::Stale(lock) => Some(lock),
        Start::Missing | Start::Invalid => None,
    };

    let held = |root: &str, iri: &str| {
        sources
            .root_bindings
            .iter()
            .any(|rb| rb.root == root && rb.binding.iri == iri)
    };

    // The selection, plus every listed root whose closure records a binding for an unpinned IRI
    // that a root binding of that root doesn't hold (section 8).
    let resolved: Vec<String> = match &kept {
        None => Vec::new(), // from scratch: the plan resolves every listed root
        Some(lock) => {
            let mut roots = selected.clone();
            roots.extend(
                lock.closures()
                    .iter()
                    .filter(|(root, closure)| {
                        sources.roots.contains(*root)
                            && closure
                                .bindings
                                .iter()
                                .any(|b| unpinned.contains(&b.iri) && !held(root, &b.iri))
                    })
                    .map(|(root, _)| root.clone()),
            );
            roots.sort();
            roots.dedup();
            roots
        }
    };
    let plan = Plan {
        roots: kept.as_ref().map(|_| resolved.as_slice()),
        kept: kept.as_ref(),
        unpinned,
        offline: mode.offline,
    };

    let mut report = Report {
        labels: labels(&sources),
        ..Report::default()
    };
    let lock = resolve_and_write(options, &plan, &mut report)?;
    if let Some(old) = &kept {
        report.preview = preview(old, &lock);
    }
    report.warnings.extend(
        others
            .into_iter()
            .filter(|root| !resolved.contains(root))
            .map(|root| Warning::ClosureStale { root }),
    );
    Ok(report)
}

/// The preview of an update (modes.md section 8): for each root in both locks, in root order, each
/// IRI either records, in IRI order, with the fields among `digest`, `origin` and `version` that
/// differ. A package only one lock records differs in every field the other has.
fn preview(old: &Lock, new: &Lock) -> Vec<PreviewEntry> {
    let mut entries = Vec::new();
    for (root, before) in old.closures() {
        let Some(after) = new.closures().get(root) else {
            continue;
        };
        let iris: BTreeSet<&String> = before
            .packages
            .keys()
            .chain(after.packages.keys())
            .collect();
        for iri in iris {
            let (old, new) = (before.packages.get(iri), after.packages.get(iri));
            let mut changed = Vec::new();
            if digest_of(old) != digest_of(new) {
                changed.push("digest");
            }
            if origin_of(old) != origin_of(new) {
                changed.push("origin");
            }
            if version_of(old) != version_of(new) {
                changed.push("version");
            }
            if !changed.is_empty() {
                entries.push(PreviewEntry {
                    root: root.clone(),
                    iri: iri.clone(),
                    changed,
                    old: old.cloned(),
                    new: new.cloned(),
                });
            }
        }
    }
    entries
}

/// A package's digest. A live package has none.
fn digest_of(package: Option<&Package>) -> Option<&ContentDigest> {
    match package? {
        Package::Captured { digest, .. } | Package::Provided { digest, .. } => Some(digest),
        Package::Live { .. } => None,
    }
}

/// A package's origin. A live package's is its path.
fn origin_of(package: Option<&Package>) -> Option<ResolvedOrigin> {
    match package? {
        Package::Captured { origin, .. } | Package::Provided { origin, .. } => Some(origin.clone()),
        Package::Live { path } => Some(ResolvedOrigin::Path(path.clone())),
    }
}

/// A package's version. A live package's is in its tree, not the package.
fn version_of(package: Option<&Package>) -> Option<&str> {
    match package? {
        Package::Captured { version, .. } | Package::Provided { version, .. } => Some(version),
        Package::Live { .. } => None,
    }
}
