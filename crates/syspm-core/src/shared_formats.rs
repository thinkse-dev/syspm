//! Reads the shared resolution files (`.project-sources.json`, `.project-lock.json` and
//! provider-set descriptions, see docs/specs/shared-formats.md), and checks the values in them.
//!
//! These files follow stricter rules than `.project.json` and `.meta.json`. They are I-JSON
//! (RFC 7493) with no numbers, held to the JSON limits in docs/specs/safety.md section 6. Reading
//! stops at the first error, checking in the order shared-formats.md section 8 gives. The value
//! checks (`check_path`, `check_url`, `check_commit`, `check_sha256`) apply section 6, and each
//! reports a single code for a bad value.
//!
//! The bounded read and the depth scan here are shared with the `.project.json` and `.meta.json`
//! readers, which apply the same limits but not the stricter rules.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// The provisional default for `maxJsonBytes` (docs/specs/safety.md section 6): 16 MiB.
const DEFAULT_MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

/// The provisional default for `maxJsonDepth` (docs/specs/safety.md section 6).
const DEFAULT_MAX_JSON_DEPTH: usize = 64;

/// The UTF-8 encoding of U+FEFF. These formats don't allow it at the start of a document.
const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";

/// Why a document could not be read (docs/specs/shared-formats.md sections 3, 4 and 8).
///
/// A reading error is about the document as a whole, so it has no location. It is also the root
/// cause: an error for a file wraps it as its source and adds the path. The message is the
/// error's [code](ReadError::code). The variants are in the order reading checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.code())]
pub enum ReadError {
    /// The text is longer than `maxJsonBytes`. This is checked before anything else.
    MaxJsonBytes,
    /// The text starts with a UTF-8 byte order mark.
    ByteOrderMark,
    /// The text is not valid UTF-8.
    InvalidUtf8,
    /// The text is not JSON (RFC 8259).
    InvalidJson,
    /// An object has the same property name twice, compared after unescaping.
    DuplicateName,
    /// The text contains a JSON number, which none of these formats allows.
    NumberNotAllowed,
    /// A string or name contains a surrogate escape that is not part of a pair.
    LoneSurrogate,
    /// A string or name contains a Unicode noncharacter, such as U+FFFF.
    Noncharacter,
    /// Objects and arrays are nested more than `maxJsonDepth` levels deep.
    MaxJsonDepth,
    /// The text is JSON, but not an object.
    NotAnObject,
    /// The object has no `format` property, or its value is not a string.
    MissingFormat,
    /// The `format` names a format the reader does not know.
    UnsupportedFormat,
}

impl ReadError {
    /// Returns the error's code, as docs/specs/shared-formats.md section 8 and the test vectors
    /// spell it, such as `duplicate-name`.
    pub fn code(self) -> &'static str {
        match self {
            ReadError::MaxJsonBytes => "resource-limit:maxJsonBytes",
            ReadError::ByteOrderMark => "byte-order-mark",
            ReadError::InvalidUtf8 => "invalid-utf8",
            ReadError::InvalidJson => "invalid-json",
            ReadError::DuplicateName => "duplicate-name",
            ReadError::NumberNotAllowed => "number-not-allowed",
            ReadError::LoneSurrogate => "lone-surrogate",
            ReadError::Noncharacter => "noncharacter",
            ReadError::MaxJsonDepth => "resource-limit:maxJsonDepth",
            ReadError::NotAnObject => "not-an-object",
            ReadError::MissingFormat => "missing-format",
            ReadError::UnsupportedFormat => "unsupported-format",
        }
    }
}

