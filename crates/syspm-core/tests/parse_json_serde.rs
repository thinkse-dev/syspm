//! A differential test of `parse_json` against `serde_json`, a second and independent JSON parser.
//!
//! `serde_json` follows RFC 8259 strictly: it refuses every syntax fault, lone surrogate, byte
//! order mark and invalid UTF-8 that `parse_json` refuses. It accepts what the shared formats add
//! on top of RFC 8259: numbers, repeated names (keeping the last), noncharacters, depth beyond 64
//! and any size. So on every input:
//!
//! 1. if `parse_json` accepts, `serde_json` accepts the same value;
//! 2. if `parse_json` refuses for a reason of RFC 8259, `serde_json` refuses too;
//! 3. if `parse_json` refuses for a rule of the shared formats, either outcome is allowed.
//!
//! The inputs are random documents written by `serde_json`, small mutations of them, and every
//! text in the fixtures. The generator is seeded, so every run sees the same inputs, and a
//! failure names the input that caused it.

mod common;

use common::{document_bytes, fixture};
use std::fs;
use syspm_core::{JsonLimits, JsonObject, JsonValue, ReadError, parse_json};

/// The seed of the generator. Any value works; changing it gives a different set of inputs.
const SEED: u64 = 0x5359_5350_4D00_0007;

/// How many random documents to write, and how many mutations to make of each.
const DOCUMENTS: usize = 2000;
const MUTATIONS: usize = 20;

/// The deepest nesting a random document has, well within `maxJsonDepth`.
const MAX_TREE_DEPTH: usize = 6;

/// Characters for random strings and names: ones JSON must escape, ones of more than one byte,
/// U+FEFF, and the characters next to the noncharacters.
const CHARACTERS: &[char] = &[
    'a',
    'Z',
    ' ',
    '"',
    '\\',
    '/',
    '\n',
    '\t',
    '\u{0}',
    '\u{1}',
    '\u{1F}',
    '\u{7F}',
    'é',
    '\u{FEFF}',
    '\u{FDCF}',
    '\u{FDF0}',
    '\u{FFFD}',
    '\u{1F600}',
    '\u{1FFFD}',
];

/// Noncharacters, which random strings contain only now and then.
const NONCHARACTERS: &[char] = &['\u{FDD0}', '\u{FDEF}', '\u{FFFE}', '\u{FFFF}', '\u{10FFFF}'];

/// Single bytes that a mutation inserts or writes over another: JSON's structural characters,
/// the start of an escape, the start of a literal or a number, a control character, a byte that
/// is never UTF-8, and the first byte of a two-byte character.
const BYTES: &[u8] = b"\"\\{}[],: tnux0d8-\x01\xFF\xC3";

/// Text that a mutation inserts. `~` stands for a backslash, so that the escapes stay readable
/// here: escapes good and bad, half a surrogate pair, a member, a number and a byte order mark.
const SNIPPETS: &[&str] = &[
    "~ud800",
    "~udc00",
    "~ud83d~ude00",
    "~uffff",
    "~u0041",
    "~x",
    "~",
    "\"",
    "\"a\": \"b\"",
    ", ",
    "1",
    "-",
    "\u{FEFF}",
    "[[",
    "]]",
    "{}",
    "null",
];

/// SplitMix64, a small and fast generator of 64-bit numbers. It is not for cryptography; it only
/// needs to be quick and to give the same numbers from the same seed.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number from 0 up to, but not including, `n`, which must not be 0.
    fn below(&mut self, n: usize) -> usize {
        let n = u64::try_from(n).unwrap();
        usize::try_from(self.next() % n).unwrap()
    }

    /// True about once in `n` calls.
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Whether `c` is a noncharacter, written again here so that the test does not rely on the
/// parser's own check.
fn is_noncharacter(c: char) -> bool {
    let c = u32::from(c);
    (0xFDD0..=0xFDEF).contains(&c) || (c & 0xFFFE) == 0xFFFE
}

fn random_string(random: &mut Random) -> String {
    (0..random.below(6))
        .map(|_| {
            if random.one_in(40) {
                *random.pick(NONCHARACTERS)
            } else {
                *random.pick(CHARACTERS)
            }
        })
        .collect()
}

/// A random document with no numbers. `serde_json` keeps one member for each name, so its
/// objects have no repeated names.
fn random_value(random: &mut Random, depth: usize) -> serde_json::Value {
    let kinds = if depth == MAX_TREE_DEPTH { 4 } else { 6 };
    match random.below(kinds) {
        0 => serde_json::Value::Null,
        1 => serde_json::Value::Bool(true),
        2 => serde_json::Value::Bool(false),
        3 => serde_json::Value::String(random_string(random)),
        4 => serde_json::Value::Array(
            (0..random.below(4))
                .map(|_| random_value(random, depth + 1))
                .collect(),
        ),
        _ => serde_json::Value::Object(
            (0..random.below(4))
                .map(|_| (random_string(random), random_value(random, depth + 1)))
                .collect(),
        ),
    }
}

/// Whether any string or name in `value` has a noncharacter in it.
fn has_noncharacter(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => text.chars().any(is_noncharacter),
        serde_json::Value::Array(items) => items.iter().any(has_noncharacter),
        serde_json::Value::Object(members) => members
            .iter()
            .any(|(name, value)| name.chars().any(is_noncharacter) || has_noncharacter(value)),
        _ => false,
    }
}

