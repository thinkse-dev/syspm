# Shared resolution files

This specification fixes the files that hold shared resolution data, where they live, and the rules every such format follows. The formats themselves are specified in:

- [sources.md](sources.md): the sources file `project-sources-v1` and the provider-set description `provider-set-v1`;
- [lock.md](lock.md): the lock `project-lock-v1`;
- [freshness.md](freshness.md): when a lock is fresh, and verifying captured packages.

These formats are tool-neutral, as [package-identity.md](package-identity.md) section 1 requires: documented, versioned, readable with general-purpose tools, and not tied to syspm by name or content.

## 1. Files

| File                     | Holds                                                                                  | Written by                   |
| ------------------------ | -------------------------------------------------------------------------------------- | ---------------------------- |
| `.project-sources.json`  | The workspace's roots, source bindings, constraint overrides and selected provider set | People, or a tool on request |
| `.project-lock.json`     | The resolution: roots, recorded inputs, packages with their origins and digests        | A tool                       |
| Provider-set description | Which IRIs, versions and content a standard-library set provides                       | Whoever publishes the set    |

- **Intent and resolution are separate files.** The sources file says what is wanted. The lock records what was resolved.
- **A provider-set description is a standalone document.** One description can serve many workspaces. It has no fixed file name. The sources file refers to it by path, together with the SHA-256 of its bytes.
- **The names** mark the files as companions of the KerML `.project.json`, and are hidden like it. They carry no tool's name. If a future KerML revision defines files with similar names, these names are reconsidered.
- **They are not package content.** Policy `default-v1` excludes `.project-sources.json` and `.project-lock.json` directly at a package root ([included-tree.md](included-tree.md), S5). Provider-set descriptions are ordinary content wherever they are.

## 2. Workspaces

- **The workspace directory** is the directory that holds `.project-sources.json`. `.project-lock.json` sits beside it. Paths in both files are relative to that directory.
- **Finding it.** A command uses the nearest directory, at or above where it runs, that holds `.project-sources.json`.
- **No nesting.** A `.project-sources.json` inside another workspace's directory tree is an error that names both files. Two locks therefore never claim one project.
- **Roots are listed.** The sources file lists its root projects as paths, for example `["apps/vehicle", "apps/test-rig"]`, or `["."]` when the workspace directory is itself the project. Projects are never found by scanning, which would pull in test fixtures and examples.
- **A dependency's own files are never read.** When a package is used as a dependency, its `.project-sources.json` and `.project-lock.json` are ignored. Only the workspace being resolved applies.
- **Machine-local settings are not shared data.** A local path standing in for a source, for example, is a `syspm.toml` setting and is never written into these files.

## 3. Syntax

- **JSON** (RFC 8259), restricted to I-JSON (RFC 7493):
  - UTF-8, with no byte order mark;
  - no repeated property name in any object, compared after unescaping;
  - no lone surrogate or noncharacter in any string or name.
- **No JSON numbers anywhere.** Values are strings, booleans, arrays, objects, or `null` where a schema allows it. `NaN` and `Infinity` are not JSON.
- **No comments.** Where a reason matters, as for an override, the schema has a `reason` property.
- **Any layout is read.** Reading accepts any JSON whitespace and layout, including CRLF line endings, and any order of properties and array elements.
- **Limits.** A document larger than `maxJsonBytes`, or nested deeper than `maxJsonDepth`, is refused with `resource-limit:<name>`. Limits never change what a document means; they only turn acceptance into refusal.

  | Limit          | Applies to                                    | Default | Value in the test vectors |
  | -------------- | --------------------------------------------- | ------- | ------------------------- |
  | `maxJsonBytes` | Bytes in one document                         | 16 MiB  | 256                       |
  | `maxJsonDepth` | Nesting of objects and arrays in one document | 64      | 4                         |

  - The size is checked before the document is parsed.
  - Depth counts each object or array as one level, so a document that is one flat object has depth 1. Brackets inside strings do not count.
  - The defaults are provisional. Only user or machine configuration can change them, and they will be tuned from measurements.

## 4. Versioning

- **Every document is a JSON object with a top-level string `format`:** `project-sources-v1`, `project-lock-v1` or `provider-set-v1`.
- **Any change to a format means a new identifier.** Older identifiers stay readable. `included-tree-v1` follows the same rule. Until a released syspm writes `project-sources-v1`, `project-lock-v1` and `provider-set-v1`, they are provisional and may change in place.
- **Missing or unknown formats.** A missing or non-string `format` is `missing-format`. An identifier the reader does not know is `unsupported-format`, not invalid.
- **An unknown property is an error.** It catches typos, and it stops one tool silently dropping another tool's data. There are no extension properties in version 1. Adding properties means a new format, or a separate file.

## 5. Property names

Property names use camelCase, as `.project.json` does (`versionConstraint`).

## 6. Values

