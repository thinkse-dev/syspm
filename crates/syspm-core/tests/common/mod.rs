//! Helpers shared by the integration tests.

// Each test file is its own crate and only uses some of these.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use syspm_core::JsonLimits;

/// The path of a fixture in the repository's `tests/fixtures` directory.
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

/// The canonical form of `path`, which is what `find_project_root` returns. It can differ from
/// `path` itself. For example, macOS temporary directories are reached through a symbolic link.
pub fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

/// Creates a file, along with any missing parent directories.
pub fn write_file(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Returns the JSON limits that a vector file writes as
/// `{"maxJsonBytes": .., "maxJsonDepth": ..}`, the names used in docs/specs/safety.md section 6.
pub fn json_limits(limits: &serde_json::Value) -> JsonLimits {
    let limit = |name: &str| usize::try_from(limits[name].as_u64().unwrap()).unwrap();
    JsonLimits {
        max_bytes: limit("maxJsonBytes"),
        max_depth: limit("maxJsonDepth"),
    }
}

/// Returns the bytes of a vector's document. A vector gives either its text, or
/// `{"hex": ".."}` for exact bytes such as invalid UTF-8.
pub fn document_bytes(bytes: &serde_json::Value) -> Vec<u8> {
    if let Some(text) = bytes.as_str() {
        return text.as_bytes().to_vec();
    }
    let hex = bytes["hex"].as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// Returns the shared-format vectors in tests/fixtures/shared-formats/cases.json.
pub fn shared_format_vectors() -> serde_json::Value {
    let text = fs::read_to_string(fixture("shared-formats/cases.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}
