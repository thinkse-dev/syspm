//! Tests reading an included tree from a directory (docs/specs/included-tree.md sections 2 to 5)
//! against the vectors in tests/fixtures/included-tree/: `selection/`, the directory cases of
//! `entries/`, and `digest/`. Each case's tree is built in a temporary directory.
//!
//! Errors are compared as sorted lists, with the paths inside each error sorted too, because the
//! specification doesn't fix their order.

mod common;

use common::{document_bytes, fixture};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use syspm_core::{
    IncludedTree, IncludedTreeError, JsonLimits, TreeError, read_included_tree, tree_digest,
};
use tempfile::TempDir;

/// The `entries/` cases that need support that doesn't exist yet, with what each needs. A test
/// fails if one of them stops existing, so the list can't go stale.
const SKIPPED_ENTRIES: &[(&str, &str)] = &[
    ("directory-checkout-filtered", "needs Git"),
    ("git-tree-blobs", "needs Git"),
    ("git-links-and-submodules", "needs Git"),
    ("archive-unix-deflate", "needs archive support"),
    ("archive-dos-stored", "needs archive support"),
    ("archive-name-encoding", "needs archive support"),
    ("archive-undeclared-utf8-macos", "needs archive support"),
    ("archive-unicode-path-field", "needs archive support"),
    ("archive-unicode-path-field-ok", "needs archive support"),
    ("archive-links-and-special", "needs archive support"),
    ("archive-unsafe-names", "needs archive support"),
    ("archive-encrypted", "needs archive support"),
    ("archive-duplicate-names", "needs archive support"),
    ("archive-file-directory-conflict", "needs archive support"),
    ("archive-inconsistent-entry-type", "needs archive support"),
    ("archive-header-and-data-errors", "needs archive support"),
];

/// Entry types the tests can't create without root, so `directory-special-entries` leaves them
/// out, along with the errors they would give.
#[cfg(unix)]
const UNCREATABLE_TYPES: &[&str] = &["char-device", "block-device"];

/// The names S3 excludes. The policy file lists S3's and S4's names together.
const S3_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".bzr",
    ".jj",
    "_darcs",
    ".fslckout",
    "_FOSSIL_",
];

/// An error as the vectors write it: its rule, the paths it names, and for
/// `recorded-path-excluded`, the rule that excluded the path.
type Finding = (String, Vec<String>, Option<String>);

/// The parsed JSON file at `path`.
fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// The vector file of one group, such as `selection`.
fn vectors(group: &str) -> Value {
    read_json(&fixture(&format!("included-tree/{group}/cases.json")))
}

/// Every case of one group, in file order.
fn cases(group: &str) -> Vec<Value> {
    let cases = vectors(group)["cases"].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "no {group} vectors");
    cases
}

/// The SHA-256 of `bytes`, as 64 lowercase hexadecimal digits.
fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Writes each file of a `files` map (a path mapped to text or `{"hex": ..}`) below `dir`.
fn write_files(dir: &Path, files: &Value) {
    for (path, bytes) in files.as_object().unwrap() {
        let full = dir.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, document_bytes(bytes)).unwrap();
    }
}

/// Reads the tree at `root` with the default JSON limits.
fn read(root: &Path) -> Result<IncludedTree, IncludedTreeError> {
    read_included_tree(root, JsonLimits::default())
}

/// Reads a tree that must be valid, naming the case if it isn't.
fn read_valid(root: &Path, name: &str) -> IncludedTree {
    match read(root) {
        Ok(tree) => tree,
        Err(error) => panic!("{name}: expected a valid tree, got {error:?}"),
    }
}

/// Reads a tree that must be invalid, and returns its errors.
fn read_invalid(root: &Path, name: &str) -> Vec<TreeError> {
    match read(root) {
        Ok(tree) => panic!(
            "{name}: expected errors, got members {:?}",
            member_paths(&tree)
        ),
        Err(IncludedTreeError::Invalid {
            root: reported,
            errors,
        }) => {
            assert_eq!(reported, root, "{name}: the error names the root");
            errors
        }
        Err(error) => panic!("{name}: expected tree errors, got {error:?}"),
    }
}

