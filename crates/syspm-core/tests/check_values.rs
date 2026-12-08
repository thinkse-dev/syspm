//! The value checks of docs/specs/shared-formats.md section 6, against the `commits`, `sha256`,
//! `paths` and `urls` groups of the shared-format vectors.

mod common;

use common::shared_format_vectors;
use syspm_core::{ValueError, check_commit, check_path, check_sha256, check_url};

/// A check's result as the vectors write it: "ok" or an error code.
fn outcome(result: Result<(), ValueError>) -> &'static str {
    match result {
        Ok(()) => "ok",
        Err(error) => error.code(),
    }
}

/// The cases of one vector group, each with the value under `key` and an `expected` outcome.
fn group(name: &str, key: &str) -> Vec<(String, String)> {
    let vectors = shared_format_vectors();
    let cases = vectors[name].as_array().unwrap();
    assert!(!cases.is_empty(), "no {name} vectors");
    cases
        .iter()
        .map(|case| {
            (
                case[key].as_str().unwrap().to_string(),
                case["expected"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// A full SHA-1 commit id and a SHA-256 value, both valid, to build lookalikes from.
const COMMIT: &str = "cc80556a19737542fbd7144be60dce1fd943e0ca";
const SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[test]
fn meets_the_commit_vectors() {
    for (commit, expected) in group("commits", "commit") {
        assert_eq!(outcome(check_commit(&commit)), expected, "{commit:?}");
    }
}

#[test]
fn meets_the_sha256_vectors() {
    for (value, expected) in group("sha256", "sha256") {
        assert_eq!(outcome(check_sha256(&value)), expected, "{value:?}");
    }
}

#[test]
fn refuses_commit_lookalikes() {
    // A stored commit has exactly one spelling, so nothing around it or in another case is
    // accepted. Twenty `é`s are 40 bytes, the length of a SHA-1 id, but not hex digits.
    for commit in [
        format!(" {COMMIT}"),
        format!("{COMMIT}\n"),
        format!("0x{}", &COMMIT[2..]),
        "9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08".to_string(),
        "é".repeat(20),
    ] {
        assert_eq!(
            check_commit(&commit),
            Err(ValueError::InvalidCommit),
            "{commit:?}"
        );
    }
}

#[test]
fn refuses_sha256_lookalikes() {
    // One upper-case letter is enough to refuse a value, and a SHA-1 id is not a SHA-256 value.
    let one_upper = format!("{}B{}", &SHA256[..27], &SHA256[28..]);
    for value in [
        format!(" {SHA256}"),
        format!("{SHA256}\n"),
        format!("0x{SHA256}"),
        one_upper,
        COMMIT.to_string(),
        "é".repeat(32),
    ] {
        assert_eq!(
            check_sha256(&value),
            Err(ValueError::InvalidDigest),
            "{value:?}"
        );
    }
}

#[test]
fn accepts_the_lookalikes_bases() {
    // The values the lookalikes are built from are valid, so each lookalike is refused for its
    // change alone.
    assert_eq!(check_commit(COMMIT), Ok(()));
    assert_eq!(check_sha256(SHA256), Ok(()));
}

#[test]
fn meets_the_path_vectors() {
    for (path, expected) in group("paths", "path") {
        assert_eq!(outcome(check_path(&path)), expected, "{path:?}");
    }
}

#[test]
fn accepts_paths_near_the_rules() {
    // Segments that only look like `.` or `..`; a colon after a drive letter's place; a format
    // character, which is only a portability warning (docs/specs/included-tree.md section 3); a
    // private-use character; and a composed `é`, which is already NFC.
    for path in [
        "...",
        "libs/...",
        ".hidden",
        "libs/a.b",
        "ab:c",
        "libs/a:b",
        "libs/a\u{200B}b",
        "libs/\u{E000}",
        "libs/\u{E9}",
    ] {
        assert_eq!(check_path(path), Ok(()), "{path:?}");
    }
}

#[test]
fn refuses_paths_with_one_fault() {
    // U+FDD0 and U+10FFFF are noncharacters, which are unassigned (Cn). U+2126 OHM SIGN has the
    // NFC form U+03A9, a different character, so a path can fail NFC without a combining mark.
    for (path, expected) in [
        ("/", ValueError::AbsolutePath),
        ("Z:", ValueError::AbsolutePath),
        ("z:/libs", ValueError::AbsolutePath),
        ("..", ValueError::InvalidSegment),
        ("a/./b", ValueError::InvalidSegment),
        ("./.", ValueError::InvalidSegment),
        ("a\\b", ValueError::Backslash),
        ("libs/a\u{0}b", ValueError::ControlCharacter),
        ("libs/a\u{9F}b", ValueError::ControlCharacter),
        ("libs/a\u{FDD0}b", ValueError::UnassignedCodePoint),
        ("libs/a\u{10FFFF}", ValueError::UnassignedCodePoint),
        ("libs/\u{2126}", ValueError::NotNfc),
        ("libs/e\u{301}", ValueError::NotNfc),
    ] {
        assert_eq!(check_path(path), Err(expected), "{path:?}");
    }
}

#[test]
fn reports_the_first_path_code_in_the_rows_order() {
    // A path with several faults has the first of its row's codes, in the order of
    // docs/specs/shared-formats.md section 6, wherever the faults are in the text.
    for (path, expected) in [
        ("//", ValueError::AbsolutePath),
        ("C:..", ValueError::AbsolutePath),
        ("libs/\u{2126}/..", ValueError::InvalidSegment),
        ("libs\\a\u{2126}", ValueError::Backslash),
        ("libs/\u{2126}\u{1}", ValueError::ControlCharacter),
        ("libs/\u{2126}\u{FDD0}", ValueError::UnassignedCodePoint),
    ] {
        assert_eq!(check_path(path), Err(expected), "{path:?}");
    }
}

#[test]
fn meets_the_url_vectors() {
    for (url, expected) in group("urls", "url") {
        assert_eq!(outcome(check_url(&url)), expected, "{url:?}");
    }
}

#[test]
fn accepts_urls_near_the_rules() {
    // The authority ends at the first `/`, `?` or `#`, so an `@` after it is not a login. A `/`
    // before the first `:` makes the text a relative path, not the scp-like form. The check looks
    // at no scheme except `file`.
    for url in [
        "https://example.invalid",
        "HTTPS://example.invalid/upstream.git",
        "git+ssh://example.invalid/upstream.git",
        "https://example.invalid/upstream.git#a@b",
        "https://example.invalid?a@b",
        "dir/a@b:c",
    ] {
        assert_eq!(check_url(url), Ok(()), "{url:?}");
    }
}

#[test]
fn refuses_credentials_in_urls() {
    // Any `@` in the authority is user information, even with nothing before it or after it.
    for url in [
        "https://@example.invalid/upstream.git",
        "https://user@",
        "git+ssh://git@example.invalid/upstream.git",
        "user@example.invalid:",
    ] {
        assert_eq!(check_url(url), Err(ValueError::CredentialsInUrl), "{url:?}");
    }
}

#[test]
fn refuses_local_urls() {
    // A `file` scheme in any letter case, with or without `//`, names a path on one machine.
    for url in [
        "file:relative",
        "File://example.invalid/upstream.git",
        "file:",
    ] {
        assert_eq!(check_url(url), Err(ValueError::LocalUrl), "{url:?}");
    }
}

#[test]
fn reports_credentials_before_a_local_url() {
    // `credentials-in-url` comes before `local-url` in section 6's row.
    assert_eq!(
        check_url("FILE://user:secret@example.invalid/upstream.git"),
        Err(ValueError::CredentialsInUrl)
    );
}
