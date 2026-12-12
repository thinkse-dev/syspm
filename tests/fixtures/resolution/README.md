# Resolution test vectors

Test vectors for resolving a workspace's path bindings
([docs/specs/sources.md](../../../docs/specs/sources.md) section 6). Each case
is a whole workspace that uses only path origins, so it can be resolved without
Git, archives or a network. A case expects either every closure the resolution
gives or the code it fails with. Every expectation was written by hand.

`cases.json` holds 8 cases. Its `_comment` describes the case format.

- **`state`** describes the workspace with the keys of the
  [freshness](../freshness/) base state: its files (`tree`), `roots`,
  `bindings`, `root_bindings`, `overrides`, `provider_set` and
  `root_provider_sets`. No binding or provider-set entry has a Git or archive
  origin, and there are no stored `objects`.
- **`expected`** is either `{"closures": ...}` or `{"error": "<code>"}`. A
  closure is in the shape of [docs/specs/lock.md](../../../docs/specs/lock.md)
  sections 2 to 6, with its arrays in the order of section 9. Captured
  packages from a binding have no `digest`, because that is computed when the
  package is stored. A package from a provider set keeps the digest its entry
  declares.

| Case                   | Shows                                                                                                                  | Expected           |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------- | ------------------ |
| `journey`              | A root using a live package that uses a captured one, with a selected provider set standing in for the standard library | Closures           |
| `diamond-consistent`   | Both branches of a diamond use shared-units `1.4.0`, which is recorded once                                            | Closures           |
| `diamond-conflicting`  | One branch uses shared-units `1.4.0`, the other `2.0.0`, and `2.0.0` is bound                                          | `version-mismatch` |
| `package-cycle`        | A root bound live to its own directory and a captured package use each other                                           | `package-cycle`    |
| `root-is-live-package` | A root that is also a live package of another root. Its tree has a version only where it is a package                 | Closures           |
| `root-binding`         | One root binds an IRI to a captured copy, the other keeps the live workspace binding: two packages for one IRI         | Closures           |
| `usages-repeat`        | An identical usage is kept once, two constraints on one IRI are two usages, and all four results appear               | Closures           |
| `override-one-closure` | An override owned by a package is recorded only in the closure that reaches that package                               | Closures           |

Notes:

- **Exact constraints.** The diamonds use exact constraints, because
  constraints such as `^1.0.0` are `unsupported` and never mismatch
  ([docs/specs/package-identity.md](../../../docs/specs/package-identity.md)
  section 4).
- **Not included.** A diamond whose branches collide only in the namespaces
  they provide resolves as a package graph. Refusing it is a later check on the namespaces packages provide, so a
  vector here would expect the wrong result once that check exists.
- **Files written from `json`.** The test harness may write object keys in a
  different order than the case lists them, so those files' bytes can differ. Nothing hashes
  them: the provider-set description and the provided package are written as
  text.