/// The canonical paths of a tree's members, in its order.
fn member_paths(tree: &IncludedTree) -> Vec<&str> {
    tree.members
        .iter()
        .map(|member| member.path.as_str())
        .collect()
}

/// A tree's exclusions, as `(path, rule)` pairs in its order.
fn exclusions(tree: &IncludedTree) -> Vec<(&str, &str)> {
    tree.excluded
        .iter()
        .map(|excluded| (excluded.path(), excluded.rule()))
        .collect()
}

/// Sorts findings, and the paths inside each one. Rust compares `String`s by their bytes.
fn sorted(mut findings: Vec<Finding>) -> Vec<Finding> {
    for (_, paths, _) in &mut findings {
        paths.sort();
    }
    findings.sort();
    findings
}

/// The errors a tree gave, as findings.
fn found(errors: &[TreeError]) -> Vec<Finding> {
    sorted(
        errors
            .iter()
            .map(|error| {
                (
                    error.code().to_string(),
                    error.paths().into_iter().map(str::to_string).collect(),
                    error.excluded_by().map(str::to_string),
                )
            })
            .collect(),
    )
}

/// A case's expected errors. A vector names a single path as `path` or several as `paths`.
fn expected_errors(errors: &Value) -> Vec<Finding> {
    sorted(
        errors
            .as_array()
            .unwrap()
            .iter()
            .map(|error| {
                let paths = match error.get("paths") {
                    Some(paths) => paths
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|path| path.as_str().unwrap().to_string())
                        .collect(),
                    None => vec![error["path"].as_str().unwrap().to_string()],
                };
                let excluded_by = error
                    .get("excluded_by")
                    .map(|rule| rule.as_str().unwrap().to_string());
                (
                    error["rule"].as_str().unwrap().to_string(),
                    paths,
                    excluded_by,
                )
            })
            .collect(),
    )
}

/// Strings in a JSON array.
fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect()
}

/// Checks a tree's exclusions against a vector's `expected_excluded`, which lists every file
/// below an excluded entry. The tree lists only the entry where the walk stopped. So each expected file must be that entry or lie below it, with the same rule, and each
/// listed entry must account for at least one expected file.
fn assert_exclusions(tree: &IncludedTree, expected: &Value, name: &str) {
    let listed = exclusions(tree);
    let covers = |entry: &str, file: &str| {
        file == entry
            || file
                .strip_prefix(entry)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    for (file, rule) in expected.as_object().unwrap() {
        let rule = rule.as_str().unwrap();
        assert!(
            listed
                .iter()
                .any(|&(entry, listed_rule)| covers(entry, file) && listed_rule == rule),
            "{name}: {file} should be excluded by {rule}, exclusions are {listed:?}"
        );
    }
    for &(entry, _) in &listed {
        assert!(
            expected
                .as_object()
                .unwrap()
                .keys()
                .any(|file| covers(entry, file)),
            "{name}: {entry} is excluded, but the case excludes nothing there"
        );
    }
    let mut in_order = listed.clone();
    in_order.sort();
    assert_eq!(listed, in_order, "{name}: exclusions are in path order");
}

#[test]
fn meets_the_selection_vectors() {
    for case in cases("selection") {
        let name = case["name"].as_str().unwrap();
        let dir = TempDir::new().unwrap();
        write_files(dir.path(), &case["files"]);
        for empty in strings(&case["dirs"]) {
            fs::create_dir_all(dir.path().join(empty)).unwrap();
        }
        let root = dir.path().join(case["root"].as_str().unwrap());

        let errors = expected_errors(&case["expected_errors"]);
        if errors.is_empty() {
            let tree = read_valid(&root, name);
            assert_eq!(
                member_paths(&tree),
                strings(&case["expected_members"]),
                "{name}: members"
            );
            assert_exclusions(&tree, &case["expected_excluded"], name);
        } else {
            assert_eq!(found(&read_invalid(&root, name)), errors, "{name}: errors");
        }
    }
}

#[test]
fn reads_the_discovery_fixture_in_place() {
    let fixtures = vectors("selection")["existing_fixtures"].clone();
    for case in fixtures.as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(case["path"].as_str().unwrap());
        let tree = read_valid(&root, name);
        assert_eq!(
            member_paths(&tree),
            strings(&case["expected_members"]),
            "{name}: members"
        );
        assert_exclusions(&tree, &case["expected_excluded"], name);
    }
}

