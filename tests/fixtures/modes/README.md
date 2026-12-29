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
- **What the tests check.** `crates/syspm-core/tests/modes.rs` runs every
  case in all four modes, through `resolve_lock`, `use_lock`, `check_lock` and
  `update_lock`, and checks the outcome, the effects `+lock` and `+store`, the
  warnings, the preview, `recorded` and `unchanged`. 158 of the 176 pairs run.
  The other 18 need Git content, a fetch or a local clone, and are skipped by
  name until syspm reads Git: `missing-resolve` and `missing-use` (default),
  `missing-resolve-local-commit` and `binding-changed-local-commit` (default,
  offline), `binding-changed-resolve` and `invalid-lock-resolve` (default),
  `object-missing-git-use` (default, locked), `object-missing-git-local-use`
  (all four), and `update-all-moved-tag`, `update-nothing-changed`,
  `update-shared-binding` and `update-held-root` (default). No pair that runs
  uses the network, so `+net` is never checked. Without Git, the starting lock
  is resolved with each Git binding bound to a captured copy of its content,
  and the Git binding and origin are then put back.
- **Five cases beyond these** are in `tests/modes.rs`, in the same format, for
  what the runnable pairs don't show: two stale roots with one selected, a
  resolve that writes the store, check with a stale root that isn't selected,
  and update rewriting a closure that isn't selected, or leaving alone a root
  that holds the package with a root binding.
- **Not yet covered:** archive origins, a branch binding under update, a
  provider set that provides packages, a lock that is stale and also has a
  missing object, and the content of a local substitution.
