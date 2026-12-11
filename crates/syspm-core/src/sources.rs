//! The sources file (`.project-sources.json`) and provider-set descriptions
//! (docs/specs/sources.md), and the errors found in them.
//!
//! A document of either format is read with the shared reader (`shared_formats`), then checked
//! against its schema. Where reading stops at the first error, the schema check reports every
//! error it finds, each as a code and a JSON Pointer, in the order of
//! docs/specs/shared-formats.md section 8.
//!
//! Each format can be read from bytes or from a file. A file is read only if it is a regular file,
//! and only up to `maxJsonBytes + 1` bytes.

use crate::is_exact_constraint;
use crate::shared_formats::{
    JsonLimits, JsonObject, JsonValue, ReadError, ValueError, check_commit, check_path,
    check_sha256, check_url, read_document, url_scheme,
};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// What is wrong at one place in a sources file or provider-set description.
///
/// The codes of the two formats' schemas (docs/specs/shared-formats.md section 8 and
/// docs/specs/sources.md), plus the reading and value codes, which keep their own spelling. The
/// code's text, from [`code`](FormatCode::code), is the one the specifications and the test
/// vectors use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatCode {
    /// An object has a property its schema does not define.
    UnknownProperty,
    /// An object lacks a property its schema requires.
    MissingProperty,
    /// A value is of the wrong JSON type, such as a string where an array is required.
    InvalidType,
    /// A value is outside its allowed set, or is an empty string or list where content is required.
    InvalidValue,
    /// An entry has the same key as an earlier one in its list; reported at the later entry.
    DuplicateEntry,
    /// An origin does not have exactly one property, or a Git origin does not name exactly one of
    /// `commit`, `tag` and `branch`.
    InvalidOrigin,
    /// A property is given where the specification does not allow it, such as a digest on a Git
    /// origin, which is always captured.
    PropertyNotAllowed,
    /// A `root` or `usedBy` that names neither a listed root nor, for `usedBy`, a package IRI.
    UnknownRoot,
    /// An override's `constraint` is not an exact constraint (docs/specs/package-identity.md
    /// section 4).
    InexactConstraint,
    /// The document could not be read; always at the pointer `""`.
    Read(ReadError),
    /// A path, URL, commit or digest breaks the value rules of docs/specs/shared-formats.md
    /// section 6.
    Value(ValueError),
}

impl FormatCode {
    /// The code as the specifications spell it, for example `missing-property`.
    pub fn code(self) -> &'static str {
        match self {
            FormatCode::UnknownProperty => "unknown-property",
            FormatCode::MissingProperty => "missing-property",
            FormatCode::InvalidType => "invalid-type",
            FormatCode::InvalidValue => "invalid-value",
            FormatCode::DuplicateEntry => "duplicate-entry",
            FormatCode::InvalidOrigin => "invalid-origin",
            FormatCode::PropertyNotAllowed => "property-not-allowed",
            FormatCode::UnknownRoot => "unknown-root",
            FormatCode::InexactConstraint => "inexact-constraint",
            FormatCode::Read(error) => error.code(),
            FormatCode::Value(value) => value.code(),
        }
    }
}

/// One error in a document: what is wrong, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError {
    /// What is wrong.
    pub code: FormatCode,
    /// An RFC 6901 JSON Pointer to the offending value, or `""` for the document as a whole.
    pub pointer: String,
}

impl FormatError {
    fn at(code: FormatCode, pointer: &Pointer) -> FormatError {
        FormatError {
            code,
            pointer: pointer.as_str().to_owned(),
        }
    }
}

// ---- Reading a document

/// Reads a document of `format` with the shared reader, then checks it with `check`.
///
/// If the document can't be parsed, the result is a single error at the root. Otherwise `check`
/// reports every error it finds, and the document is returned only if there are none.
fn read_format<T>(
    bytes: &[u8],
    format: &str,
    limits: JsonLimits,
    check: fn(&JsonValue, &mut Vec<FormatError>) -> Option<T>,
) -> Result<T, InvalidDocument> {
    let document = read_document(bytes, &[format], limits).map_err(|error| {
        InvalidDocument::new(vec![FormatError::at(
            FormatCode::Read(error),
            &Pointer::root(),
        )])
    })?;
    let mut errors = Vec::new();
    let file = check(&JsonValue::Object(document), &mut errors);
    match file {
        Some(file) if errors.is_empty() => Ok(file),
        _ => Err(InvalidDocument::new(errors)),
    }
}

/// Reads the file at `path` and checks it with `read`, which is [`read_sources`] or
/// [`read_provider_set`].
///
/// At most `maxJsonBytes + 1` bytes are read, so a file that is too big reaches the reader's size
/// check, and is `resource-limit:maxJsonBytes`, without being read whole.
fn read_format_file<T>(
    path: &Path,
    limits: JsonLimits,
    read: fn(&[u8], JsonLimits) -> Result<T, InvalidDocument>,
) -> Result<T, ReadFormatFileError> {
    let limit = u64::try_from(limits.max_bytes).map_or(u64::MAX, |n| n.saturating_add(1));
    let bytes = read_bounded(path, limit).map_err(|source| ReadFormatFileError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    read(&bytes, limits).map_err(|source| ReadFormatFileError::Invalid {
        path: path.to_path_buf(),
        source,
    })
}

/// The bytes of the regular file at `path`, up to `limit` of them.
///
/// A symbolic link, even to a regular file, a named pipe, a directory or a device is an
/// [`io::ErrorKind::InvalidInput`] error, as for the project manifest and metadata. The type is
/// checked before the file is opened, so a pipe is never opened. The check and the read are
/// separate steps, so this guards against what a workspace contains, not against a process that
/// changes the file in between.
fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Failure to read a sources file or provider-set description from disk.
///
/// The message names the file; the cause, an [`io::Error`] or the [`InvalidDocument`] with every
/// error found, is available through [`std::error::Error::source`] rather than repeated in the
/// message.
#[derive(Debug, thiserror::Error)]
pub enum ReadFormatFileError {
    /// The path is not a regular file, or could not be read.
    #[error("cannot read {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    /// The file was read, and is not a valid document of its format.
    #[error("invalid file {}", path.display())]
    Invalid {
        path: PathBuf,
        source: InvalidDocument,
    },
}

// ---- The sources file

/// A checked `project-sources-v1` file (sources.md). Each list keeps the order of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcesFile {
    /// The root paths, relative to the workspace.
    pub roots: Vec<String>,
    /// The workspace bindings, which apply in every root's closure.
    pub bindings: Vec<Binding>,
    /// The bindings that replace a workspace binding throughout one root's closure.
    pub root_bindings: Vec<RootBinding>,
    /// The versions accepted although a usage's constraint rejects them.
    pub overrides: Vec<Override>,
    /// The workspace's provider-set selection, or `None` for `null`.
    pub provider_set: Option<ProviderSetSelection>,
    /// The selections that replace the workspace's selection for one root.
    pub root_provider_sets: Vec<RootSelection>,
}

/// Where the packages for one usage IRI come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The usage IRI it binds, compared exactly.
    pub iri: String,
    /// Where the package for that IRI is, as requested.
    pub origin: BindingOrigin,
}

/// A binding that applies only within one root's closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootBinding {
    /// The root path, one of the file's `roots`.
    pub root: String,
    pub binding: Binding,
}

/// The origin of a binding. A path origin is live or captured; Git and archive origins are always
/// captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingOrigin {
    Path { path: String, kind: PathKind },
    Git(GitRequest),
    Archive(Archive),
}

/// Whether a path package is read in place every time (`Live`) or fixed by its content digest
/// (`Captured`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    Live,
    Captured,
}

/// A version accepted for one usage although its constraint rejects it
/// (docs/specs/package-identity.md section 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    /// Whose usage it applies to.
    pub used_by: UsedBy,
    /// The IRI the usage names.
    pub iri: String,
    /// The usage's exact constraint.
    pub constraint: String,
    /// The version accepted instead.
    pub accept: String,
    /// Why, which is always reported.
    pub reason: String,
}

/// The owner of the usages an override applies to. Root paths have no URI scheme, so a value with
/// one is a package IRI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsedBy {
    Root(String),
    Package(String),
}

/// A provider-set selection that replaces the workspace's selection for one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootSelection {
    /// The root path, one of the file's `roots`.
    pub root: String,
    /// The root's selection, or `None` for `null`.
    pub provider_set: Option<ProviderSetSelection>,
}

/// Reads and checks a `project-sources-v1` file.
///
/// # Errors
///
/// An [`InvalidDocument`] listing every error found. If the document can't be parsed, there is a
/// single error at the root. If it is missing required top-level properties, only those are
/// reported.
pub fn read_sources(bytes: &[u8], limits: JsonLimits) -> Result<SourcesFile, InvalidDocument> {
    read_format(bytes, "project-sources-v1", limits, sources_file)
}