#[test]
fn skipped_entry_cases_still_exist() {
    let names: Vec<String> = cases("entries")
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_string())
        .collect();
    for (skipped, reason) in SKIPPED_ENTRIES {
        assert!(
            names.iter().any(|name| name == skipped),
            "skipped case {skipped} ({reason}) is gone; update SKIPPED_ENTRIES"
        );
    }
}

/// Builds one entry of a directory case below `dir`.
#[cfg(unix)]
fn create_entry(dir: &Path, entry: &Value) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;
    use std::process::Command;

    let path = dir.join(entry["path"].as_str().unwrap());
    match entry["type"].as_str().unwrap() {
        "file" => {
            let bytes = match entry.get("hex") {
                Some(hex) => document_bytes(&serde_json::json!({ "hex": hex })),
                None => entry["text"].as_str().unwrap().as_bytes().to_vec(),
            };
            fs::write(&path, bytes).unwrap();
            let mode = u32::from_str_radix(entry["mode"].as_str().unwrap(), 8).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        "directory" => fs::create_dir_all(&path).unwrap(),
        "symlink" => symlink(entry["target"].as_str().unwrap(), &path).unwrap(),
        "fifo" => {
            let status = Command::new("mkfifo").arg(&path).status().unwrap();
            assert!(status.success(), "mkfifo {}", path.display());
        }
        // The listener is dropped at once, but the socket file stays.
        "socket" => drop(UnixListener::bind(&path).unwrap()),
        other => panic!("unknown entry type {other}"),
    }
}

/// Builds a directory case. Entries come in an order where each parent precedes its children.
/// Two entries with the same `inode` are hard links to one file (E4).
#[cfg(unix)]
fn build_directory_case(case: &Value) -> TempDir {
    let dir = TempDir::new().unwrap();
    let mut linked: Vec<(u64, String)> = Vec::new();
    for entry in case["entries"].as_array().unwrap() {
        let kind = entry["type"].as_str().unwrap();
        if UNCREATABLE_TYPES.contains(&kind) {
            continue;
        }
        let path = entry["path"].as_str().unwrap();
        if let Some(inode) = entry.get("inode").and_then(Value::as_u64) {
            if let Some((_, first)) = linked.iter().find(|(seen, _)| *seen == inode) {
                fs::hard_link(dir.path().join(first), dir.path().join(path)).unwrap();
                continue;
            }
            linked.push((inode, path.to_string()));
        }
        create_entry(dir.path(), entry);
    }
    dir
}

/// The paths of the entries a case can't build.
#[cfg(unix)]
fn uncreatable_paths(case: &Value) -> Vec<&str> {
    case["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| UNCREATABLE_TYPES.contains(&entry["type"].as_str().unwrap()))
        .map(|entry| entry["path"].as_str().unwrap())
        .collect()
}

#[cfg(unix)]
#[test]
fn meets_the_directory_entry_vectors() {
    let mut ran = 0;
    for case in cases("entries") {
        let name = case["name"].as_str().unwrap();
        if SKIPPED_ENTRIES.iter().any(|(skipped, _)| *skipped == name) {
            continue;
        }
        assert_eq!(
            case["source"], "directory",
            "{name} isn't skipped, so it's a directory case"
        );
        ran += 1;
        let dir = build_directory_case(&case);

        if case["expected_members"].is_null() {
            let missing = uncreatable_paths(&case);
            let expected: Vec<Finding> = expected_errors(&case["expected_errors"])
                .into_iter()
                .filter(|(_, paths, _)| !paths.iter().any(|path| missing.contains(&path.as_str())))
                .collect();
            assert_eq!(
                found(&read_invalid(dir.path(), name)),
                expected,
                "{name}: errors"
            );
            continue;
        }

        let tree = read_valid(dir.path(), name);
        let expected: Vec<(String, String)> = case["expected_members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|member| {
                let bytes = match member.get("hex") {
                    Some(hex) => document_bytes(&serde_json::json!({ "hex": hex })),
                    None => member["text"].as_str().unwrap().as_bytes().to_vec(),
                };
                (member["path"].as_str().unwrap().to_string(), sha256(&bytes))
            })
            .collect();
        let members: Vec<(String, String)> = tree
            .members
            .iter()
            .map(|member| (member.path.clone(), member.sha256.clone()))
            .collect();
        assert_eq!(members, expected, "{name}: members and their SHA-256");
        // No directory case that runs expects a warning. `checkout-filtered` needs Git.
        assert_eq!(case["expected_warnings"], serde_json::json!([]), "{name}");
        assert!(tree.warnings.is_empty(), "{name}: no warnings");
    }
    assert_eq!(ran, 5, "the five directory cases ran");
}

