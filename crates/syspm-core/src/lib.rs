//! The library behind syspm. All of the package-management logic lives here, so any front end
//! can use it.
//!
//! So far it reads and validates a project's `.project.json` and `.meta.json`, finds the project
//! root, lists the model files, gathers all of that into one report for `inspect`, and creates
//! the manifest of a new project. It also reads the shared resolution formats and checks the
//! values in them, and reads the sources file and provider-set descriptions. With those, it
//! resolves a workspace's path bindings into one closure per root, and reports the IRIs whose
//! packages differ between closures. It holds every JSON file it reads to the limits in
//! docs/specs/safety.md section 6, and resolution never follows a path through a symbolic link.
//! For a package directory, it finds the files in its included tree, checks their paths and
//! entries, and computes the tree's content digest. It builds a lock from a resolution, reads and
//! checks a lock, `.project-lock.json`, and checks a lock's freshness and the captured packages
//! it records. It also captures a package's included tree into a local object store, verifies
//! stored objects, and copies them out of the store.
//!
//! The four operations of docs/specs/modes.md (resolve, use, check and update) build on all of
//! this, and write the lock file only when its text changes. No command calls them yet.
//!
//! It can't fetch Git or archive origins or read KPAR archives yet.

mod constraint;
mod discover;
mod freshness;
mod included_tree;
mod init;
mod interchange;
mod lock;
mod operations;
mod report;
mod resolve;
mod shared_formats;
mod sources;
mod store;
mod tree_write;
mod validate;

pub use constraint::is_exact_constraint;
pub use discover::{
    DiscoverError, ModelFileScan, find_project_root, list_model_files, scan_model_files,
};
pub use freshness::{
    Change, Freshness, FreshnessError, ObjectResult, OriginResult, RootFreshness, Verification,
    VerifyError, check_freshness, labels, verify_captured,
};
pub use included_tree::{
    Excluded, IncludedTree, IncludedTreeError, Member, MemberPath, MemberPaths, PathWarning,
    TreeError, check_member_paths, read_included_tree, tree_digest, tree_manifest,
};
pub use init::{InitError, init_project};
pub use interchange::{
    AdditionalProperties, Checksum, ProjectManifest, ProjectMetadata, ProjectUsage,
    ReadManifestError, ReadMetadataError, read_manifest, read_metadata,
};
pub use lock::{
    Lock, LockFile, LockFileError, read_lock, read_lock_file, read_lock_in, write_lock,
    write_lock_file,
};
pub use operations::{
    Mode, OperationError, PreviewEntry, Report, RunOptions, Warning, check_lock, resolve_lock,
    update_lock, use_lock,
};
pub use report::{MetadataStatus, ProjectReport, inspect_project};
pub use resolve::{
    Choice, Closure, Cycle, Difference, Package, Resolution, ResolveError, ResolveLimits, Tree,
    Usage, UsageRequirement, UsageResult, Variant, VersionMismatch, resolve,
};
pub use shared_formats::{
    JsonLimits, JsonObject, JsonValue, ReadError, ValueError, check_commit, check_path,
    check_sha256, check_url, parse_json, read_document, write_json,
};
pub use sources::{
    Archive, ArchiveLocation, Binding, BindingOrigin, ContentDigest, FormatCode, FormatError,
    GitCommit, GitRef, GitRequest, InvalidDocument, Override, PathKind, Provided, ProviderSet,
    ProviderSetSelection, ReadFormatFileError, ResolvedOrigin, RootBinding, RootSelection,
    SourcesFile, UsedBy, read_provider_set, read_provider_set_file, read_sources,
    read_sources_file,
};
pub use store::{ObjectState, StoreError, capture, copy_object, verify_object};
pub use validate::{Diagnostic, Rule, Severity, validate_manifest, validate_metadata};