/// Reads and checks the `project-sources-v1` file at `path`. Only a regular file is read.
///
/// # Errors
///
/// [`ReadFormatFileError::Io`] if `path` isn't a regular file or can't be read. Otherwise
/// [`ReadFormatFileError::Invalid`], listing every error found. A file bigger than
/// `limits.max_bytes` fails with `resource-limit:maxJsonBytes`.
pub fn read_sources_file(
    path: &Path,
    limits: JsonLimits,
) -> Result<SourcesFile, ReadFormatFileError> {
    read_format_file(path, limits, read_sources)
}

/// Checks the sources file in `value`, and returns it if nothing makes it unusable.
fn sources_file(value: &JsonValue, errors: &mut Vec<FormatError>) -> Option<SourcesFile> {
    let at = Pointer::root();
    let document = object(
        value,
        &[
            "format",
            "roots",
            "bindings",
            "rootBindings",
            "overrides",
            "providerSet",
            "rootProviderSets",
        ],
        &[],
        &at,
        errors,
    )?;

    // Every string in `roots`, valid path or not, is a root that `root` and `usedBy` may name.
    let roots_value = document.get("roots")?;
    let listed: Vec<&str> = match roots_value {
        JsonValue::Array(items) => items.iter().filter_map(JsonValue::as_str).collect(),
        _ => Vec::new(),
    };

    let roots_at = at.key("roots");
    let roots = array(roots_value, &roots_at, errors, |item, at, errors| {
        (item.as_str(), path(item, at, errors).map(str::to_owned))
    });
    if matches!(roots_value, JsonValue::Array(items) if items.is_empty()) {
        errors.push(FormatError::at(FormatCode::InvalidValue, &roots_at));
    }

    let bindings = array(
        document.get("bindings")?,
        &at.key("bindings"),
        errors,
        binding,
    );

    let root_bindings = array(
        document.get("rootBindings")?,
        &at.key("rootBindings"),
        errors,
        |item, at, errors| root_binding(item, &listed, at, errors),
    );

    let overrides = array(
        document.get("overrides")?,
        &at.key("overrides"),
        errors,
        |item, at, errors| override_entry(item, &listed, at, errors),
    );

    let provider_set = selection(document.get("providerSet")?, &at.key("providerSet"), errors);

    let root_provider_sets = array(
        document.get("rootProviderSets")?,
        &at.key("rootProviderSets"),
        errors,
        |item, at, errors| root_selection(item, &listed, at, errors),
    );

    Some(SourcesFile {
        roots: roots?,
        bindings: bindings?,
        root_bindings: root_bindings?,
        overrides: overrides?,
        provider_set: provider_set?,
        root_provider_sets: root_provider_sets?,
    })
}

/// A workspace binding, keyed by its IRI.
fn binding<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<&'a str>, Option<Binding>) {
    let Some(object) = object(value, &[], &["iri", "origin", "kind"], at, errors) else {
        return (None, None);
    };
    binding_fields(object, at, errors)
}

/// A root binding, keyed by its root and IRI. It is only compared with others if both can be
/// read.
fn root_binding<'a>(
    value: &'a JsonValue,
    roots: &[&str],
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<(&'a str, &'a str)>, Option<RootBinding>) {
    let Some(object) = object(value, &[], &["root", "iri", "origin", "kind"], at, errors) else {
        return (None, None);
    };
    let root = root_reference(object, roots, at, errors);
    let (iri, binding) = binding_fields(object, at, errors);
    let key = root.zip(iri);
    let root_binding = root.zip(binding).map(|(root, binding)| RootBinding {
        root: root.to_owned(),
        binding,
    });
    (key, root_binding)
}

/// A root provider-set selection, keyed by its root. It is compared with the others even if the
/// selection itself is invalid.
fn root_selection<'a>(
    value: &'a JsonValue,
    roots: &[&str],
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<&'a str>, Option<RootSelection>) {
    let Some(object) = object(value, &["root", "providerSet"], &[], at, errors) else {
        return (None, None);
    };
    let root = root_reference(object, roots, at, errors);
    let provider_set = object
        .get("providerSet")
        .and_then(|property| selection(property, &at.key("providerSet"), errors));
    let entry = root
        .zip(provider_set)
        .map(|(root, provider_set)| RootSelection {
            root: root.to_owned(),
            provider_set,
        });
    (root, entry)
}

/// The `root` of the root binding or root selection `object` at `at`.
///
/// Returns `None` if the root is missing or isn't a valid path, and then the entry isn't compared.
/// A root that isn't in `roots` is reported as `unknown-root`, but it is still returned, so the
/// entry is still compared.
fn root_reference<'a>(
    object: &'a JsonObject,
    roots: &[&str],
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<&'a str> {
    let root_at = at.key("root");
    let root = path(required(object, "root", at, errors)?, &root_at, errors)?;
    if !roots.contains(&root) {
        errors.push(FormatError::at(FormatCode::UnknownRoot, &root_at));
    }
    Some(root)
}

/// The properties that a binding and a root binding share: `iri`, `origin` and `kind`.
///
/// Returns the IRI, which keys the binding even if the origin is invalid, and the binding if it
/// is usable. A path origin must have a `kind`, and other origins must not. Its value is checked
/// even if the origin is invalid.
fn binding_fields<'a>(
    object: &'a JsonObject,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<&'a str>, Option<Binding>) {
    let iri = required(object, "iri", at, errors)
        .and_then(|property| non_empty(property, &at.key("iri"), errors));
    let (kind, origin) = match required(object, "origin", at, errors) {
        Some(property) => requested_origin(property, &at.key("origin"), errors),
        None => (None, None),
    };
    let kind_at = at.key("kind");
    let path_kind = match (object.get("kind"), kind) {
        (None, Some(OriginKind::Path)) => {
            errors.push(FormatError::at(FormatCode::MissingProperty, &kind_at));
            None
        }
        (None, _) => None,
        (Some(_), Some(OriginKind::Git | OriginKind::Archive)) => {
            errors.push(FormatError::at(FormatCode::PropertyNotAllowed, &kind_at));
            None
        }
        (Some(value), _) => path_kind(value, &kind_at, errors),
    };
    let origin = match origin {
        Some(RequestedOrigin::Path(path)) => {
            path_kind.map(|kind| BindingOrigin::Path { path, kind })
        }
        Some(RequestedOrigin::Git(git)) => Some(BindingOrigin::Git(git)),
        Some(RequestedOrigin::Archive(archive)) => Some(BindingOrigin::Archive(archive)),
        None => None,
    };
    let binding = iri.zip(origin).map(|(iri, origin)| Binding {
        iri: iri.to_owned(),
        origin,
    });
    (iri, binding)
}

/// The `kind` of a path origin: `live` or `captured`. Any other string is `invalid-value`.
fn path_kind(value: &JsonValue, at: &Pointer, errors: &mut Vec<FormatError>) -> Option<PathKind> {
    match string(value, at, errors)? {
        "live" => Some(PathKind::Live),
        "captured" => Some(PathKind::Captured),
        _ => {
            errors.push(FormatError::at(FormatCode::InvalidValue, at));
            None
        }
    }
}

/// An override, keyed by `usedBy` and `iri`.
///
/// It is only compared with the others if all five values are non-empty. A `usedBy` with a URI
/// scheme is a package IRI. Without one, it is a root path, and it must be in `roots` or it is
/// `unknown-root`. The constraint must be exact, or it is `inexact-constraint`. Neither error
/// stops the override from being compared.
fn override_entry<'a>(
    value: &'a JsonValue,
    roots: &[&str],
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<(&'a str, &'a str)>, Option<Override>) {
    let Some(object) = object(
        value,
        &["usedBy", "iri", "constraint", "accept", "reason"],
        &[],
        at,
        errors,
    ) else {
        return (None, None);
    };

    let mut text = |key: &str| {
        object
            .get(key)
            .and_then(|property| non_empty(property, &at.key(key), errors))
    };
    let (used_by, iri, constraint, accept, reason) = (
        text("usedBy"),
        text("iri"),
        text("constraint"),
        text("accept"),
        text("reason"),
    );

    if let Some(text) = used_by
        && !is_scheme(text)
        && !roots.contains(&text)
    {
        errors.push(FormatError::at(FormatCode::UnknownRoot, &at.key("usedBy")));
    }
    if let Some(text) = constraint
        && !is_exact_constraint(text)
    {
        errors.push(FormatError::at(
            FormatCode::InexactConstraint,
            &at.key("constraint"),
        ));
    }

    match (used_by, iri, constraint, accept, reason) {
        (Some(used_by), Some(iri), Some(constraint), Some(accept), Some(reason)) => {
            let owner = if is_scheme(used_by) {
                UsedBy::Package(used_by.to_owned())
            } else {
                UsedBy::Root(used_by.to_owned())
            };
            let entry = Override {
                used_by: owner,
                iri: iri.to_owned(),
                constraint: constraint.to_owned(),
                accept: accept.to_owned(),
                reason: reason.to_owned(),
            };
            (Some((used_by, iri)), Some(entry))
        }
        _ => (None, None),
    }
}