/// Why a value in a shared-format document is not valid (docs/specs/shared-formats.md section 6).
///
/// A value with several faults has one code: the first of its row's codes, in the order the
/// table lists them. The variants follow the table: paths, digests, commits, then URLs. The
/// message is the error's [code](ValueError::code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.code())]
pub enum ValueError {
    /// A path is the empty string. The workspace directory is written `.`.
    EmptyPath,
    /// A path begins with `/` or with a drive letter such as `C:`.
    AbsolutePath,
    /// A segment of a path is empty, `.` or `..`.
    InvalidSegment,
    /// A path contains a backslash, which is not a separator in these formats.
    Backslash,
    /// A path contains a control character (general category Cc).
    ControlCharacter,
    /// A path contains a code point unassigned in Unicode 18.0.0 (general category Cn), which
    /// includes the noncharacters.
    UnassignedCodePoint,
    /// A path is not in Unicode NFC. Shared paths are not normalized on reading.
    NotNfc,
    /// A digest is not in its required form, such as 64 lowercase hexadecimal digits for the
    /// SHA-256 of a file.
    InvalidDigest,
    /// A Git commit is not a full object id in lowercase: 40 or 64 hexadecimal digits.
    InvalidCommit,
    /// A URL or scp-like location contains user information: a login, password or token, even an
    /// empty one.
    CredentialsInUrl,
    /// A URL has the `file` scheme, in any letter case, which names a path on one machine.
    LocalUrl,
}

impl ValueError {
    /// Returns the error's code, as docs/specs/shared-formats.md section 6 and the test vectors
    /// spell it, such as `invalid-commit`.
    pub fn code(self) -> &'static str {
        match self {
            ValueError::EmptyPath => "empty-path",
            ValueError::AbsolutePath => "absolute-path",
            ValueError::InvalidSegment => "invalid-segment",
            ValueError::Backslash => "backslash",
            ValueError::ControlCharacter => "control-character",
            ValueError::UnassignedCodePoint => "unassigned-code-point",
            ValueError::NotNfc => "not-nfc",
            ValueError::InvalidDigest => "invalid-digest",
            ValueError::InvalidCommit => "invalid-commit",
            ValueError::CredentialsInUrl => "credentials-in-url",
            ValueError::LocalUrl => "local-url",
        }
    }
}

/// A JSON value read from a shared resolution file.
///
/// There is no number variant. None of these formats allows JSON numbers
/// (docs/specs/shared-formats.md section 3), and reading refuses them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonValue {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A string, after unescaping.
    String(String),
    /// An array, in document order.
    Array(Vec<JsonValue>),
    /// An object; see [`JsonObject`].
    Object(JsonObject),
}

impl JsonValue {
    /// Returns the text of a string, or `None` for a value of another type.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(text) => Some(text),
            _ => None,
        }
    }
}

/// Writes `value` in the fixed text of shared-formats.md section 7.
///
/// Object keys sort by UTF-16 code units, each level indents by 2 spaces, and the text ends with
/// one LF. Arrays keep their order, because array order belongs to each format.
pub fn write_json(value: &JsonValue) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out.push('\n');
    out
}

/// Appends `value` to `out`, nested `depth` levels deep. Its first line isn't indented, because
/// the caller has already written the indentation or the key before it.
fn write_value(out: &mut String, value: &JsonValue, depth: usize) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::String(text) => write_string(out, text),
        JsonValue::Array(items) if items.is_empty() => out.push_str("[]"),
        JsonValue::Array(items) => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                write_indent(out, depth + 1);
                write_value(out, item, depth + 1);
            }
            out.push('\n');
            write_indent(out, depth);
            out.push(']');
        }
        JsonValue::Object(members) if members.is_empty() => out.push_str("{}"),
        JsonValue::Object(members) => {
            // `JsonObject` iterates in UTF-8 byte order, which differs from UTF-16 code unit
            // order for characters above U+FFFF.
            let mut sorted: Vec<_> = members.iter().collect();
            sorted.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push_str("{\n");
            for (i, (key, member)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                write_indent(out, depth + 1);
                write_string(out, key);
                out.push_str(": ");
                write_value(out, member, depth + 1);
            }
            out.push('\n');
            write_indent(out, depth);
            out.push('}');
        }
    }
}

