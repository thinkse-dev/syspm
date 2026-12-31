# Environment test vectors

Test vectors for [docs/specs/environment.md](../../../docs/specs/environment.md):
the generation a use writes, recovery from leftovers, the links that
are refused, and environment state. Every expected outcome was written by hand.

`cases.json` describes its case format in its `_comment`. It has 40 cases:

| Group              | Specification section | Cases |
| ------------------ | --------------------- | ----- |
| Layout after a use | 1, 2, 4               | 7     |
| Recovery           | 7                     | 6     |
| Links refused      | 1                     | 4     |
| Environment state  | 2, 3, 5               | 23    |

Notes:

- **The cases build on the [freshness vectors](../freshness/).** Each starts
  from their base workspace, resolves it into a lock, and stores every captured
  object, so `materialize` starts at step 2 of section 4. Obtaining and
  verifying are covered by the [modes vectors](../modes/).
- **Objects are given in full.** `objects` holds the files of every object a
  case copies, keyed by its `included-tree-v1` digest value, so each name can be
  checked against its content. `generations` holds the layouts the cases share.
- **Trees are described, not checked in.** `.syspm/` holds symbolic links and
  names this repository should not commit, so each case is built in a temporary
  directory.
- **Listings are exact.** After `materialize`, `.syspm/` must hold exactly the
  entries given. A temporary commit file has no fixed name, so none may remain.
- **Not covered here:** the run lock, interrupted runs and injected failures,
  which need processes and fault points, and file modes. An implementation
  tests those itself.
