//! The library behind syspm. All of the package-management logic lives here, so any front end
//! can use it.
//!
//! So far it reads and validates a project's `.project.json` and `.meta.json`, finds the project
//! root, lists the model files, gathers all of that into one report for `inspect`, and creates
//! the manifest of a new project. It also reads the shared resolution formats and checks the
//! values in them, the first step toward resolving dependencies.

mod discover;
mod init;
mod interchange;
mod report;
mod shared_formats;
mod validate;

pub use discover::{
    DiscoverError, ModelFileScan, find_project_root, list_model_files, scan_model_files,
};
pub use init::{InitError, init_project};
pub use interchange::{
    AdditionalProperties, Checksum, ProjectManifest, ProjectMetadata, ProjectUsage,
    ReadManifestError, ReadMetadataError, read_manifest, read_metadata,
};

pub use report::{MetadataStatus, ProjectReport, inspect_project};
pub use shared_formats::{
    JsonLimits, JsonObject, JsonValue, ReadError, ValueError, check_commit, check_path,
    check_sha256, check_url, parse_json, read_document,
};
pub use validate::{Diagnostic, Rule, Severity, validate_manifest, validate_metadata};
