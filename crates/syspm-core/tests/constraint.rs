//! Exact constraints (docs/specs/package-identity.md section 4). An exact constraint is a
//! complete SemVer 2.0.0 version with no build metadata, `MAJOR.MINOR.PATCH` and an optional
//! prerelease, with nothing before or after it. Every other constraint is unsupported, which
//! isn't an error in the constraint.
//!
//! No vector file covers this rule, so the cases are written here by hand, from the SemVer 2.0.0
//! grammar (semver.org, "Backus–Naur Form Grammar for Valid SemVer Versions") and the examples
//! in package-identity.md.

use syspm_core::is_exact_constraint;

fn assert_exact(constraints: &[&str]) {
    for constraint in constraints {
        assert!(is_exact_constraint(constraint), "{constraint:?} is exact");
    }
}

fn assert_unsupported(constraints: &[&str]) {
    for constraint in constraints {
        assert!(
            !is_exact_constraint(constraint),
            "{constraint:?} is unsupported"
        );
    }
}

#[test]
fn accepts_a_complete_version() {
    assert_exact(&["0.1.0", "1.0.0", "0.0.0", "10.20.30", "1.1.0"]);
}

#[test]
fn accepts_numbers_of_any_size() {
    // SemVer sets no limit on a number, and an exact constraint is compared as a string, so a
    // number too large for any integer type is still exact.
    assert_exact(&["99999999999999999999999.0.0", "0.0.18446744073709551616"]);
}

#[test]
fn accepts_a_prerelease() {
    assert_exact(&[
        "1.1.0-dev.20260501", // package-identity.md's example
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-0.3.7",
        "1.0.0-x.7.z.92",
        "1.0.0-x-y-z.--",
        "1.0.0-0",
        "1.0.0-rc.1",
    ]);
}

#[test]
fn accepts_alphanumeric_identifiers_that_start_with_zeros() {
    // Only a numeric identifier may not have a leading zero. `0a` and `00a` have a letter, so
    // they are alphanumeric, and a hyphen counts as a letter here.
    assert_exact(&[
        "1.0.0-0a",
        "1.0.0-00a",
        "1.0.0-0-",
        "1.0.0--0",
        "1.0.0-a.0b",
    ]);
}

#[test]
fn refuses_a_partial_version() {
    assert_unsupported(&["", "1", "1.0", "1.0.", "1..0", ".1.0", "1.0.0.0"]);
}

#[test]
fn refuses_leading_zeros_in_numbers() {
    assert_unsupported(&[
        "01.0.0",
        "1.01.0",
        "1.0.01",
        "00.0.0",
        "1.0.0-01",
        "1.0.0-a.00",
    ]);
}

#[test]
fn refuses_ranges_and_prefixes() {
    // package-identity.md's examples, and other range operators.
    assert_unsupported(&[
        "^1.0.0",
        "~1.0.0",
        "=1.0.0",
        "v1.0.0",
        ">=1.0.0",
        "<2.0.0",
        "1.0.0 - 2.0.0",
        "1.x",
        "1.0.x",
        "*",
        "1.0.0 || 2.0.0",
        "^1.1.0-dev.20260501",
    ]);
}

#[test]
fn refuses_build_metadata() {
    assert_unsupported(&[
        "1.0.0+a",
        "1.0.0+20130313144700",
        "1.0.0-beta+exp.sha.5114f85",
        "1.0.0+",
    ]);
}

#[test]
fn refuses_malformed_prereleases() {
    // An identifier is not empty and uses only ASCII letters, digits and hyphens.
    assert_unsupported(&[
        "1.0.0-",
        "1.0.0-.",
        "1.0.0-a.",
        "1.0.0-.a",
        "1.0.0-a..b",
        "1.0.0-a_b",
        "1.0.0-a b",
        "1.0.0-é",
    ]);
}

#[test]
fn refuses_anything_around_the_version() {
    // "With nothing before or after it": a trailing newline too, which a regular expression
    // anchored with `$` would let through.
    assert_unsupported(&[
        " 1.0.0",
        "1.0.0 ",
        "1.0.0\n",
        "\t1.0.0",
        "1.0.0\u{0}",
        "\u{FEFF}1.0.0",
    ]);
}

#[test]
fn refuses_digits_that_are_not_ascii() {
    // Arabic-Indic one and fullwidth one are decimal digits to Unicode, but not to SemVer.
    assert_unsupported(&["\u{0661}.0.0", "1.\u{FF11}.0", "1.0.0-\u{0661}"]);
}

#[test]
fn refuses_strings_that_are_not_versions() {
    // package-identity.md's example, and words.
    assert_unsupported(&["2024a", "latest", "1.0.0a", "a.b.c", "-1.0.0"]);
}
