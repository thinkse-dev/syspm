# Shared-format test vectors

Test vectors for [docs/specs/shared-formats.md](../../../docs/specs/shared-formats.md):
the rules common to `project-sources-v1`, `project-lock-v1` and
`provider-set-v1`. Every expected value was written by hand.

`cases.json` holds every case. Its `_comment` describes the case format.

| Group           | Specification section                                                      | Cases |
| --------------- | -------------------------------------------------------------------------- | ----- |
| `known_formats` | 4, the format identifiers                                                  | 3     |
| `serialization` | 7, the exact text a writer produces                                        | 5     |
| `documents`     | 3, 4 and 8, documents that must be read or rejected, with their error code | 54    |
| `paths`         | 6, shared paths                                                            | 29    |
| `urls`          | 6, repository and archive URLs                                             | 19    |
| `commits`       | 6, Git commit ids                                                          | 9     |
| `sha256`        | 6, the SHA-256 of a file                                                   | 8     |

Notes:

- **Exact bytes.** A document's `bytes` is text, or `{"hex": …}` where the
  bytes cannot be written as JSON text, such as invalid UTF-8.
- **Escapes.** `cases.json` writes every non-ASCII character as a JSON escape.
- **Limits.** A document is read with the default limits of
  [shared-formats.md](../../../docs/specs/shared-formats.md) section 3. A
  document with `limits` is read with those instead: the test values from the
  same table, `maxJsonBytes` 256 and `maxJsonDepth` 4.
- **Several faults.** Some cases have more than one fault on purpose. The
  expected code follows the order of reading (section 8) for documents, and the
  order of a value's codes (section 6) for paths and URLs.