#[test]
fn meets_the_digest_vectors() {
    for case in cases("digest") {
        let name = case["name"].as_str().unwrap();
        let dir = TempDir::new().unwrap();
        write_files(dir.path(), &case["files"]);

        let tree = read_valid(dir.path(), name);
        assert_eq!(
            member_paths(&tree),
            strings(&case["expected_paths"]),
            "{name}: members"
        );
        let manifest: Vec<String> = tree
            .members
            .iter()
            .map(|member| format!("{}  {}", member.sha256, member.path))
            .collect();
        assert_eq!(
            manifest,
            strings(&case["expected_manifest"]),
            "{name}: manifest"
        );
        assert_eq!(
            tree.digest.sha256,
            case["expected_digest"].as_str().unwrap(),
            "{name}: digest"
        );
        assert_eq!(
            tree.digest,
            tree_digest(&tree.members),
            "{name}: digest of the members"
        );
    }
}

#[test]
fn excludes_every_name_the_policy_lists() {
    // The names are constants in the code, so check them against the policy
    // file. Each name is excluded at any depth, or only at the root.
    let policy = read_json(&fixture("../../docs/specs/policies/default-v1.json"));
    let any_depth = strings(&policy["excludedNamesAnyDepth"]);
    let at_root = strings(&policy["excludedNamesAtRoot"]);

    let dir = TempDir::new().unwrap();
    let mut files = serde_json::Map::new();
    files.insert(".project.json".into(), "{}".into());
    for name in any_depth.iter().chain(&at_root) {
        files.insert((*name).into(), "x".into());
        files.insert(format!("sub/{name}"), "x".into());
    }
    write_files(dir.path(), &Value::Object(files));

    let tree = read_valid(dir.path(), "policy names");
    let mut expected_excluded: Vec<(String, &str)> = Vec::new();
    for name in &any_depth {
        let rule = if S3_NAMES.contains(name) { "S3" } else { "S4" };
        expected_excluded.push(((*name).to_string(), rule));
        expected_excluded.push((format!("sub/{name}"), rule));
    }
    for name in &at_root {
        expected_excluded.push(((*name).to_string(), "S5"));
    }
    expected_excluded.sort();
    let listed: Vec<(String, &str)> = exclusions(&tree)
        .into_iter()
        .map(|(path, rule)| (path.to_string(), rule))
        .collect();
    assert_eq!(listed, expected_excluded);

    let mut expected_members = vec![".project.json".to_string()];
    expected_members.extend(at_root.iter().map(|name| format!("sub/{name}")));
    expected_members.sort();
    assert_eq!(member_paths(&tree), expected_members);
}

#[test]
fn a_recorded_path_below_an_excluded_directory_is_excluded() {
    // A recorded path at or below an excluded entry is an error, whether or not
    // the file exists. lib/ is a nested package, so lib/Missing.sysml would be its file.
    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            ".meta.json": r#"{"index": {"M": "lib/Missing.sysml"}, "created": "2026-11-25T00:00:00Z"}"#,
            "lib/.project.json": "{}",
        }),
    );
    let errors = read_invalid(dir.path(), "below an excluded directory");
    assert_eq!(
        found(&errors),
        vec![(
            "recorded-path-excluded".to_string(),
            vec!["lib/Missing.sysml".to_string()],
            Some("S2".to_string()),
        )]
    );
}

#[test]
fn a_recorded_path_that_only_starts_like_an_excluded_entry_is_fine() {
    // `.gitignore` begins with `.git`, but isn't below it.
    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            ".meta.json": r#"{"index": {"I": ".gitignore"}, "created": "2026-11-25T00:00:00Z"}"#,
            ".gitignore": "",
            ".git/HEAD": "ref: refs/heads/main\n",
        }),
    );
    let tree = read_valid(dir.path(), "prefix look-alike");
    assert_eq!(
        member_paths(&tree),
        [".gitignore", ".meta.json", ".project.json"]
    );
}