/// Appends the indentation for `depth` levels to `out`.
fn write_indent(out: &mut String, depth: usize) {
    out.extend(std::iter::repeat_n(' ', 2 * depth));
}

/// Appends `text` to `out` as a JSON string. Only `"`, `\` and characters below U+0020 are
/// escaped, with the short form where there is one and lowercase `\u00hh` otherwise (RFC 8785
/// section 3.2.2.2).
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            // Writing to a `String` can't fail.
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The members of a JSON object, by name.
///
/// Names are unique, since reading refuses a repeated name, and iterate in the order of their
/// UTF-8 bytes, whatever their order in the file.
pub type JsonObject = BTreeMap<String, JsonValue>;

/// The JSON limits of docs/specs/safety.md section 6. Exceeding one is a [`ReadError`].
///
/// [`Default`] gives the provisional defaults. Only user or machine configuration may change them.
#[derive(Debug, Clone, Copy)]
pub struct JsonLimits {
    /// `maxJsonBytes`: the most bytes a text may have.
    pub max_bytes: usize,
    /// `maxJsonDepth`: the most levels of nested objects and arrays.
    pub max_depth: usize,
}

impl Default for JsonLimits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_JSON_BYTES,
            max_depth: DEFAULT_MAX_JSON_DEPTH,
        }
    }
}

/// Reads up to `maxJsonBytes + 1` bytes of the JSON file at `path`: a shared-format file, or a
/// `.project.json` or `.meta.json`. That's enough for the reader to report a file that is too big
/// without reading it in full. See [`read_bounded`].
pub(crate) fn read_json_file(path: &Path, limits: JsonLimits) -> io::Result<Vec<u8>> {
    let limit = u64::try_from(limits.max_bytes).map_or(u64::MAX, |n| n.saturating_add(1));
    read_bounded(path, limit)
}

/// Reads up to `limit` bytes of the regular file at `path`.
///
/// Anything that isn't a regular file is an [`io::ErrorKind::InvalidInput`] error: a symbolic
/// link, even one to a regular file, a named pipe, a directory or a device. The type is checked
/// before the file is opened, so a pipe is never opened. The check and the read are separate
/// steps, so this guards against what a workspace contains, not against another process that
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

/// Parses a JSON text with the reading rules of the shared resolution formats.
///
/// The checks run in the order of docs/specs/shared-formats.md section 8, and the first error is
/// returned. They check the size, then for a byte order mark, then UTF-8 over the whole text, and
/// then the JSON text itself. This doesn't check that the value is an object or has a `format`.
pub fn parse_json(bytes: &[u8], limits: JsonLimits) -> Result<JsonValue, ReadError> {
    if bytes.len() > limits.max_bytes {
        return Err(ReadError::MaxJsonBytes);
    }
    if bytes.starts_with(BYTE_ORDER_MARK) {
        return Err(ReadError::ByteOrderMark);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ReadError::InvalidUtf8)?;

    let mut parser = Parser {
        text,
        pos: 0,
        depth: 0,
        max_depth: limits.max_depth,
    };
    parser.skip_whitespace();
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.pos != text.len() {
        return Err(ReadError::InvalidJson);
    }
    Ok(value)
}

/// Reads a shared-format document. It parses the text, then checks that it is an object whose
/// `format` is one of `known` (docs/specs/shared-formats.md sections 4 and 8).
///
/// Reading errors from [`parse_json`] come first. On a text that parsed, the checks are
/// `not-an-object`, then `missing-format` for a missing or non-string `format`, then
/// `unsupported-format` for a string not in `known`. A caller passes the formats it can read, so a
/// reader of one format reports another shared format as unsupported. The object is returned
/// whole, `format` included, for the format's own schema checks.
pub fn read_document(
    bytes: &[u8],
    known: &[&str],
    limits: JsonLimits,
) -> Result<JsonObject, ReadError> {
    let value = parse_json(bytes, limits)?;
    let JsonValue::Object(object) = value else {
        return Err(ReadError::NotAnObject);
    };
    // A `format` that isn't a string is missing rather than unsupported (section 4), because only
    // a string can name a format.
    match object.get("format") {
        Some(JsonValue::String(format)) if known.contains(&format.as_str()) => Ok(object),
        Some(JsonValue::String(_)) => Err(ReadError::UnsupportedFormat),
        _ => Err(ReadError::MissingFormat),
    }
}