/// Whether `text` starts with a URI scheme. A package IRI has one, and a root path doesn't.
fn is_scheme(text: &str) -> bool {
    url_scheme(text).is_some()
}

// ---- The provider-set description

/// A checked `provider-set-v1` description (sources.md section 4): the set's own binding table,
/// which asserts which project each IRI denotes. `provides` keeps the order of the file, and may
/// be empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSet {
    /// A label for people. It never identifies anything.
    pub name: String,
    /// One entry per IRI.
    pub provides: Vec<Provided>,
}

/// The package a provider set gives for one usage IRI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provided {
    /// The usage IRI it provides, compared exactly.
    pub iri: String,
    /// The version the content declares, an opaque string that may be empty
    /// (docs/specs/package-identity.md section 4).
    pub version: String,
    /// Where the content is, as resolved: a path, Git at a commit, or an archive.
    pub origin: ResolvedOrigin,
    /// The `included-tree-v1` digest of the content at `origin`.
    pub digest: ContentDigest,
}

/// Reads and checks a `provider-set-v1` description.
///
/// # Errors
///
/// An [`InvalidDocument`] listing every error found. If the document can't be parsed, there is a
/// single error at the root. If it is missing required top-level properties, only those are
/// reported.
pub fn read_provider_set(bytes: &[u8], limits: JsonLimits) -> Result<ProviderSet, InvalidDocument> {
    read_format(bytes, "provider-set-v1", limits, provider_set)
}

/// Reads and checks the `provider-set-v1` description at `path`. Only a regular file is read.
///
/// # Errors
///
/// [`ReadFormatFileError::Io`] if `path` isn't a regular file or can't be read. Otherwise
/// [`ReadFormatFileError::Invalid`], listing every error found. A file bigger than
/// `limits.max_bytes` fails with `resource-limit:maxJsonBytes`.
pub fn read_provider_set_file(
    path: &Path,
    limits: JsonLimits,
) -> Result<ProviderSet, ReadFormatFileError> {
    read_format_file(path, limits, read_provider_set)
}

/// Checks the provider-set description in `value`, and returns it if nothing makes it unusable.
/// `name` and `provides` are each checked regardless of what is wrong with the other.
fn provider_set(value: &JsonValue, errors: &mut Vec<FormatError>) -> Option<ProviderSet> {
    let at = Pointer::root();
    let document = object(value, &["format", "name", "provides"], &[], &at, errors)?;
    let name = non_empty(document.get("name")?, &at.key("name"), errors);
    let provides = array(
        document.get("provides")?,
        &at.key("provides"),
        errors,
        provided,
    )?;
    Some(ProviderSet {
        name: name?.to_owned(),
        provides,
    })
}

/// A provided entry, keyed by its IRI.
///
/// An entry is compared with the others only when it has all four properties and a non-empty
/// IRI. An invalid `version`, `origin` or `digest` doesn't stop it being compared.
fn provided<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<&'a str>, Option<Provided>) {
    let Some(object) = object(
        value,
        &["iri", "version", "origin", "digest"],
        &[],
        at,
        errors,
    ) else {
        return (None, None);
    };
    let iri = object
        .get("iri")
        .and_then(|property| non_empty(property, &at.key("iri"), errors));
    let version = object
        .get("version")
        .and_then(|property| string(property, &at.key("version"), errors));
    let origin = object
        .get("origin")
        .and_then(|property| resolved_origin(property, &at.key("origin"), errors));
    let digest = object
        .get("digest")
        .and_then(|property| content_digest(property, &at.key("digest"), errors));
    let provided = match (iri, version, origin, digest) {
        (Some(iri), Some(version), Some(origin), Some(digest)) => Some(Provided {
            iri: iri.to_owned(),
            version: version.to_owned(),
            origin,
            digest,
        }),
        _ => None,
    };
    (iri, provided)
}

// ---- Schema-checking helpers
//
// Each helper checks one value against a part of a schema. It pushes every error it finds onto
// `errors` at its JSON Pointer and goes on, so one pass reports them all. It returns the value
// only when the value can be checked further. A `None` always comes with at least one error.

/// Returns the property `key` of `object`, or reports `missing-property` at its pointer.
fn required<'a>(
    object: &'a JsonObject,
    key: &str,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<&'a JsonValue> {
    let json_value = object.get(key);
    if json_value.is_none() {
        errors.push(FormatError::at(FormatCode::MissingProperty, &at.key(key)));
    }
    json_value
}

/// Returns the object at `at` if it has every `required` property.
///
/// Each missing property is reported as `missing-property`, and each property in neither list as
/// `unknown-property`, both at the property's own pointer. An unknown property on its own still
/// leaves the object usable, so its known properties can be checked. A value that isn't an object
/// is `invalid-type` at `at`.
fn object<'a>(
    value: &'a JsonValue,
    required: &[&str],
    optional: &[&str],
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<&'a JsonObject> {
    let JsonValue::Object(object) = value else {
        errors.push(FormatError::at(FormatCode::InvalidType, at));
        return None;
    };
    let mut complete = true;
    for &key in required {
        if !object.contains_key(key) {
            errors.push(FormatError::at(FormatCode::MissingProperty, &at.key(key)));
            complete = false;
        }
    }
    for key in object.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            errors.push(FormatError::at(FormatCode::UnknownProperty, &at.key(key)));
        }
    }
    complete.then_some(object)
}

/// Returns the string at `at`, which may be empty. Any other type is `invalid-type`.
fn string<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<&'a str> {
    if let JsonValue::String(text) = value {
        Some(text.as_str())
    } else {
        errors.push(FormatError::at(FormatCode::InvalidType, at));
        None
    }
}

/// Returns the string at `at` if it isn't empty. An empty string is `invalid-value`. Any other
/// type is reported only as `invalid-type`, by [`string`].
fn non_empty<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<&'a str> {
    let text = string(value, at, errors)?;
    if text.is_empty() {
        errors.push(FormatError::at(FormatCode::InvalidValue, at));
        None
    } else {
        Some(text)
    }
}

/// Returns the string at `at` if it passes the value rule `check`, such as [`check_sha256`]. A
/// failure is reported with the value code's own spelling, such as `invalid-digest`. Any other
/// type is reported only as `invalid-type`.
fn checked<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
    check: fn(&str) -> Result<(), ValueError>,
) -> Option<&'a str> {
    let text = string(value, at, errors)?;
    match check(text) {
        Ok(()) => Some(text),
        Err(error) => {
            errors.push(FormatError::at(FormatCode::Value(error), at));
            None
        }
    }
}

/// Returns the repository or archive URL at `at` if it isn't empty and follows the URL rules in
/// docs/specs/shared-formats.md section 6. Unlike an empty path, an empty URL is `invalid-value`.
fn url<'a>(value: &'a JsonValue, at: &Pointer, errors: &mut Vec<FormatError>) -> Option<&'a str> {
    // `non_empty` reports a non-string or the empty string; `checked` then only applies the rule.
    non_empty(value, at, errors)?;
    checked(value, at, errors, check_url)
}

/// Returns the path at `at` if it follows the path rules in
/// docs/specs/shared-formats.md section 6.
///
/// A failure is reported with the value code's own spelling, such as `empty-path`, so an empty
/// string isn't `invalid-value` here. Any other type is reported only as `invalid-type`.
fn path<'a>(value: &'a JsonValue, at: &Pointer, errors: &mut Vec<FormatError>) -> Option<&'a str> {
    checked(value, at, errors, check_path)
}

/// Returns the items of the array at `at`, in order, if every item is valid.
///
/// `item` checks one entry at its own pointer and returns the entry's key and checked value,
/// either of which can be `None`. If an entry's key can be read, the entry is compared with the
/// earlier ones even when it is otherwise invalid. A repeated key is reported as
/// `duplicate-entry` at the later entry. That only adds an error; the items are still returned.
/// Every entry is checked, even after one fails. A value that isn't an array is `invalid-type` at
/// `at`.
fn array<'a, K: Ord, T>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
    mut item: impl FnMut(&'a JsonValue, &Pointer, &mut Vec<FormatError>) -> (Option<K>, Option<T>),
) -> Option<Vec<T>> {
    let JsonValue::Array(entries) = value else {
        errors.push(FormatError::at(FormatCode::InvalidType, at));
        return None;
    };
    let mut seen = BTreeSet::new();
    let mut complete = true;
    let mut items = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let here = at.index(i);
        let (key, checked) = item(entry, &here, errors);
        if let Some(key) = key
            && !seen.insert(key)
        {
            errors.push(FormatError::at(FormatCode::DuplicateEntry, &here));
        }
        match checked {
            Some(checked) => items.push(checked),
            None => complete = false,
        }
    }
    complete.then_some(items)
}