#[test]
fn a_recorded_nfd_path_names_the_excluded_nfc_entry() {
    // Section 3: recorded paths are compared in canonical form. The directory is written in NFC
    // and recorded in NFD. The error names the path as `.meta.json` records it.
    let nfc = "Mod\u{e8}le";
    let nfd = "Mode\u{300}le";
    let dir = TempDir::new().unwrap();
    let meta = serde_json::json!({
        "index": {"M": format!("{nfd}/M.sysml")},
        "created": "2026-11-25T00:00:00Z",
    });
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            ".meta.json": meta.to_string(),
            format!("{nfc}/.project.json"): "{}",
            format!("{nfc}/M.sysml"): "package M;\n",
        }),
    );
    let errors = read_invalid(dir.path(), "NFD recorded path");
    assert_eq!(
        found(&errors),
        vec![(
            "recorded-path-excluded".to_string(),
            vec![format!("{nfd}/M.sysml")],
            Some("S2".to_string()),
        )]
    );
}

#[test]
fn metadata_that_does_not_parse_gives_no_recorded_path_errors() {
    // Validation reports a broken `.meta.json`. Its bytes are still a member.
    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            ".meta.json": r#"{"index": {"S": "syspm.toml"}"#,
            "syspm.toml": "[cache]\n",
        }),
    );
    let tree = read_valid(dir.path(), "broken metadata");
    assert_eq!(member_paths(&tree), [".meta.json", ".project.json"]);
}

#[test]
fn metadata_over_the_json_limits_gives_no_recorded_path_errors() {
    // The limits are passed to `read_metadata`. A `.meta.json` over them is read no further.
    let dir = TempDir::new().unwrap();
    let meta = r#"{"index": {"S": "syspm.toml"}, "created": "2026-11-25T00:00:00Z"}"#;
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            ".meta.json": meta,
            "syspm.toml": "[cache]\n",
        }),
    );
    let limits = JsonLimits {
        max_bytes: 10,
        ..JsonLimits::default()
    };
    let tree = read_included_tree(dir.path(), limits).unwrap();
    assert_eq!(member_paths(&tree), [".meta.json", ".project.json"]);
}

#[test]
fn path_errors_from_the_walk_make_the_tree_invalid() {
    // Section 3 applies to what the walk finds: two names with the same NFC form collide.
    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            "Mod\u{e8}le.sysml": "a",
            "Mode\u{300}le.sysml": "b",
        }),
    );
    let errors = read_invalid(dir.path(), "NFC collision");
    assert_eq!(
        found(&errors),
        vec![(
            "normalization-collision".to_string(),
            vec![
                "Mode\u{300}le.sysml".to_string(),
                "Mod\u{e8}le.sysml".to_string()
            ],
            None,
        )]
    );
}

#[test]
fn a_member_path_warning_is_kept() {
    // Warnings never change members or the digest.
    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({".project.json": "{}", "con.sysml": "package C;\n"}),
    );
    let tree = read_valid(dir.path(), "warning");
    let warnings: Vec<(&str, &str)> = tree
        .warnings
        .iter()
        .map(|warning| (warning.code(), warning.path()))
        .collect();
    assert_eq!(warnings, [("windows-reserved-name", "con.sysml")]);
    assert_eq!(tree.digest, tree_digest(&tree.members));
}

#[cfg(unix)]
#[test]
fn a_linked_root_manifest_is_a_symbolic_link_error() {
    // The root's own `.project.json` is selected like any other entry, so E1 applies to it.
    let dir = TempDir::new().unwrap();
    let shared = TempDir::new().unwrap();
    fs::write(shared.path().join(".project.json"), "{}").unwrap();
    std::os::unix::fs::symlink(
        shared.path().join(".project.json"),
        dir.path().join(".project.json"),
    )
    .unwrap();
    let errors = read_invalid(dir.path(), "linked root manifest");
    assert_eq!(
        found(&errors),
        vec![(
            "symbolic-link".to_string(),
            vec![".project.json".to_string()],
            None
        )]
    );
}

