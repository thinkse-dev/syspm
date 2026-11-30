# Lock test vectors

Test vectors for [docs/specs/lock.md](../../../docs/specs/lock.md): the lock `project-lock-v1`, with one closure per root, and the resolution errors of
[docs/specs/sources.md](../../../docs/specs/sources.md) section 6. Every
expected error was written by hand.

`cases.json` holds three groups. Its `_comment` describes the case format.

| Group        | What each case is                                                                 | Cases |
| ------------ | --------------------------------------------------------------------------------- | ----- |
| `valid`      | A lock in `valid/`. It must validate and be rewritten byte for byte. With `built_from`, it must also be exactly the lock built from the freshness base state with those edits. | 9 |
| `invalid`    | A valid lock with patch operations, raw `text`, or `hex`, and every expected error as `[code, RFC 6901 pointer]` | 62 |
| `resolution` | Edits to the freshness base state that must not produce a lock, with the expected code | 20 |

`freshness-locks/` holds the lock for the `before` state of each of the 45
[freshness cases](../freshness/). An implementation's builder must produce
each byte for byte, and the freshness cases must give the same results with
their recorded inputs read from these locks.

| Lock                 | Shows |
| -------------------- | ----- |
| `freshness-base`     | The freshness base workspace: a live root, a live path binding, a captured path binding, a captured Git package at a tag, a provider set that provides nothing |
| `unused-bindings`    | Bindings nothing uses are not recorded: a closure records only the bindings its packages came from |
| `utf8-order`         | The IRIs of `unused-bindings`, now used. In `bindings`, U+FF21 sorts before U+1D538 by UTF-8 bytes; the keys of `packages`, an object, follow UTF-16 code units, the reverse |
| `provider-set`       | A package from the selected provider set: captured, with `source: providerSet` and no usages |
| `git-branch`         | A Git binding at a branch. The lock records the commit the branch pointed to, and copies the binding as written |
| `override-two-roots` | Two roots, each closure recording the shared packages. The override is recorded only in the closure where it applies; the other root's use is unconstrained |
| `minimal`            | One root, no usages, no provider set |
| `multi-root`         | Three roots, one of which is also a live dependency of the other two: its tree is in every closure, with its version only where it is a live package. Also all four results, an override in one closure, and a provider-set package with an archive origin |
| `root-binding`       | A root binding gives one root a captured path copy of a package the other root has from a Git tag: two packages for one IRI, each closure with its effective binding |

Notes:

- **Illustrative hashes.** In `multi-root`, the digest values, the archive
  hash and the Git commit match no real content. The lock can be validated,
  not verified.
- **The schema accepts some invalid vectors.**
  [project-lock-v1.schema.json](../../../docs/specs/schemas/project-lock-v1.schema.json)
  rejects 26 of the 59 invalid vectors that parse as JSON. The other 33 break
  rules the schema cannot express, such as NFC, duplicates by key, `usedBy`
  naming another root, or the consistency rules.
- **Closure rules** (`inconsistent-tree` across closures, `inconsistent-closures`)
  are tested on `multi-root`, whose three closures share a tree and packages.
  Each closure is compared with the first that records the same thing, so
  `shared-tree-usages-differ-first` reports two closures and the others one.
- **Archives are not read.** No vector resolves an archive origin's content.
  A resolution that needs it fails with `unavailable-origin`.
