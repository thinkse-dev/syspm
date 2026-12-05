# Mode test vectors

Test vectors for [docs/specs/modes.md](../../../docs/specs/modes.md):
what resolve, use, check and update do with each state of the lock, the
object store and the sources, in the default, locked, offline and frozen
modes. Every expected outcome was written by hand.

`cases.json` holds 44 cases, each run in all four modes. Its `_comment`
describes the case format.

- **The base state** is the base workspace of the
  [freshness vectors](../freshness/). Each case writes a lock from that
  state with its `before` edits, then changes the workspace (`after`), the
  lock (`lock`) and the store (`store`), and runs one operation.
- **Git is simulated.** `remote` gives the content of each upstream commit,
  the workspace's `network` gives the commit each tag or branch points to,
  and `localCommits` lists the commits a local clone holds. An
  implementation counts a ref read or a fetch from `remote` as network use.
- **Expectations,** per mode: `ok` with the effects `+lock`, `+store` and
  `+net`; `fail:<code>`; or `usage:<code>`. For `ok`, `warnings`, `preview`
  and `recorded` must match too, and closures listed in `unchanged` must stay
  byte for byte. A failure never writes the lock.
- **Selected roots.** `roots` names the roots an operation runs for; without
  it, every listed root.

| Group                      | Cases                                                                                                                                                                                                                                                       |
| -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Fresh lock                 | `fresh-resolve`, `fresh-use`, `fresh-check`                                                                                                                                                                                                                 |
| Missing lock               | `missing-resolve`, `missing-use`, `missing-check`, `missing-resolve-local-commit`                                                                                                                                                                           |
| Stale lock                 | `stale-resolve-keeps-recorded`, `stale-use-keeps-recorded`, `stale-check`, `binding-changed-resolve`, `binding-changed-local-commit`, `stale-resolution-fails`                                                                                              |
| Invalid or unknown lock    | `invalid-lock-resolve`, `invalid-lock-use`, `invalid-lock-check`, `unsupported-lock-resolve`, `unsupported-lock-update`                                                                                                                                     |
| Freshness error            | `freshness-error-use`                                                                                                                                                                                                                                       |
| Stored objects             | `object-corrupted-use`, `object-corrupted-check`, `object-corrupted-resolve`, `object-missing-path-use`, `object-missing-path-check`, `object-missing-source-changed-use`, `object-missing-git-use`, `object-missing-git-local-use`                          |
| Changed sources, fresh lock | `moved-tag-use`, `source-edited-use`, `source-missing-use`, `source-edited-check`, `local-substitution-use`                                                                                                                                                |
| Update                     | `update-all-moved-tag`, `update-units-refresh`, `update-nothing-changed`                                                                                                                                                                                    |
| Several roots              | `unselected-stale-resolve`, `selected-stale-resolve`, `unrecorded-override-resolve`, `update-shared-binding`, `update-held-root`, `new-root-gets-recorded`, `new-root-selected-alone`, `use-unselected-object-missing`, `use-selected-object-missing` |

Notes:

- **Each `shows` starts with the sections of modes.md** the case tests.
- **Not yet covered:** archive origins, a branch binding under update, a
  provider set that provides packages, a lock that is stale and also has a
  missing object, and the content of a local substitution.