/// `serde_json` writes characters of more than one byte as they are. Write about half of them as
/// `\u` escapes instead, in UTF-16 and in either letter case, so that escapes and surrogate pairs
/// are read too. The text must be JSON as `serde_json` writes it.
fn escape_some(text: &str, random: &mut Random) -> String {
    let mut escaped = String::new();
    let mut in_string = false;
    let mut after_backslash = false;
    for c in text.chars() {
        if in_string && !after_backslash && !c.is_ascii() && random.one_in(2) {
            let mut units = [0; 2];
            for unit in c.encode_utf16(&mut units) {
                escaped.push('\\');
                escaped.push('u');
                if random.one_in(2) {
                    escaped.push_str(&format!("{unit:04x}"));
                } else {
                    escaped.push_str(&format!("{unit:04X}"));
                }
            }
            continue;
        }
        escaped.push(c);
        if after_backslash {
            after_backslash = false;
        } else if in_string && c == '\\' {
            after_backslash = true;
        } else if c == '"' {
            in_string = !in_string;
        }
    }
    escaped
}

/// Change `text` in one to three places: delete a byte, write over one, or insert a byte or a
/// snippet.
fn mutate(text: &[u8], random: &mut Random) -> Vec<u8> {
    let mut bytes = text.to_vec();
    for _ in 0..1 + random.below(3) {
        let at = random.below(bytes.len() + 1);
        match random.below(4) {
            0 if at < bytes.len() => {
                bytes.remove(at);
            }
            1 if at < bytes.len() => bytes[at] = *random.pick(BYTES),
            2 => {
                let snippet = random.pick(SNIPPETS).replace('~', "\\");
                bytes.splice(at..at, snippet.into_bytes());
            }
            _ => bytes.insert(at, *random.pick(BYTES)),
        }
    }
    bytes
}

/// `serde_json`'s value as a [`JsonValue`], or `None` if it has a number, which `parse_json` never
/// accepts.
fn from_serde(value: &serde_json::Value) -> Option<JsonValue> {
    Some(match value {
        serde_json::Value::Null => JsonValue::Null,
        serde_json::Value::Bool(b) => JsonValue::Bool(*b),
        serde_json::Value::Number(_) => return None,
        serde_json::Value::String(text) => JsonValue::String(text.clone()),
        serde_json::Value::Array(items) => {
            JsonValue::Array(items.iter().map(from_serde).collect::<Option<_>>()?)
        }
        serde_json::Value::Object(members) => JsonValue::Object(
            members
                .iter()
                .map(|(name, value)| Some((name.clone(), from_serde(value)?)))
                .collect::<Option<JsonObject>>()?,
        ),
    })
}

/// How the two parsers' results compared, over a run.
#[derive(Default)]
struct Tally {
    both_accepted: usize,
    both_refused: usize,
    only_serde_accepted: usize,
}

/// Parses `bytes` with both parsers and checks the three rules of this file. `case` names the input
/// in a failure.
fn compare(bytes: &[u8], case: &str, tally: &mut Tally) {
    let ours = parse_json(bytes, JsonLimits::default());
    let theirs = serde_json::from_slice::<serde_json::Value>(bytes);
    let text = String::from_utf8_lossy(bytes);
    match (ours, theirs) {
        (Ok(value), Ok(other)) => {
            assert_eq!(Some(value), from_serde(&other), "{case}: {text:?}");
            tally.both_accepted += 1;
        }
        (Ok(value), Err(error)) => {
            panic!("{case}: parse_json read {value:?}, serde_json refused ({error}): {text:?}")
        }
        (
            Err(
                error @ (ReadError::InvalidJson
                | ReadError::LoneSurrogate
                | ReadError::InvalidUtf8
                | ReadError::ByteOrderMark),
            ),
            Ok(other),
        ) => panic!("{case}: parse_json refused ({error}), serde_json read {other:?}: {text:?}"),
        (Err(_), Ok(_)) => tally.only_serde_accepted += 1,
        (Err(_), Err(_)) => tally.both_refused += 1,
    }
}

#[test]
fn agrees_with_serde_json_on_random_documents_and_mutations() {
    let mut random = Random(SEED);
    let mut tally = Tally::default();
    for document in 0..DOCUMENTS {
        let tree = random_value(&mut random, 0);
        let written = if random.one_in(2) {
            serde_json::to_string(&tree)
        } else {
            serde_json::to_string_pretty(&tree)
        }
        .unwrap();
        let text = escape_some(&written, &mut random);

        // A document that serde_json wrote is read as the same value, unless it has a
        // noncharacter, which the shared formats refuse.
        let expected = if has_noncharacter(&tree) {
            Err(ReadError::Noncharacter)
        } else {
            Ok(from_serde(&tree).unwrap())
        };
        assert_eq!(
            parse_json(text.as_bytes(), JsonLimits::default()),
            expected,
            "document {document}: {text:?}"
        );

        for mutation in 0..MUTATIONS {
            let bytes = mutate(text.as_bytes(), &mut random);
            compare(
                &bytes,
                &format!("document {document}, mutation {mutation}"),
                &mut tally,
            );
        }
    }
    // Each kind of outcome happens, so none of the rules is checked only in theory.
    assert!(tally.both_accepted > 0, "no mutation was accepted by both");
    assert!(tally.both_refused > 0, "no mutation was refused by both");
    assert!(
        tally.only_serde_accepted > 0,
        "no mutation was refused only by parse_json"
    );
}

#[test]
fn agrees_with_serde_json_on_the_fixtures() {
    let mut tally = Tally::default();

    let text = fs::read_to_string(fixture("shared-formats/cases.json")).unwrap();
    let cases: serde_json::Value = serde_json::from_str(&text).unwrap();
    for case in cases["documents"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        compare(&document_bytes(&case["bytes"]), name, &mut tally);
    }

    let text = fs::read_to_string(fixture("safety/cases.json")).unwrap();
    let cases: serde_json::Value = serde_json::from_str(&text).unwrap();
    for case in cases["json"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        compare(case["text"].as_str().unwrap().as_bytes(), name, &mut tally);
    }
}