// ---- Origins, the content digest and the selection
//
// The parts of the two formats built from the helpers above. Each part checks every entry, even
// after one fails, and compares an entry for duplicates whenever its key can be read.
//
// A property's JSON value is `property`, and the string checked from it `text`. A required
// property is read with `object.get(key).and_then(...)`: [`object`] has already required it, so
// it is always there, and `get` only avoids indexing, which could panic.

/// Which of the three kinds an origin is, given by its one property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OriginKind {
    Path,
    Git,
    Archive,
}

/// What a requested Git origin follows: one of `commit`, `tag` or `branch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRef {
    Commit(String),
    Tag(String),
    Branch(String),
}

/// Where an archive is: a path in the workspace, or a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveLocation {
    Path(String),
    Url(String),
}

/// An archive origin: where the archive is, and the SHA-256 of the archive file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub location: ArchiveLocation,
    /// The SHA-256 of the archive file's bytes, as 64 lowercase hexadecimal digits.
    pub sha256: String,
}

/// A Git origin as a binding requests it: a repository, a directory in it, and what to follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRequest {
    /// The repository URL.
    pub url: String,
    /// The package's directory in the repository, `.` for its root.
    pub subdirectory: String,
    /// The commit, tag or branch to follow.
    pub git_ref: GitRef,
}

/// A Git origin as resolved: a repository, a directory in it, and a full commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommit {
    /// The repository URL.
    pub url: String,
    /// The package's directory in the repository, `.` for its root.
    pub subdirectory: String,
    /// The full commit id.
    pub commit: String,
}

/// The origin a binding in the sources file requests. A path's `kind` belongs to the binding,
/// which adds it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RequestedOrigin {
    Path(String),
    Git(GitRequest),
    Archive(Archive),
}

/// An origin as resolved, in a provider-set entry and later in the lock: Git is at a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedOrigin {
    Path(String),
    Git(GitCommit),
    Archive(Archive),
}

/// The content digest of a provided package. Its algorithm is always SHA-256, so only the value is
/// kept. `format` and `policy` are kept as given (included-tree.md H3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentDigest {
    /// The digest format, such as `included-tree-v1`.
    pub format: String,
    /// The inclusion policy, such as `default-v1`.
    pub policy: String,
    /// The digest, as 64 lowercase hexadecimal digits.
    pub sha256: String,
}

/// A provider-set description named by a sources file: its path and the SHA-256 of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetSelection {
    /// The description's path in the workspace.
    pub path: String,
    /// The SHA-256 of the description file's bytes, as 64 lowercase hexadecimal digits.
    pub sha256: String,
}

/// Returns the kind of the origin at `at` and the value of its single property.
///
/// An origin is an object with exactly one property: `path`, `git` or `archive`. Anything else
/// (no property, two of them, or another name) is `invalid-origin` at the origin itself, rather
/// than `unknown-property` or `missing-property`. A value that isn't an object is `invalid-type`.
fn origin_kind<'a>(
    value: &'a JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<(OriginKind, &'a JsonValue)> {
    let JsonValue::Object(object) = value else {
        errors.push(FormatError::at(FormatCode::InvalidType, at));
        return None;
    };
    let found = if object.len() == 1
        && let Some((key, inner)) = object.iter().next()
    {
        match key.as_str() {
            "path" => Some((OriginKind::Path, inner)),
            "git" => Some((OriginKind::Git, inner)),
            "archive" => Some((OriginKind::Archive, inner)),
            _ => None,
        }
    } else {
        None
    };
    if found.is_none() {
        errors.push(FormatError::at(FormatCode::InvalidOrigin, at));
    }
    found
}

/// Returns the archive at `at` if it has a valid `sha256` and exactly one valid `path` or `url`.
///
/// Having neither `path` nor `url`, or both, is `invalid-origin` at the archive. A missing
/// `sha256` is reported but doesn't stop the location from being checked, unlike a missing
/// property in a plain [`object`].
fn archive(value: &JsonValue, at: &Pointer, errors: &mut Vec<FormatError>) -> Option<Archive> {
    let object = object(value, &[], &["path", "url", "sha256"], at, errors)?;
    let sha256_at = at.key("sha256");
    let sha256 = match object.get("sha256") {
        Some(property) => checked(property, &sha256_at, errors, check_sha256),
        None => {
            errors.push(FormatError::at(FormatCode::MissingProperty, &sha256_at));
            None
        }
    };
    let location = match (object.get("path"), object.get("url")) {
        (Some(property), None) => path(property, &at.key("path"), errors)
            .map(|text| ArchiveLocation::Path(text.to_owned())),
        (None, Some(property)) => {
            url(property, &at.key("url"), errors).map(|text| ArchiveLocation::Url(text.to_owned()))
        }
        _ => {
            // Neither or both.
            errors.push(FormatError::at(FormatCode::InvalidOrigin, at));
            None
        }
    };
    Some(Archive {
        location: location?,
        sha256: sha256?.to_owned(),
    })
}

/// Returns the origin a binding asks for at `at`, and its kind.
///
/// The kind is returned whenever the origin has one, even if its contents are invalid, because
/// the binding checks its own `kind` property against it.
fn requested_origin(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<OriginKind>, Option<RequestedOrigin>) {
    let Some((kind, inner)) = origin_kind(value, at, errors) else {
        return (None, None);
    };
    let origin = match kind {
        OriginKind::Path => {
            path(inner, &at.key("path"), errors).map(|text| RequestedOrigin::Path(text.to_owned()))
        }
        OriginKind::Git => requested_git(inner, &at.key("git"), errors).map(RequestedOrigin::Git),
        OriginKind::Archive => {
            archive(inner, &at.key("archive"), errors).map(RequestedOrigin::Archive)
        }
    };
    (Some(kind), origin)
}

/// Checks the Git object of a requested origin at `at`.
///
/// It needs a `url`, a `subdirectory`, and exactly one of `commit`, `tag` and `branch`. Having
/// none of those or more than one is `invalid-origin` at the Git object, and then their values
/// aren't checked. This is its own function so that `?` returns from here rather than from
/// [`requested_origin`].
fn requested_git(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<GitRequest> {
    let object = object(
        value,
        &["url", "subdirectory"],
        &["commit", "tag", "branch"],
        at,
        errors,
    )?;
    let (repository, subdirectory) = git_location(object, at, errors);
    let git_ref = match (
        object.get("commit"),
        object.get("tag"),
        object.get("branch"),
    ) {
        (Some(property), None, None) => checked(property, &at.key("commit"), errors, check_commit)
            .map(|text| GitRef::Commit(text.to_owned())),
        (None, Some(property), None) => {
            non_empty(property, &at.key("tag"), errors).map(|text| GitRef::Tag(text.to_owned()))
        }
        (None, None, Some(property)) => non_empty(property, &at.key("branch"), errors)
            .map(|text| GitRef::Branch(text.to_owned())),
        _ => {
            // None of them, or more than one.
            errors.push(FormatError::at(FormatCode::InvalidOrigin, at));
            None
        }
    };
    Some(GitRequest {
        url: repository?.to_owned(),
        subdirectory: subdirectory?.to_owned(),
        git_ref: git_ref?,
    })
}

/// Checks the `url` and `subdirectory` of a Git object at `at`. Both kinds of Git origin have
/// them.
///
/// Both are checked, and each is reported separately, before either one is used.
fn git_location<'a>(
    object: &'a JsonObject,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> (Option<&'a str>, Option<&'a str>) {
    let repository = object
        .get("url")
        .and_then(|property| url(property, &at.key("url"), errors));
    let subdirectory = object
        .get("subdirectory")
        .and_then(|property| path(property, &at.key("subdirectory"), errors));
    (repository, subdirectory)
}

