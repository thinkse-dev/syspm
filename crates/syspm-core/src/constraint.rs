//! Exact version constraints (docs/specs/package-identity.md section 4).
//!
//! syspm supports only exact constraints in this phase. Any other constraint is unsupported, not
//! invalid: syspm does not guess what it means.

/// Whether `constraint` is an exact constraint. That means a complete SemVer 2.0.0 version with
/// no build metadata: `MAJOR.MINOR.PATCH`, optionally followed by `-` and a prerelease, with
/// nothing before or after it.
///
/// The text is checked, never converted, so a number of any size is allowed. Only ASCII digits
/// and letters count.
pub fn is_exact_constraint(constraint: &str) -> bool {
    // The prerelease starts at the first `-`; any later `-` is part of it.
    let (version, prerelease) = match constraint.split_once('-') {
        Some((version, prerelease)) => (version, Some(prerelease)),
        None => (constraint, None),
    };

    let numbers: Vec<&str> = version.split('.').collect();
    if numbers.len() != 3 || !numbers.iter().all(|number| is_number(number)) {
        return false;
    }

    // `split` gives an empty identifier for `1.0.0-`, `-.a`, `-a.` and `-a..b`.
    match prerelease {
        None => true,
        Some(prerelease) => prerelease.split('.').all(is_identifier),
    }
}

/// A SemVer number: `0`, or ASCII digits that don't start with `0`.
fn is_number(text: &str) -> bool {
    !text.is_empty()
        && (text == "0" || !text.starts_with('0'))
        && text.bytes().all(|b| b.is_ascii_digit())
}

/// One prerelease identifier: ASCII letters, digits and hyphens, and not empty. An identifier
/// made only of digits is a number, so it can't have a leading zero, but `0a` and `--0` can.
fn is_identifier(text: &str) -> bool {
    let allowed = text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let numeric = text.bytes().all(|b| b.is_ascii_digit());
    !text.is_empty() && allowed && (!numeric || is_number(text))
}