#[cfg(unix)]
#[test]
fn a_member_that_cannot_be_read_is_an_io_error_naming_it() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({".project.json": "{}", "locked.sysml": "package L;\n"}),
    );
    let locked = dir.path().join("locked.sysml");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&locked).is_ok() {
        // Running as root: permissions don't stop the read, so there's nothing to test.
        return;
    }
    match read(dir.path()) {
        Err(IncludedTreeError::Io { path, .. }) => assert_eq!(path, locked),
        other => panic!("expected an I/O error, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_tree_with_errors_reads_no_member_bytes() {
    // Bytes are read only when no earlier step found an error. The unreadable
    // file would be an I/O error, so getting the link error shows it wasn't opened.
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = TempDir::new().unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({".project.json": "{}", "locked.sysml": "package L;\n"}),
    );
    let locked = dir.path().join("locked.sysml");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&locked).is_ok() {
        return;
    }
    symlink("locked.sysml", dir.path().join("link.sysml")).unwrap();
    let errors = read_invalid(dir.path(), "errors before bytes");
    assert_eq!(
        found(&errors),
        vec![(
            "symbolic-link".to_string(),
            vec!["link.sysml".to_string()],
            None
        )]
    );
}

#[cfg(unix)]
#[test]
fn a_name_that_is_not_utf8_is_named_in_hexadecimal() {
    // P1 on a real directory. Linux file systems accept any bytes but `/` and NUL in a name.
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join(".project.json"), "{}").unwrap();
    let name = OsStr::from_bytes(b"bad\xff.sysml");
    if fs::write(dir.path().join(name), "x").is_err() {
        // macOS file systems refuse such names.
        return;
    }
    let errors = read_invalid(dir.path(), "invalid UTF-8");
    assert_eq!(
        found(&errors),
        vec![(
            "invalid-utf8".to_string(),
            vec!["626164ff2e7379736d6c".to_string()],
            None
        )]
    );
}

#[cfg(unix)]
#[test]
fn a_recorded_path_never_matches_an_excluded_path_written_in_hexadecimal() {
    // A JSON string can't name a path that isn't UTF-8. So a recorded path that spells the hex
    // form of one isn't at or below that excluded entry.
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = TempDir::new().unwrap();
    let odd = dir.path().join(OsStr::from_bytes(b"\xff"));
    if fs::create_dir(&odd).is_err() {
        // macOS file systems refuse such names.
        return;
    }
    fs::write(odd.join(".git"), "gitdir: elsewhere\n").unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({
            ".project.json": "{}",
            ".meta.json": r#"{"index": {"H": "ff2f2e676974"}, "created": "2026-11-26T00:00:00Z"}"#,
        }),
    );
    let tree = read_valid(dir.path(), "hex-written excluded path");
    assert_eq!(member_paths(&tree), [".meta.json", ".project.json"]);
    assert_eq!(exclusions(&tree), [("ff2f2e676974", "S3")]);
}

#[cfg(unix)]
#[test]
fn excluded_entries_and_entry_errors_are_in_path_byte_order() {
    // The byte 0xFF sorts after `z`, though its hex form `ff…` sorts before it as text.
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let odd = dir.path().join(OsStr::from_bytes(b"\xff"));
    if fs::create_dir(&odd).is_err() {
        // macOS file systems refuse such names.
        return;
    }
    fs::write(odd.join(".git"), "").unwrap();
    symlink("missing", odd.join("link")).unwrap();
    write_files(
        dir.path(),
        &serde_json::json!({".project.json": "{}", "z/.git": ""}),
    );
    symlink("missing", dir.path().join("z/link")).unwrap();

    let tree_errors = read_invalid(dir.path(), "byte order");
    let error_paths: Vec<Vec<&str>> = tree_errors.iter().map(TreeError::paths).collect();
    assert_eq!(error_paths, [["z/link"], ["ff2f6c696e6b"]]);

    // Without the links, the tree is valid and lists its exclusions.
    fs::remove_file(odd.join("link")).unwrap();
    fs::remove_file(dir.path().join("z/link")).unwrap();
    let tree = read_valid(dir.path(), "byte order");
    assert_eq!(
        exclusions(&tree),
        [("z/.git", "S3"), ("ff2f2e676974", "S3")]
    );
}