/// The origin at `at` as resolved, in a provider-set entry: a path, Git at a full commit, or an
/// archive.
fn resolved_origin(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<ResolvedOrigin> {
    let (kind, inner) = origin_kind(value, at, errors)?;
    match kind {
        OriginKind::Path => {
            path(inner, &at.key("path"), errors).map(|text| ResolvedOrigin::Path(text.to_owned()))
        }
        OriginKind::Git => resolved_git(inner, &at.key("git"), errors).map(ResolvedOrigin::Git),
        OriginKind::Archive => {
            archive(inner, &at.key("archive"), errors).map(ResolvedOrigin::Archive)
        }
    }
}

/// The Git object of a resolved origin at `at`: a `url`, a `subdirectory` and a full `commit`.
/// A `tag` or `branch` is an unknown property here.
fn resolved_git(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<GitCommit> {
    let object = object(value, &["url", "subdirectory", "commit"], &[], at, errors)?;
    let (repository, subdirectory) = git_location(object, at, errors);
    let commit = object
        .get("commit")
        .and_then(|property| checked(property, &at.key("commit"), errors, check_commit));
    Some(GitCommit {
        url: repository?.to_owned(),
        subdirectory: subdirectory?.to_owned(),
        commit: commit?.to_owned(),
    })
}

/// The content digest at `at`, of a provided package.
///
/// All four properties must be strings, and each one that isn't is reported, as every other check
/// here does. When `algorithm` and `value` are both strings, a wrong algorithm or a value that
/// isn't 64 lowercase hexadecimal digits is one `invalid-digest` at the digest itself. `format`
/// and `policy` aren't checked further. A wrong one fails when the digest is recomputed
/// (included-tree.md H3).
fn content_digest(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<ContentDigest> {
    let object = object(
        value,
        &["format", "policy", "algorithm", "value"],
        &[],
        at,
        errors,
    )?;
    let mut string_property = |key: &str| {
        object
            .get(key)
            .and_then(|property| string(property, &at.key(key), errors))
    };
    let format = string_property("format");
    let policy = string_property("policy");
    let algorithm = string_property("algorithm");
    let sha256 = string_property("value");
    if let (Some(algorithm), Some(sha256)) = (algorithm, sha256)
        && (algorithm != "sha256" || check_sha256(sha256).is_err())
    {
        errors.push(FormatError::at(
            FormatCode::Value(ValueError::InvalidDigest),
            at,
        ));
        return None;
    }
    Some(ContentDigest {
        format: format?.to_owned(),
        policy: policy?.to_owned(),
        sha256: sha256?.to_owned(),
    })
}

/// Checks the provider-set selection at `at`. It is either `null` for none, or the description's
/// `path` and the SHA-256 of its file.
///
/// The outer `Option` says whether the selection is valid, and the inner one whether it names a
/// provider set. Each value is reported at its own pointer. A `url` counts as an unknown
/// property, not as another way to name the description (vector `provider-set-url`).
fn selection(
    value: &JsonValue,
    at: &Pointer,
    errors: &mut Vec<FormatError>,
) -> Option<Option<ProviderSetSelection>> {
    if matches!(value, JsonValue::Null) {
        return Some(None);
    }
    let object = object(value, &["path", "sha256"], &[], at, errors)?;
    let file = object
        .get("path")
        .and_then(|property| path(property, &at.key("path"), errors));
    let sha256 = object
        .get("sha256")
        .and_then(|property| checked(property, &at.key("sha256"), errors, check_sha256));
    Some(Some(ProviderSetSelection {
        path: file?.to_owned(),
        sha256: sha256?.to_owned(),
    }))
}

/// A document that breaks its format's rules, with every error found.
///
/// The errors are sorted by the UTF-8 bytes of the pointer, then by the code's text
/// (docs/specs/shared-formats.md section 8), so two tools that find the same errors list them
/// the same way. There is always at least one. The message names every code and pointer; there
/// is no source, because the errors are the root cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDocument {
    // Private, so that only `new` can make one, and the list stays sorted and non-empty.
    errors: Vec<FormatError>,
}

impl InvalidDocument {
    /// A document with these errors, given in any order. There must be at least one.
    pub(crate) fn new(mut errors: Vec<FormatError>) -> Self {
        debug_assert!(
            !errors.is_empty(),
            "an invalid document has at least one error"
        );
        // Tuples compare item by item, and `&str` compares by its UTF-8 bytes.
        errors.sort_by(|a, b| {
            (a.pointer.as_str(), a.code.code()).cmp(&(b.pointer.as_str(), b.code.code()))
        });
        InvalidDocument { errors }
    }

    /// The errors, sorted.
    pub fn errors(&self) -> &[FormatError] {
        &self.errors
    }
}

impl fmt::Display for InvalidDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid document:")?;
        for (i, error) in self.errors.iter().enumerate() {
            let separator = if i == 0 { " " } else { ", " };
            // The pointer is quoted, so that the root pointer `""` is visible.
            write!(f, "{separator}{} at {:?}", error.code.code(), error.pointer)?;
        }
        Ok(())
    }
}

impl std::error::Error for InvalidDocument {}

/// An RFC 6901 JSON Pointer to a value in a document, built one step at a time as validation
/// walks down into the document. Callers see only its text, in [`FormatError::pointer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pointer(String);

impl Pointer {
    /// The pointer to the whole document, `""`.
    pub(crate) fn root() -> Self {
        Pointer(String::new())
    }

    /// The pointer to member `key` of the object here, escaped as RFC 6901 section 3 requires.
    pub(crate) fn key(&self, key: &str) -> Self {
        // `~` first, or the `~` that escaping `/` adds would be escaped again.
        let escaped = key.replace('~', "~0").replace('/', "~1");
        Pointer(format!("{}/{escaped}", self.0))
    }

    /// The pointer to item `index` of the array here.
    pub(crate) fn index(&self, index: usize) -> Self {
        Pointer(format!("{}/{index}", self.0))
    }

