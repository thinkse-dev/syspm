# Safety test vectors

Test vectors for [docs/specs/safety.md](../../../docs/specs/safety.md).
Every expected decision was written by hand.

`cases.json` holds `testLimits` (the small limits the cases are written
against), `defaultLimits` (the provisional defaults) and one group per rule.
Its `_comment` describes the case format.

| Group       | Section | What each case is                                                                                                                         | Cases |
| ----------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ----- |
| `zip`       | 6       | A crafted archive in `archives/`, with the description it was made from; expected `ok`, a structure code or `resource-limit:<name>`      | 16    |
| `paths`     | 6       | A member path against `maxPathBytes` and `maxDepth`                                                                                       | 6     |
| `json`      | 6       | A JSON text against `maxJsonBytes` and `maxJsonDepth`                                                                                     | 6     |
| `urls`      | 7       | A URL that passes the format rules, and its use (`git` or `archive`); expected acquisition result                                         | 22    |
| `redaction` | 8       | A URL and the text displayed                                                                                                              | 10    |
| `display`   | 10      | A string and the text displayed                                                                                                           | 15    |
| `links`     | 3–5     | A workspace and an outside directory with symbolic links, and an operation: resolve a path origin, write the lock, or materialize a tree | 11    |
| `git`       | 2       | A hostile Git repository, with the expected result of a guarded read and fetch and of two unguarded controls                              | 1     |

Notes:

- **The archives are malformed on purpose.** Each breaks one structure rule
  or exceeds one limit of the small `testLimits`, and nothing else. They are
  harmless: none is larger than 8 KiB or expands to more than 7000 bytes, and
  they hold only short text and runs of zero bytes, never an executable. A
  file scanner may still flag the "bomb" and broken-structure archives.
- **Archives are bytes, not built.** Each `zip` case's `entries` and `fault`
  record how the archive was made, but a reader is tested on the file in
  `archives/`.
- **Links are real.** The `links` cases are meant to run on a real directory,
  and every case also checks that nothing outside the workspace changed.
- **The Git case needs real Git.** The repository is built in a temporary
  directory. `{markers}` in its config and hooks is replaced by a directory
  for marker files. The controls show that the hostile commands do run with
  the Git in use, so the guarded commands' clean result means something.
- **Not covered:** consistent ZIP64 archives, `maxPackages`, concurrency and
  crash recovery, and permission or ownership cases.
