# Resolution test vectors

Test vectors for resolving a workspace's path bindings
([docs/specs/sources.md](../../../docs/specs/sources.md) section 6). Each case
is a whole workspace that uses only path origins, so it can be resolved without
Git, archives or a network. A case expects either every closure the resolution
gives or the code it fails with, together with what the Diagnostics part of
section 6 says the resolution names. Every expectation was written by hand.

`cases.json` holds 11 cases. Its `_comment` describes the case format.

- **`state`** describes the workspace with the keys of the
  [freshness](../freshness/) base state: its files (`tree`), `roots`,
  `bindings`, `root_bindings`, `overrides`, `provider_set` and
  `root_provider_sets`. No binding or provider-set entry has a Git or archive
  origin, and there are no stored `objects`.
- **`expected`** is either `{"closures": ..., "differences": [...]}` or
  `{"error": "<code>", "detail": {...}}`.
  - A closure is in the shape of
    [docs/specs/lock.md](../../../docs/specs/lock.md) sections 2 to 6, with its
    arrays in the order of section 9. Captured packages from a binding have no
    `digest`, because that is computed when the package is stored. A package
    from a provider set keeps the digest its entry declares.
  - `differences` is the differences report, in IRI order. Each variant gives
    the roots that record one package for the IRI, each with the input that
    chose it there: `workspaceBinding`, `rootBinding`, `workspaceSelection` or
    `rootSelection`. The package is the first root's record of it.
  - `detail` is given for the failures Diagnostics covers. A walk failure has
    `root`, `iri` and `via`. A `version-mismatch` has `root`, `owner`, `via`,
    `iri`, `constraint`, `bound`, `chosenBy` and `requirements`. Each
    requirement has `owner`, `via`, `versionConstraint` when the usage has one,
    and `result`, which is `mismatch` for a usage that fails. A
    `package-cycle` has `root`, `packages` and `cycles`, each cycle with `via`
    to its entry and `path` around from it.

| Case                   | Shows                                                                                                                          | Expected           |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------ | ------------------ |
| `journey`              | A root using a live package that uses a captured one, with a selected provider set standing in for the standard library        | Closures           |
| `diamond-consistent`   | Both branches of a diamond use shared-units `1.4.0`, which is recorded once                                                    | Closures           |
| `diamond-conflicting`  | One branch uses shared-units `1.4.0`, the other `2.0.0`, and `2.0.0` is bound. Both usages are named, each with its path       | `version-mismatch` |
| `package-cycle`        | A root bound live to its own directory and a captured package use each other. The entry is the one the root uses directly      | `package-cycle`    |
| `root-is-live-package` | A root that is also a live package of another root. Its tree has a version only where it is a package                          | Closures           |
| `root-binding`         | One root binds an IRI to a captured copy, the other keeps the live workspace binding: two packages for one IRI                 | Closures           |
| `usages-repeat`        | An identical usage is kept once, two constraints on one IRI are two usages, and all four results appear                        | Closures           |
| `override-one-closure` | An override owned by a package is recorded only in the closure that reaches that package                                       | Closures           |
| `combined-roots`       | A root using two live packages that need lib at `1.0.0` and `2.0.0`. Both requirements are named, each with its path           | `version-mismatch` |
| `unbound-iri-path`     | An unbound IRI reached at the same depth through two packages. The path goes through the root's first usage, not the first IRI | `unbound-iri`      |
| `cycle-entries`        | Two cycles, one reached through another package. Each entry is nearest the root, and first by IRI among equals                 | `package-cycle`    |

Notes:

- **Exact constraints.** The diamonds use exact constraints, because
  constraints such as `^1.0.0` are `unsupported` and never mismatch
  ([docs/specs/package-identity.md](../../../docs/specs/package-identity.md)
  section 4).
- **Only one in each step.** These show the order and choices Diagnostics
  fixes, not every failure. The Rust tests cover the rest.
- **Not included.** A diamond whose branches collide only in the namespaces
  they provide resolves as a package graph. Refusing it is a later check on the namespaces packages provide, so a
  vector here would expect the wrong result once that check exists.
- **Files written from `json`.** The test harness may write object keys in a
  different order than the case lists them, so those files' bytes can differ. Nothing hashes
  them: the provider-set description and the provided package are written as
  text.