/// Checks that objects and arrays in `bytes` nest at most `max_depth` levels, without parsing
/// (docs/specs/safety.md section 6). Brackets inside strings don't count.
pub(crate) fn check_json_depth(bytes: &[u8], max_depth: usize) -> Result<(), ReadError> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in bytes {
        if in_string {
            if escaped {
                escaped = false
            } else if byte == b'\\' {
                escaped = true
            } else if byte == b'"' {
                in_string = false
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > max_depth {
                        return Err(ReadError::MaxJsonDepth);
                    }
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Checks a shared path (docs/specs/shared-formats.md section 6, with the segment rules of
/// included-tree.md section 3). It must be relative to the workspace directory and separated by
/// `/`. It can't have an empty, `.` or `..` segment, a backslash, a control character or an
/// unassigned code point, and it must already be in NFC. `.` alone is the workspace directory.
///
/// A path with several faults gets the first code in the order of section 6's row, wherever the
/// faults are in the text. So a backslash before a `..` segment is `invalid-segment`.
pub fn check_path(path: &str) -> Result<(), ValueError> {
    // Each check covers the whole path before the next one runs, so the row's order decides which
    // code a path with several faults gets.
    if path.is_empty() {
        return Err(ValueError::EmptyPath);
    }
    // `.` alone is valid, and must be accepted before the segment check refuses it.
    if path == "." {
        return Ok(());
    }
    if matches!(path.as_bytes(), [b'/', ..] | [b'A'..=b'Z' | b'a'..=b'z', b':', ..]) {
        return Err(ValueError::AbsolutePath);
    }
    check_path_syntax(path)?;
    if !unicode_normalization::is_nfc(path) {
        return Err(ValueError::NotNfc);
    }
    Ok(())
}

/// Checks rules P2 to P5 of docs/specs/included-tree.md section 3, in that order. A segment can't
/// be empty, `.` or `..`, and the path can't contain a backslash, a control character or an
/// unassigned code point.
///
/// Shared paths and the member paths of an included tree both use these rules, and get the same
/// codes from them.
pub(crate) fn check_path_syntax(path: &str) -> Result<(), ValueError> {
    if path
        .split('/')
        .any(|segment| matches!(segment, "" | "." | ".."))
    {
        return Err(ValueError::InvalidSegment);
    }
    if path.contains('\\') {
        return Err(ValueError::Backslash);
    }
    // Cc is the same in every Unicode version, so the standard library's check is enough.
    if path.chars().any(char::is_control) {
        return Err(ValueError::ControlCharacter);
    }
    if path
        .chars()
        .any(|c| c.general_category() == GeneralCategory::Unassigned)
    {
        return Err(ValueError::UnassignedCodePoint);
    }
    Ok(())
}

/// Checks a Git commit (docs/specs/shared-formats.md section 6). It must be the full object id in
/// lowercase, 40 hexadecimal digits for SHA-1 or 64 for SHA-256.
///
/// Abbreviated ids and upper case are refused, so a commit has one spelling and two files that
/// name the same commit hold the same text.
pub fn check_commit(commit: &str) -> Result<(), ValueError> {
    if matches!(commit.len(), 40 | 64) && is_lowercase_hex(commit) {
        Ok(())
    } else {
        Err(ValueError::InvalidCommit)
    }
}

/// Checks the SHA-256 of a file (docs/specs/shared-formats.md section 6). It must be 64 lowercase
/// hexadecimal digits, with no prefix.
pub fn check_sha256(digest: &str) -> Result<(), ValueError> {
    if digest.len() == 64 && is_lowercase_hex(digest) {
        Ok(())
    } else {
        Err(ValueError::InvalidDigest)
    }
}

/// Checks a repository or archive URL (docs/specs/shared-formats.md section 6). It must contain
/// no user information, and it must not be a `file` URL.
///
/// Two forms are understood, each with or without a scheme before it. Text after `//` is an
/// authority, as in `ssh://user@host/path` or `//user@host/path`. It has user information if it
/// contains `@` before the first `/`, `?` or `#`. Text without `//` is read as Git's scp-like
/// form, as in `user@host:path` or `ssh:user@host:path`. That names a user if an `@` comes before
/// the first `:`, with no `/` before it. `credentials-in-url` is reported before `local-url`.
///
/// This only checks the text. Which schemes are allowed is decided when content is acquired
/// (docs/specs/safety.md section 7), so apart from `file`, no scheme is looked at here.
pub fn check_url(url: &str) -> Result<(), ValueError> {
    let scheme = url_scheme(url);
    let rest = scheme.map_or(url, |(_, rest)| rest);
    let has_login = match rest.strip_prefix("//") {
        // An authority, after `scheme://` or a leading `//`. It runs to the first `/`, `?` or `#`,
        // and any `@` in it is user information, even with nothing before it.
        Some(after) => {
            let authority = after
                .find(['/', '?', '#'])
                .map_or(after, |end| &after[..end]);
            authority.contains('@')
        }
        // No `//`, so this is the scp-like form, with or without a scheme before it. Look for an
        // `@` before the first `:`, with no `/` before it.
        None => rest
            .split_once(':')
            .is_some_and(|(head, _)| head.contains('@') && !head.contains('/')),
    };
    if has_login {
        return Err(ValueError::CredentialsInUrl);
    }
    if scheme.is_some_and(|(name, _)| name.eq_ignore_ascii_case("file")) {
        return Err(ValueError::LocalUrl);
    }
    Ok(())
}

/// Returns the scheme of `url` and the text after its `:`, if it has a scheme. A scheme is a
/// letter, then letters, digits, `+`, `-` or `.`, before the first `:` (RFC 3986 section 3.1).
pub(crate) fn url_scheme(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once(':')?;
    let mut bytes = scheme.bytes();
    let first = bytes.next()?;
    let valid = first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    valid.then_some((scheme, rest))
}

/// Returns whether `text` is only the digits 0-9 and a-f.
fn is_lowercase_hex(text: &str) -> bool {
    text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns whether `c` is one of Unicode's 66 noncharacters. They are U+FDD0 to U+FDEF, and the
/// last two code points of each plane (those ending in FFFE or FFFF).
fn is_noncharacter(c: char) -> bool {
    let c = u32::from(c);
    (0xFDD0..=0xFDEF).contains(&c) || (c & 0xFFFE) == 0xFFFE
}

/// Returns the character that a one-letter escape such as `\n` stands for (RFC 8259 section 7).
fn simple_escape(byte: u8) -> Option<char> {
    match byte {
        b'"' => Some('"'),
        b'\\' => Some('\\'),
        b'/' => Some('/'),
        b'b' => Some('\u{8}'),
        b'f' => Some('\u{C}'),
        b'n' => Some('\n'),
        b'r' => Some('\r'),
        b't' => Some('\t'),
        _ => None,
    }
}

/// Reads one JSON text from the start, keeping its place in the input.
///
/// Every structural character in JSON is ASCII, so the parser compares single bytes, and decodes
/// a character of more than one byte only inside a string, to check it. A slice between two
/// ASCII characters always falls between UTF-8 characters, so `&text[a..b]` never panics. Since
/// the parser only moves forward, the first fault it meets is also the first in the text, which is
/// the one docs/specs/shared-formats.md section 8 asks for.
struct Parser<'a> {
    /// The whole text, which has already been checked to be valid UTF-8.
    text: &'a str,
    /// The index of the next byte to read. It never passes the end of `text`, and is always at
    /// the start of a character.
    pos: usize,
    /// How many objects and arrays enclose `pos`.
    depth: usize,
    /// `maxJsonDepth`: the most that `depth` may be.
    max_depth: usize,
}

impl Parser<'_> {
    /// Returns the byte at `pos`, or `None` at the end of the text.
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    /// Moves past `byte`, which must be the next byte.
    fn expect(&mut self, byte: u8) -> Result<(), ReadError> {
        if self.peek() != Some(byte) {
            return Err(ReadError::InvalidJson);
        }
        self.pos += 1;
        Ok(())
    }

    /// Moves past any JSON whitespace: space, tab, LF and CR.
    fn skip_whitespace(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    /// Returns the four hex digits at `at` as a number, or `None` if there aren't four there. This
    /// doesn't move `pos`, so it can also look ahead.
    fn hex4(&self, at: usize) -> Option<u32> {
        let digits = self.text.get(at..at.checked_add(4)?)?;
        // `from_str_radix` alone would also accept a sign, as in `+123`.
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok()
    }

    /// Moves past the opening bracket at `pos`, entering a new level.
    ///
    /// The depth is checked here, before anything inside the bracket is read, so excess depth is
    /// a fault at the bracket that opens the level over the limit.
    fn open(&mut self) -> Result<(), ReadError> {
        self.depth += 1;
        if self.depth > self.max_depth {
            return Err(ReadError::MaxJsonDepth);
        }
        self.pos += 1;
        Ok(())
    }

    /// Moves past the closing bracket at `pos`, leaving the level that [`open`](Self::open)
    /// entered.
    fn close(&mut self) {
        self.depth -= 1;
        self.pos += 1;
    }

    /// Reads the value that starts at `pos`, and moves past it.
    fn parse_value(&mut self) -> Result<JsonValue, ReadError> {
        match self.peek() {
            Some(b't') => self.literal(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.literal(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.literal(b"null", JsonValue::Null),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b'[') => self.parse_array().map(JsonValue::Array),
            Some(b'{') => self.parse_object().map(JsonValue::Object),
            // A number is refused at its first character, whether or not it is a valid number.
            Some(b'-' | b'0'..=b'9') => Err(ReadError::NumberNotAllowed),
            _ => Err(ReadError::InvalidJson),
        }
    }

    /// Reads `word` at `pos`, which must spell it out completely, and moves past it.
    ///
    /// The caller checks what follows the word, so `truex` fails as text after the value.
    fn literal(&mut self, word: &[u8], value: JsonValue) -> Result<JsonValue, ReadError> {
        if !self
            .text
            .as_bytes()
            .get(self.pos..)
            .is_some_and(|rest| rest.starts_with(word))
        {
            return Err(ReadError::InvalidJson);
        }
        self.pos += word.len();
        Ok(value)
    }

    /// Reads the string that starts at `pos`, at its opening quote, and moves past its closing
    /// quote. Values and names are both read here.
    ///
    /// Raw text is copied a run at a time, from `start` to the next escape or the closing quote.
    /// Each character is checked as it is read, so a fault is found where it is in the text.
    fn parse_string(&mut self) -> Result<String, ReadError> {
        self.expect(b'"')?;
        let mut start = self.pos;
        let mut value = String::new();
        loop {
            match self.peek() {
                Some(b'"') => {
                    value.push_str(&self.text[start..self.pos]);
                    self.pos += 1;
                    return Ok(value);
                }
                // An escape. Keep the text so far, add the escaped character, and start a new run.
                Some(b'\\') => {
                    value.push_str(&self.text[start..self.pos]);
                    value.push(self.parse_escape()?);
                    start = self.pos;
                }
                // A character of more than one byte, decoded to refuse a noncharacter. `pos` is
                // at its first byte, so the slice is safe, and `next` always finds it.
                Some(0x80..) => {
                    let c = self.text[self.pos..]
                        .chars()
                        .next()
                        .ok_or(ReadError::InvalidJson)?;
                    if is_noncharacter(c) {
                        return Err(ReadError::Noncharacter);
                    }
                    self.pos += c.len_utf8();
                }
                // A control character must be escaped (RFC 8259 section 7).
                Some(0x00..=0x1F) => return Err(ReadError::InvalidJson),
                Some(_) => self.pos += 1,
                // The text ends inside the string.
                None => return Err(ReadError::InvalidJson),
            }
        }
    }

    /// Reads the escape at `pos`, at its `\`, and moves past it.
    fn parse_escape(&mut self) -> Result<char, ReadError> {
        self.expect(b'\\')?;
        match self.peek() {
            Some(b'u') => {
                self.pos += 1;
                self.parse_unicode_escape()
            }
            Some(byte) => {
                let c = simple_escape(byte).ok_or(ReadError::InvalidJson)?;
                self.pos += 1;
                Ok(c)
            }
            None => Err(ReadError::InvalidJson),
        }
    }

    /// Reads the four hex digits of a `\u` escape, with `pos` just after the `u`, and the second
    /// escape of a surrogate pair. Moves past them.
    ///
    /// A lone surrogate is a fault at its own escape, so a high surrogate followed by anything but
    /// a low one, even a malformed escape, is `lone-surrogate`.
    fn parse_unicode_escape(&mut self) -> Result<char, ReadError> {
        let unit = self.hex4(self.pos).ok_or(ReadError::InvalidJson)?;
        self.pos += 4;
        let code = match unit {
            // A high surrogate must be followed at once by `\u` and a low surrogate.
            0xD800..=0xDBFF => {
                let low = if self.text[self.pos..].starts_with("\\u") {
                    self.hex4(self.pos + 2)
                } else {
                    None
                };
                match low {
                    Some(low @ 0xDC00..=0xDFFF) => {
                        self.pos += 6;
                        0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00)
                    }
                    _ => return Err(ReadError::LoneSurrogate),
                }
            }
            0xDC00..=0xDFFF => return Err(ReadError::LoneSurrogate),
            _ => unit,
        };
        // Surrogates are handled above, so `from_u32` always gives a character.
        let c = char::from_u32(code).ok_or(ReadError::InvalidJson)?;
        if is_noncharacter(c) {
            return Err(ReadError::Noncharacter);
        }
        Ok(c)
    }

    /// Reads the array that starts at `pos`, at its `[`, and moves past its `]`.
    ///
    /// A trailing comma needs no check of its own. After a comma the next item must be a value,
    /// and `]` isn't one.
    fn parse_array(&mut self) -> Result<Vec<JsonValue>, ReadError> {
        let mut items = Vec::new();
        self.open()?;
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.close();
            return Ok(items);
        }
        loop {
            self.skip_whitespace();
            items.push(self.parse_value()?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.close();
                    return Ok(items);
                }
                _ => return Err(ReadError::InvalidJson),
            }
        }
    }

    /// Reads the object that starts at `pos`, at its `{`, and moves past its `}`.
    ///
    /// A name is read with [`parse_string`](Self::parse_string), so a name that isn't a string,
    /// even a number, is `invalid-json`.
    fn parse_object(&mut self) -> Result<JsonObject, ReadError> {
        let mut object = JsonObject::new();
        self.open()?;
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.close();
            return Ok(object);
        }
        loop {
            self.skip_whitespace();
            let name = self.parse_string()?;
            // Checked before the `:` and the value, so the fault is at the name
            // (docs/specs/shared-formats.md section 8).
            if object.contains_key(&name) {
                return Err(ReadError::DuplicateName);
            }
            self.skip_whitespace();
            self.expect(b':')?;
            self.skip_whitespace();
            let value = self.parse_value()?;
            object.insert(name, value);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.close();
                    return Ok(object);
                }
                _ => return Err(ReadError::InvalidJson),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn read_errors_display_their_codes() {
        assert_eq!(ReadError::ByteOrderMark.to_string(), "byte-order-mark");
        assert_eq!(ReadError::DuplicateName.to_string(), "duplicate-name");
        assert_eq!(
            ReadError::MaxJsonDepth.to_string(),
            "resource-limit:maxJsonDepth"
        );
    }

    #[test]
    fn read_error_codes_are_unique() {
        let errors = [
            ReadError::MaxJsonBytes,
            ReadError::ByteOrderMark,
            ReadError::InvalidUtf8,
            ReadError::InvalidJson,
            ReadError::DuplicateName,
            ReadError::NumberNotAllowed,
            ReadError::LoneSurrogate,
            ReadError::Noncharacter,
            ReadError::MaxJsonDepth,
            ReadError::NotAnObject,
            ReadError::MissingFormat,
            ReadError::UnsupportedFormat,
        ];
        let codes: BTreeSet<&str> = errors.iter().map(|error| error.code()).collect();
        assert_eq!(codes.len(), errors.len());
    }

    #[test]
    fn read_errors_are_the_root_cause() {
        // Calling `source` also requires `ReadError` to implement `std::error::Error`, which an
        // error for a file needs in order to wrap it.
        assert!(std::error::Error::source(&ReadError::InvalidJson).is_none());
    }

    #[test]
    fn value_errors_display_their_codes() {
        // Every variant, with the code that docs/specs/shared-formats.md section 6 gives it.
        for (error, code) in [
            (ValueError::EmptyPath, "empty-path"),
            (ValueError::AbsolutePath, "absolute-path"),
            (ValueError::InvalidSegment, "invalid-segment"),
            (ValueError::Backslash, "backslash"),
            (ValueError::ControlCharacter, "control-character"),
            (ValueError::UnassignedCodePoint, "unassigned-code-point"),
            (ValueError::NotNfc, "not-nfc"),
            (ValueError::InvalidDigest, "invalid-digest"),
            (ValueError::InvalidCommit, "invalid-commit"),
            (ValueError::CredentialsInUrl, "credentials-in-url"),
            (ValueError::LocalUrl, "local-url"),
        ] {
            assert_eq!(error.code(), code);
            assert_eq!(error.to_string(), code);
            assert!(std::error::Error::source(&error).is_none());
        }
    }

    #[test]
    fn unicode_crates_agree_on_the_documented_version() {
        // NFC and unassigned code points must come from one Unicode version, or a character new
        // in one crate's version could pass one check against tables that do not know it. The
        // version is documented in docs/architecture.md, as docs/specs/included-tree.md
        // section 3 requires.
        let (major, minor, update) = unicode_normalization::UNICODE_VERSION;
        let normalization = (u64::from(major), u64::from(minor), u64::from(update));
        assert_eq!(
            normalization,
            unicode_properties::UNICODE_VERSION,
            "unicode-normalization and unicode-properties disagree"
        );
        assert_eq!(
            normalization,
            (18, 0, 0),
            "update the Unicode version in docs/architecture.md"
        );
    }

    #[test]
    fn there_are_66_noncharacters() {
        // Unicode has 66 noncharacters: 32 in U+FDD0 to U+FDEF, and 2 at the end of each of the
        // 17 planes. Counting them all catches an off-by-one at either end of either range.
        // Iterating over `char`s skips the surrogates, which are not `char`s.
        let count = (char::MIN..=char::MAX)
            .filter(|&c| is_noncharacter(c))
            .count();
        assert_eq!(count, 66);
    }
}