    /// The pointer's text, as a [`FormatError`] holds it.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        JsonLimits, JsonValue, ReadError, ValueError, check_commit, check_sha256, parse_json,
    };

    fn error(code: FormatCode, pointer: &str) -> FormatError {
        FormatError {
            code,
            pointer: pointer.to_string(),
        }
    }

    /// An invalid document's errors as `(code, pointer)` pairs, in its order.
    fn pairs(document: &InvalidDocument) -> Vec<(&'static str, &str)> {
        document
            .errors()
            .iter()
            .map(|error| (error.code.code(), error.pointer.as_str()))
            .collect()
    }

    #[test]
    fn pointers_are_built_from_keys_and_indexes() {
        let root = Pointer::root();
        assert_eq!(root.as_str(), "");
        assert_eq!(
            root.key("bindings").index(3).key("iri").as_str(),
            "/bindings/3/iri"
        );
        // Building a child leaves the parent as it was.
        let bindings = root.key("bindings");
        let _ = bindings.index(0);
        assert_eq!(bindings.as_str(), "/bindings");
    }

    #[test]
    fn pointers_escape_tilde_and_slash() {
        // RFC 6901 section 3: `~` becomes `~0` and `/` becomes `~1`, with `~` first, so that a
        // key spelled `~1` is not read back as `/`.
        let root = Pointer::root();
        assert_eq!(root.key("a/b").as_str(), "/a~1b");
        assert_eq!(root.key("m~n").as_str(), "/m~0n");
        assert_eq!(root.key("~1").as_str(), "/~01");
        assert_eq!(root.key("").as_str(), "/");
    }

    #[test]
    fn errors_are_sorted_by_pointer_then_code() {
        // docs/specs/shared-formats.md section 8: by the pointer's UTF-8 bytes, then by code. A
        // pointer sorts before the pointers below it, and `é` (0xC3 0xA9) after `z`. Codes at one
        // pointer are compared as text, not in the enum's order.
        let document = InvalidDocument::new(vec![
            error(FormatCode::UnknownProperty, "/providerSet/url"),
            error(FormatCode::MissingProperty, "/providerSet/path"),
            error(FormatCode::InvalidOrigin, "/b"),
            error(FormatCode::Value(ValueError::InvalidCommit), "/b"),
            error(FormatCode::DuplicateEntry, "/b"),
            error(FormatCode::UnknownProperty, "/\u{E9}"),
            error(FormatCode::MissingProperty, "/z"),
            error(FormatCode::InvalidValue, "/a/b"),
            error(FormatCode::InvalidValue, "/a"),
            error(FormatCode::Read(ReadError::InvalidJson), ""),
        ]);
        assert_eq!(
            pairs(&document),
            [
                ("invalid-json", ""),
                ("invalid-value", "/a"),
                ("invalid-value", "/a/b"),
                ("duplicate-entry", "/b"),
                ("invalid-commit", "/b"),
                ("invalid-origin", "/b"),
                ("missing-property", "/providerSet/path"),
                ("unknown-property", "/providerSet/url"),
                ("missing-property", "/z"),
                ("unknown-property", "/\u{E9}"),
            ]
        );
    }

    #[test]
    fn an_invalid_document_names_every_error() {
        // The message is for a person: every code and pointer, whatever the layout.
        let document = InvalidDocument::new(vec![
            error(FormatCode::MissingProperty, "/providerSet/sha256"),
            error(FormatCode::UnknownProperty, "/lockfile"),
        ]);
        let message = document.to_string();
        for part in [
            "missing-property",
            "/providerSet/sha256",
            "unknown-property",
            "/lockfile",
        ] {
            assert!(message.contains(part), "{part:?} is not in {message:?}");
        }
        // The errors are the root cause; a file's error wraps the document as its source.
        assert!(std::error::Error::source(&document).is_none());
    }

    // ---- the checking helpers

    /// A test document, read with the default limits.
    fn json(text: &str) -> JsonValue {
        parse_json(text.as_bytes(), JsonLimits::default()).expect("test JSON is valid")
    }

    /// Errors as `(code, pointer)` pairs, sorted as an [`InvalidDocument`] sorts them, so a test
    /// does not depend on the order a helper reports in.
    fn found(errors: &[FormatError]) -> Vec<(&'static str, &str)> {
        let mut found: Vec<_> = errors
            .iter()
            .map(|error| (error.code.code(), error.pointer.as_str()))
            .collect();
        found.sort_by(|a, b| (a.1, a.0).cmp(&(b.1, b.0)));
        found
    }

    /// The pointer most tests check at: `/x`.
    fn at() -> Pointer {
        Pointer::root().key("x")
    }

    #[test]
    fn an_error_is_built_at_a_pointer() {
        let error = FormatError::at(FormatCode::MissingProperty, &at().key("a/b"));
        assert_eq!(error, self::error(FormatCode::MissingProperty, "/x/a~1b"));
    }

    #[test]
    fn object_refuses_another_type() {
        for text in ["[]", "\"a\"", "null", "true"] {
            let value = json(text);
            let mut errors = Vec::new();
            assert_eq!(
                object(&value, &["a"], &[], &at(), &mut errors),
                None,
                "{text}"
            );
            assert_eq!(found(&errors), [("invalid-type", "/x")], "{text}");
        }
    }

    #[test]
    fn object_reports_unknown_and_missing_properties_together() {
        // Each at the property's own pointer, escaped; a missing property makes it unusable.
        let value = json(r#"{"a": "", "c": "", "d/e": ""}"#);
        let mut errors = Vec::new();
        assert_eq!(object(&value, &["a", "b"], &[], &at(), &mut errors), None);
        assert_eq!(
            found(&errors),
            [
                ("missing-property", "/x/b"),
                ("unknown-property", "/x/c"),
                ("unknown-property", "/x/d~1e"),
            ]
        );
    }

    #[test]
    fn object_with_only_unknown_properties_can_still_be_checked() {
        // The unknown property is reported, and checking goes on below the object.
        let value = json(r#"{"a": "", "c": ""}"#);
        let mut errors = Vec::new();
        let checked = object(&value, &["a"], &[], &at(), &mut errors);
        assert!(checked.is_some_and(|members| members.contains_key("a")));
        assert_eq!(found(&errors), [("unknown-property", "/x/c")]);
    }

    #[test]
    fn object_accepts_optional_properties_given_or_not() {
        for text in [r#"{"a": ""}"#, r#"{"a": "", "o": ""}"#] {
            let value = json(text);
            let mut errors = Vec::new();
            assert!(
                object(&value, &["a"], &["o"], &at(), &mut errors).is_some(),
                "{text}"
            );
            assert!(errors.is_empty(), "{text}: {errors:?}");
        }
    }

    #[test]
    fn string_refuses_another_type_but_not_the_empty_string() {
        let mut errors = Vec::new();
        assert_eq!(string(&json("true"), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);

        let mut errors = Vec::new();
        assert_eq!(string(&json(r#""""#), &at(), &mut errors), Some(""));
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn non_empty_refuses_the_empty_string() {
        let mut errors = Vec::new();
        assert_eq!(non_empty(&json(r#""""#), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-value", "/x")]);

        let mut errors = Vec::new();
        assert_eq!(
            non_empty(&json(r#""abc""#), &at(), &mut errors),
            Some("abc")
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn non_empty_reports_only_the_type_of_a_non_string() {
        let mut errors = Vec::new();
        assert_eq!(non_empty(&json("null"), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn path_reports_the_value_rule_it_breaks() {
        // The value code keeps its own spelling (docs/specs/shared-formats.md section 6).
        let mut errors = Vec::new();
        assert_eq!(path(&json(r#""/abs""#), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("absolute-path", "/x")]);

        let mut errors = Vec::new();
        assert_eq!(path(&json(r#""""#), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("empty-path", "/x")]);
    }

    #[test]
    fn path_reports_only_the_type_of_a_non_string() {
        let mut errors = Vec::new();
        assert_eq!(path(&json("[]"), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn path_accepts_a_valid_path() {
        let mut errors = Vec::new();
        assert_eq!(
            path(&json(r#""models/a.sysml""#), &at(), &mut errors),
            Some("models/a.sysml")
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// An array item for the `array` tests: a string is keyed by its text and is valid unless it
    /// is empty, so `""` stands for an entry that has a key but is otherwise invalid. Anything
    /// else is `invalid-type`, with no key.
    fn item<'a>(
        value: &'a JsonValue,
        at: &Pointer,
        errors: &mut Vec<FormatError>,
    ) -> (Option<&'a str>, Option<&'a str>) {
        let key = string(value, at, errors);
        (key, key.filter(|text| !text.is_empty()))
    }

    #[test]
    fn array_refuses_another_type() {
        let mut errors = Vec::new();
        assert_eq!(array(&json("{}"), &at(), &mut errors, item), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn array_gives_every_item_in_order() {
        let mut errors = Vec::new();
        assert_eq!(
            array(&json(r#"["b", "a"]"#), &at(), &mut errors, item),
            Some(vec!["b", "a"])
        );
        assert!(errors.is_empty(), "{errors:?}");

        let mut errors = Vec::new();
        assert_eq!(array(&json("[]"), &at(), &mut errors, item), Some(vec![]));
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn array_reports_each_repeat_at_the_later_entry() {
        // The first "a" is not a duplicate; each later one is. A repeat only reports: the
        // document is already invalid by its error list.
        let mut errors = Vec::new();
        assert_eq!(
            array(&json(r#"["a", "a", "b", "a"]"#), &at(), &mut errors, item),
            Some(vec!["a", "a", "b", "a"])
        );
        assert_eq!(
            found(&errors),
            [("duplicate-entry", "/x/1"), ("duplicate-entry", "/x/3")]
        );
    }

    #[test]
    fn array_compares_an_invalid_item_that_has_a_key() {
        // As for a binding with a bad origin but a readable `iri`.
        let mut errors = Vec::new();
        assert_eq!(array(&json(r#"["", ""]"#), &at(), &mut errors, item), None);
        assert_eq!(found(&errors), [("duplicate-entry", "/x/1")]);
    }

    #[test]
    fn array_does_not_compare_an_item_without_a_key() {
        // Each item is checked at its own index.
        let mut errors = Vec::new();
        assert_eq!(
            array(&json(r#"[null, null, "a"]"#), &at(), &mut errors, item),
            None
        );
        assert_eq!(
            found(&errors),
            [("invalid-type", "/x/0"), ("invalid-type", "/x/1")]
        );
    }

    // ---- origins, the content digest and the selection

    /// A valid SHA-256, of a file or a tree.
    const SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A valid Git commit: a full SHA-1 object id.
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn checked_applies_its_value_rule() {
        let mut errors = Vec::new();
        assert_eq!(
            checked(&json(r#""abc""#), &at(), &mut errors, check_sha256),
            None
        );
        assert_eq!(found(&errors), [("invalid-digest", "/x")]);

        let mut errors = Vec::new();
        assert_eq!(
            checked(&json(r#""0123abc""#), &at(), &mut errors, check_commit),
            None
        );
        assert_eq!(found(&errors), [("invalid-commit", "/x")]);

        let mut errors = Vec::new();
        assert_eq!(
            checked(
                &json(&format!(r#""{COMMIT}""#)),
                &at(),
                &mut errors,
                check_commit
            ),
            Some(COMMIT)
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn checked_reports_only_the_type_of_a_non_string() {
        let mut errors = Vec::new();
        assert_eq!(
            checked(&json("null"), &at(), &mut errors, check_sha256),
            None
        );
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn url_refuses_the_empty_string_before_its_value_rule() {
        let mut errors = Vec::new();
        assert_eq!(url(&json(r#""""#), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-value", "/x")]);
    }

    #[test]
    fn url_reports_the_value_rule_it_breaks() {
        for (text, code) in [
            (r#""https://user@example.com/a.git""#, "credentials-in-url"),
            (r#""file:///srv/a.git""#, "local-url"),
        ] {
            let mut errors = Vec::new();
            assert_eq!(url(&json(text), &at(), &mut errors), None, "{text}");
            assert_eq!(found(&errors), [(code, "/x")], "{text}");
        }
    }

    #[test]
    fn url_accepts_a_valid_url() {
        let mut errors = Vec::new();
        assert_eq!(
            url(&json(r#""https://example.com/a.git""#), &at(), &mut errors),
            Some("https://example.com/a.git")
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn origin_kind_refuses_another_type() {
        let mut errors = Vec::new();
        assert_eq!(origin_kind(&json("[]"), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn origin_kind_needs_exactly_one_known_property() {
        // Not `unknown-property` or `missing-property`: the origin as a whole is wrong (vector
        // `two-origins`).
        for text in ["{}", r#"{"svn": ""}"#, r#"{"path": ".", "git": {}}"#] {
            let mut errors = Vec::new();
            assert_eq!(origin_kind(&json(text), &at(), &mut errors), None, "{text}");
            assert_eq!(found(&errors), [("invalid-origin", "/x")], "{text}");
        }
    }

    #[test]
    fn origin_kind_gives_the_kind_and_its_value() {
        // The value is not looked at here, whatever it is.
        for (text, kind) in [
            (r#"{"path": null}"#, OriginKind::Path),
            (r#"{"git": null}"#, OriginKind::Git),
            (r#"{"archive": null}"#, OriginKind::Archive),
        ] {
            let mut errors = Vec::new();
            assert_eq!(
                origin_kind(&json(text), &at(), &mut errors),
                Some((kind, &JsonValue::Null)),
                "{text}"
            );
            assert!(errors.is_empty(), "{text}: {errors:?}");
        }
    }

    #[test]
    fn archive_refuses_another_type() {
        let mut errors = Vec::new();
        assert_eq!(archive(&json(r#""a.kpar""#), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn archive_is_at_a_path_or_a_url() {
        let mut errors = Vec::new();
        let value = json(&format!(r#"{{"path": "a.kpar", "sha256": "{SHA256}"}}"#));
        assert_eq!(
            archive(&value, &at(), &mut errors),
            Some(Archive {
                location: ArchiveLocation::Path("a.kpar".into()),
                sha256: SHA256.into(),
            })
        );
        assert!(errors.is_empty(), "{errors:?}");

        let mut errors = Vec::new();
        let value = json(&format!(
            r#"{{"url": "https://example.com/a.kpar", "sha256": "{SHA256}"}}"#
        ));
        assert_eq!(
            archive(&value, &at(), &mut errors),
            Some(Archive {
                location: ArchiveLocation::Url("https://example.com/a.kpar".into()),
                sha256: SHA256.into(),
            })
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn archive_needs_exactly_one_of_path_and_url() {
        // At the archive itself (vector `archive-path-and-url`).
        for text in [
            format!(
                r#"{{"path": "a.kpar", "url": "https://example.com/a.kpar", "sha256": "{SHA256}"}}"#
            ),
            format!(r#"{{"sha256": "{SHA256}"}}"#),
        ] {
            let mut errors = Vec::new();
            assert_eq!(archive(&json(&text), &at(), &mut errors), None, "{text}");
            assert_eq!(found(&errors), [("invalid-origin", "/x")], "{text}");
        }
    }

    #[test]
    fn archive_checks_its_location_without_a_sha256() {
        // A missing `sha256` does not stop `path` being checked, unlike a missing property of a
        // plain object (vector `archive-without-sha256`).
        let mut errors = Vec::new();
        assert_eq!(
            archive(&json(r#"{"path": "/a.kpar"}"#), &at(), &mut errors),
            None
        );
        assert_eq!(
            found(&errors),
            [
                ("absolute-path", "/x/path"),
                ("missing-property", "/x/sha256")
            ]
        );
    }

    #[test]
    fn archive_reports_its_values_and_unknown_properties() {
        // Vectors `archive-short-sha256` and `archive-file-url`.
        let mut errors = Vec::new();
        let value = json(r#"{"url": "file:///a.kpar", "sha256": "abc", "size": ""}"#);
        assert_eq!(archive(&value, &at(), &mut errors), None);
        assert_eq!(
            found(&errors),
            [
                ("invalid-digest", "/x/sha256"),
                ("unknown-property", "/x/size"),
                ("local-url", "/x/url"),
            ]
        );
    }

    #[test]
    fn requested_origin_is_a_path_git_or_archive() {
        let git = |reference: &str| {
            format!(
                r#"{{"git": {{"url": "https://example.com/a.git", "subdirectory": ".", {reference}}}}}"#
            )
        };
        let request = |git_ref| {
            RequestedOrigin::Git(GitRequest {
                url: "https://example.com/a.git".into(),
                subdirectory: ".".into(),
                git_ref,
            })
        };
        let cases = [
            (
                r#"{"path": "models"}"#.to_owned(),
                OriginKind::Path,
                RequestedOrigin::Path("models".into()),
            ),
            (
                git(&format!(r#""commit": "{COMMIT}""#)),
                OriginKind::Git,
                request(GitRef::Commit(COMMIT.into())),
            ),
            (
                git(r#""tag": "v1.0.0""#),
                OriginKind::Git,
                request(GitRef::Tag("v1.0.0".into())),
            ),
            (
                git(r#""branch": "main""#),
                OriginKind::Git,
                request(GitRef::Branch("main".into())),
            ),
            (
                format!(r#"{{"archive": {{"path": "a.kpar", "sha256": "{SHA256}"}}}}"#),
                OriginKind::Archive,
                RequestedOrigin::Archive(Archive {
                    location: ArchiveLocation::Path("a.kpar".into()),
                    sha256: SHA256.into(),
                }),
            ),
        ];
        for (text, kind, origin) in cases {
            let mut errors = Vec::new();
            assert_eq!(
                requested_origin(&json(&text), &at(), &mut errors),
                (Some(kind), Some(origin)),
                "{text}"
            );
            assert!(errors.is_empty(), "{text}: {errors:?}");
        }
    }

    #[test]
    fn requested_origin_gives_its_kind_even_when_invalid() {
        // A binding needs the kind to check its own `kind` property.
        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json(r#"{"path": "/models"}"#), &at(), &mut errors),
            (Some(OriginKind::Path), None)
        );
        assert_eq!(found(&errors), [("absolute-path", "/x/path")]);

        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(
                &json(r#"{"git": "https://example.com/a.git"}"#),
                &at(),
                &mut errors
            ),
            (Some(OriginKind::Git), None)
        );
        assert_eq!(found(&errors), [("invalid-type", "/x/git")]);

        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json(r#"{"archive": {}}"#), &at(), &mut errors),
            (Some(OriginKind::Archive), None)
        );
        assert_eq!(
            found(&errors),
            [
                ("invalid-origin", "/x/archive"),
                ("missing-property", "/x/archive/sha256"),
            ]
        );
    }

    #[test]
    fn requested_origin_without_a_kind() {
        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json("{}"), &at(), &mut errors),
            (None, None)
        );
        assert_eq!(found(&errors), [("invalid-origin", "/x")]);
    }

    #[test]
    fn requested_git_names_exactly_one_reference() {
        // At the Git object (vectors `git-without-ref` and `git-tag-and-branch`). The values of
        // the references are not checked then.
        for reference in ["", r#", "tag": "", "branch": "main""#] {
            let text = format!(
                r#"{{"git": {{"url": "https://example.com/a.git", "subdirectory": "."{reference}}}}}"#
            );
            let mut errors = Vec::new();
            assert_eq!(
                requested_origin(&json(&text), &at(), &mut errors),
                (Some(OriginKind::Git), None),
                "{text}"
            );
            assert_eq!(found(&errors), [("invalid-origin", "/x/git")], "{text}");
        }
    }

    #[test]
    fn requested_git_checks_each_value() {
        // Vectors `git-short-commit`, `git-empty-tag`, `git-without-subdirectory` and
        // `git-credentials`, one at a time.
        for (git, error) in [
            (
                r#"{"url": "https://example.com/a.git", "subdirectory": ".", "commit": "0123abc"}"#,
                ("invalid-commit", "/x/git/commit"),
            ),
            (
                r#"{"url": "https://example.com/a.git", "subdirectory": ".", "tag": ""}"#,
                ("invalid-value", "/x/git/tag"),
            ),
            (
                r#"{"url": "https://example.com/a.git", "branch": "main"}"#,
                ("missing-property", "/x/git/subdirectory"),
            ),
            (
                r#"{"url": "https://user@example.com/a.git", "subdirectory": ".", "branch": "main"}"#,
                ("credentials-in-url", "/x/git/url"),
            ),
            (
                r#"{"url": "https://example.com/a.git", "subdirectory": "/", "branch": "main"}"#,
                ("absolute-path", "/x/git/subdirectory"),
            ),
        ] {
            let text = format!(r#"{{"git": {git}}}"#);
            let mut errors = Vec::new();
            assert_eq!(
                requested_origin(&json(&text), &at(), &mut errors),
                (Some(OriginKind::Git), None),
                "{text}"
            );
            assert_eq!(found(&errors), [error], "{text}");
        }
    }

    #[test]
    fn requested_git_reports_its_url_and_subdirectory_together() {
        let text = r#"{"git": {"url": "", "subdirectory": "a/../b", "tag": "v1"}}"#;
        let mut errors = Vec::new();
        assert_eq!(
            requested_origin(&json(text), &at(), &mut errors),
            (Some(OriginKind::Git), None)
        );
        assert_eq!(
            found(&errors),
            [
                ("invalid-segment", "/x/git/subdirectory"),
                ("invalid-value", "/x/git/url"),
            ]
        );
    }

    #[test]
    fn resolved_origin_is_a_path_git_commit_or_archive() {
        let cases = [
            (
                r#"{"path": "models"}"#.to_owned(),
                ResolvedOrigin::Path("models".into()),
            ),
            (
                format!(
                    r#"{{"git": {{"url": "https://example.com/a.git", "subdirectory": "lib", "commit": "{COMMIT}"}}}}"#
                ),
                ResolvedOrigin::Git(GitCommit {
                    url: "https://example.com/a.git".into(),
                    subdirectory: "lib".into(),
                    commit: COMMIT.into(),
                }),
            ),
            (
                format!(
                    r#"{{"archive": {{"url": "https://example.com/a.kpar", "sha256": "{SHA256}"}}}}"#
                ),
                ResolvedOrigin::Archive(Archive {
                    location: ArchiveLocation::Url("https://example.com/a.kpar".into()),
                    sha256: SHA256.into(),
                }),
            ),
        ];
        for (text, origin) in cases {
            let mut errors = Vec::new();
            assert_eq!(
                resolved_origin(&json(&text), &at(), &mut errors),
                Some(origin),
                "{text}"
            );
            assert!(errors.is_empty(), "{text}: {errors:?}");
        }
    }

    #[test]
    fn resolved_git_needs_a_commit_and_no_other_reference() {
        // Vector `entry-git-tag`.
        let text =
            r#"{"git": {"url": "https://example.com/a.git", "subdirectory": ".", "tag": "v1"}}"#;
        let mut errors = Vec::new();
        assert_eq!(resolved_origin(&json(text), &at(), &mut errors), None);
        assert_eq!(
            found(&errors),
            [
                ("missing-property", "/x/git/commit"),
                ("unknown-property", "/x/git/tag"),
            ]
        );
    }

    #[test]
    fn resolved_origin_reports_what_is_wrong() {
        for (text, error) in [
            (r#"{"path": "a", "git": {}}"#.to_owned(), ("invalid-origin", "/x")),
            (r#"{"path": "a\\b"}"#.to_owned(), ("backslash", "/x/path")),
            (
                r#"{"git": {"url": "https://example.com/a.git", "subdirectory": ".", "commit": "0123abc"}}"#
                    .to_owned(),
                ("invalid-commit", "/x/git/commit"),
            ),
            (
                format!(r#"{{"archive": {{"url": "file:///a.kpar", "sha256": "{SHA256}"}}}}"#),
                ("local-url", "/x/archive/url"),
            ),
        ] {
            let mut errors = Vec::new();
            assert_eq!(
                resolved_origin(&json(&text), &at(), &mut errors),
                None,
                "{text}"
            );
            assert_eq!(found(&errors), [error], "{text}");
        }
    }

    /// A content digest with these four values, each JSON text.
    fn digest(format: &str, policy: &str, algorithm: &str, value: &str) -> JsonValue {
        json(&format!(
            r#"{{"format": {format}, "policy": {policy}, "algorithm": {algorithm}, "value": {value}}}"#
        ))
    }

    #[test]
    fn content_digest_holds_its_format_policy_and_sha256() {
        // `format` and `policy` are not checked here; a wrong one fails when the digest is
        // recomputed (included-tree.md H3).
        let mut errors = Vec::new();
        let value = digest(
            r#""any format""#,
            r#""any policy""#,
            r#""sha256""#,
            &format!(r#""{SHA256}""#),
        );
        assert_eq!(
            content_digest(&value, &at(), &mut errors),
            Some(ContentDigest {
                format: "any format".into(),
                policy: "any policy".into(),
                sha256: SHA256.into(),
            })
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn content_digest_reports_one_invalid_digest_at_the_digest() {
        // At the digest itself, not at `algorithm` or `value`, and once whichever is wrong
        // (vector `entry-sha1-digest`).
        let good = format!(r#""{SHA256}""#);
        for (algorithm, value) in [
            (r#""sha1""#, good.as_str()),
            (r#""SHA256""#, good.as_str()),
            (r#""sha256""#, r#""abc""#),
            (r#""sha1""#, r#""abc""#),
        ] {
            let mut errors = Vec::new();
            let digest = digest(r#""f""#, r#""p""#, algorithm, value);
            assert_eq!(
                content_digest(&digest, &at(), &mut errors),
                None,
                "{algorithm} {value}"
            );
            assert_eq!(
                found(&errors),
                [("invalid-digest", "/x")],
                "{algorithm} {value}"
            );
        }
    }

    #[test]
    fn content_digest_reports_every_value_that_is_not_a_string() {
        // Every one is reported, not just the first, as everything else here does. The algorithm
        // and value are still checked when both are strings.
        let mut errors = Vec::new();
        let value = digest("null", "true", r#""sha1""#, &format!(r#""{SHA256}""#));
        assert_eq!(content_digest(&value, &at(), &mut errors), None);
        assert_eq!(
            found(&errors),
            [
                ("invalid-digest", "/x"),
                ("invalid-type", "/x/format"),
                ("invalid-type", "/x/policy"),
            ]
        );

        let mut errors = Vec::new();
        let value = digest(r#""f""#, r#""p""#, "null", "[]");
        assert_eq!(content_digest(&value, &at(), &mut errors), None);
        assert_eq!(
            found(&errors),
            [
                ("invalid-type", "/x/algorithm"),
                ("invalid-type", "/x/value")
            ]
        );
    }

    #[test]
    fn content_digest_reports_its_properties() {
        // Vector `entry-without-digest` is the digest missing as a whole, which is the entry's.
        let mut errors = Vec::new();
        let value = json(r#"{"format": "f", "policy": "p", "algorithm": "sha256", "sha": ""}"#);
        assert_eq!(content_digest(&value, &at(), &mut errors), None);
        assert_eq!(
            found(&errors),
            [
                ("unknown-property", "/x/sha"),
                ("missing-property", "/x/value"),
            ]
        );

        let mut errors = Vec::new();
        assert_eq!(content_digest(&json("[]"), &at(), &mut errors), None);
        assert_eq!(found(&errors), [("invalid-type", "/x")]);
    }

    #[test]
    fn selection_may_be_null() {
        let mut errors = Vec::new();
        assert_eq!(selection(&json("null"), &at(), &mut errors), Some(None));
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn selection_names_a_path_and_its_sha256() {
        let mut errors = Vec::new();
        let value = json(&format!(
            r#"{{"path": "providers/set.json", "sha256": "{SHA256}"}}"#
        ));
        assert_eq!(
            selection(&value, &at(), &mut errors),
            Some(Some(ProviderSetSelection {
                path: "providers/set.json".into(),
                sha256: SHA256.into(),
            }))
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn selection_reports_what_is_wrong() {
        // Vectors `provider-set-as-name`, `provider-set-without-sha256` and `provider-set-url`.
        for (text, expected) in [
            (r#""set-a""#.to_owned(), vec![("invalid-type", "/x")]),
            (
                r#"{"path": "set.json"}"#.to_owned(),
                vec![("missing-property", "/x/sha256")],
            ),
            (
                format!(r#"{{"url": "https://example.com/set.json", "sha256": "{SHA256}"}}"#),
                vec![
                    ("missing-property", "/x/path"),
                    ("unknown-property", "/x/url"),
                ],
            ),
            (
                r#"{"path": "/set.json", "sha256": "abc"}"#.to_owned(),
                vec![
                    ("absolute-path", "/x/path"),
                    ("invalid-digest", "/x/sha256"),
                ],
            ),
        ] {
            let mut errors = Vec::new();
            assert_eq!(selection(&json(&text), &at(), &mut errors), None, "{text}");
            assert_eq!(found(&errors), expected, "{text}");
        }
    }

    // ---- the sources file

    #[test]
    fn required_gives_a_property_or_reports_it_missing() {
        // For an object that goes on being checked after a missing property, such as a binding.
        let value = json(r#"{"a": "text"}"#);
        let JsonValue::Object(object) = &value else {
            panic!("the test value is an object");
        };
        let mut errors = Vec::new();
        assert_eq!(
            required(object, "a", &at(), &mut errors),
            Some(&JsonValue::String("text".into()))
        );
        assert!(errors.is_empty(), "{errors:?}");

        assert_eq!(required(object, "b", &at(), &mut errors), None);
        assert_eq!(found(&errors), [("missing-property", "/x/b")]);
    }
}