| Value                     | Rule                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Error codes                                                                                                                                                           |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| IRI                       | An exact, non-empty string, as written in `usage.resource` ([package-identity.md](package-identity.md) section 2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |                                                                                                                                                                       |
| Path                      | Relative to the workspace directory and `/`-separated. Its segments follow [included-tree.md](included-tree.md) section 3 (no empty, `.` or `..` segment, no backslash, control character or unassigned code point), and it must already be NFC. `.` alone means the workspace directory.                                                                                                                                                                                                                                                                                                                                                                    | `empty-path`, `absolute-path` (a leading `/` or a drive letter such as `C:`), `invalid-segment`, `backslash`, `control-character`, `unassigned-code-point`, `not-nfc` |
| Content digest            | The object `{format, policy, algorithm, value}` of [included-tree.md](included-tree.md) section 5                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `invalid-digest`                                                                                                                                                      |
| SHA-256 of a file         | 64 lowercase hexadecimal digits                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `invalid-digest`                                                                                                                                                      |
| Git commit                | The full object id in lowercase: 40 or 64 hexadecimal digits                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `invalid-commit`                                                                                                                                                      |
| Repository or archive URL | No user information of any kind: no token, password or login, in any scheme, even an empty one. It is looked for wherever a login can appear: in an authority, the text after `//` up to the first `/`, `?` or `#`, with or without a scheme before it (`ssh://@host/path`, `//user@host/path`); in the scp-like form, an `@` before the first `:` with no `/` before it (`user@host:path`); and in that same form after a scheme without `//` (`ssh:user@host:path`). An `@` anywhere else, as in a path or a query, is not user information. A URL whose scheme is `file`, in any letter case and with or without `//`, is a machine path and is rejected. | `credentials-in-url`, `local-url`                                                                                                                                     |

- **One code per value.** A value with several faults is reported once, with the first of its row's codes in the order listed above: for a path, `empty-path`, `absolute-path`, `invalid-segment`, `backslash`, `control-character`, `unassigned-code-point`, `not-nfc`; for a URL, `credentials-in-url` before `local-url`.
- **Never in any of these files:** timestamps, host names, user names (including an SSH login), absolute paths, or a tool's name or version. A URL names where content is; the login and transport come from user or machine configuration.
- **Not decided here:** which URL schemes are accepted. That is checked when content is acquired, not by the formats; apart from `file`, a format check does not look at the scheme.
- **Shared paths are not normalized on reading.** Member names reported by a file system are normalized to NFC; a shared path is text that a person or tool wrote, so it must already be NFC.
- **A shared path cannot leave the workspace.** A library checked out beside the workspace, in another repository, needs a machine-local substitution or a Git binding.

## 7. Writing

A tool that writes one of these files produces exactly this text:

- **Keys** sorted by UTF-16 code units, as in RFC 8785 (JCS) section 3.2.3.
- **Strings** escaped as in RFC 8785 section 3.2.2.2:
  - `"` and `\` are escaped;
  - U+0008, U+0009, U+000A, U+000C and U+000D use their short forms (`\b`, `\t`, `\n`, `\f`, `\r`);
  - every other code point below U+0020 is `\u00hh`, in lowercase;
  - everything else is literal, including `/`, U+007F, U+2028 and all non-ASCII characters.
- **Layout:**
  - each member or element on its own line, indented two spaces per level;
  - `"key": value`, with one space after the colon;
  - empty objects and arrays written as `{}` and `[]`;
  - LF line endings and a final LF.
- **Array order** is defined by each format, by the UTF-8 bytes of the elements' keys.

The same resolution therefore gives a byte-identical lock from any conforming tool. A tool rewrites a sources file only when it has to change it, and then writes it in this form.

**Checking with general-purpose tools.** Python's `json.dumps(value, indent=2, ensure_ascii=False, sort_keys=True)` plus a final LF gives this text unless keys mix characters above U+FFFF with characters from U+E000 to U+FFFF, because it sorts by code point rather than by UTF-16 code unit.

## 8. Reporting errors

- **Each error is a code and a location.** The location is an RFC 6901 JSON Pointer to the offending value, or `""` for an error in the document as a whole.
- **Lists of errors** are sorted by the UTF-8 bytes of the pointer, then by code.
- **Stages.** A document is checked in stages, and each stage runs only when the one before found nothing:
  1. reading (sections 3 and 4), which stops at the first error;
  2. the format's schema, including the value rules of section 6;
  3. the format's own consistency rules.
- **Order of reading.** Reading reports one error, from the first of these steps that finds one:
  1. the size, `maxJsonBytes` (section 3), before anything else is read;
  2. a byte order mark;
  3. UTF-8, over the whole document, so a later invalid byte is reported before an earlier JSON fault;
  4. the JSON text: its syntax, repeated names, numbers, lone surrogates, noncharacters and `maxJsonDepth`. The fault that starts first in the text is reported. A number starts at its first character, so a value beginning with `-` or a digit is `number-not-allowed` even when it is not a valid number (`-x`, `01`). A repeated name is a fault where the repeated name is, before its value is read. A lone surrogate is a fault at its `\u` escape, and a noncharacter at the character. Excess depth is a fault at the bracket that opens the level over the limit;
  5. on a text that parsed: `not-an-object`, then `missing-format`, then `unsupported-format`.
- **Codes for reading:** `resource-limit:maxJsonBytes`, `byte-order-mark`, `invalid-utf8`, `invalid-json`, `duplicate-name`, `number-not-allowed`, `lone-surrogate`, `noncharacter`, `resource-limit:maxJsonDepth`, `not-an-object`, `missing-format`, `unsupported-format`.
- **Codes common to the schemas:**
  - `unknown-property`, `missing-property`;
  - `invalid-type`;
  - `invalid-value`: a value outside its allowed set, or an empty string where text is required;
  - `duplicate-entry`: reported at the later of two entries with the same key;
  - and the value codes of section 6.

## 9. Test vectors

[tests/fixtures/shared-formats/](../../tests/fixtures/shared-formats/) holds the vectors for sections 3, 4, 6, 7 and 8: the exact text written, documents that must be read or rejected (including the order of reading), and paths, URLs, commits and SHA-256 values. Every expected value was written by hand.
