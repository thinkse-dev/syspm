# Freshness and verification

This specification says when a lock ([lock.md](lock.md)) no longer describes the current resolution inputs, which packages are mutable, and what verifying a captured package reports.

Not here: what each mode does with each result ([modes.md](modes.md)), and how environment state is checked ([environment.md](environment.md) section 5).

## 1. Three separate checks

| Check                 | Question                                                  | Reads                                                                    | Results                                                                                                                                                             |
| --------------------- | --------------------------------------------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Freshness**         | Does the lock still answer the current resolution inputs? | The lock, the manifests of live packages, and the sources file           | Per root and for the workspace (section 3): `fresh`; `stale`, with the changes (section 6); `missing`, when there is no lock; `error`, when an input cannot be read |
| **Verification**      | Do captured packages still have their recorded content?   | Each captured package's stored object, and its path origin if it has one | Per package, section 5                                                                                                                                              |
| **Environment state** | Is a materialized environment what the lock says?         | The environment                                                          | `absent`, `invalid`, `matches`, or `differs` with the changes ([environment.md](environment.md) section 5)                                                          |

The results are never combined into one "out of date". Each has its own remedy: resolve again, refresh or capture again, or restore.

## 2. Live and captured packages

| Kind         | Content                                                                             | The lock records                    | Examples                                                                                       |
| ------------ | ----------------------------------------------------------------------------------- | ----------------------------------- | ---------------------------------------------------------------------------------------------- |
| **Live**     | Read in place every time; mutable                                                   | Its freshness inputs, and no digest | Every root. A machine-local path standing in for a source. A path binding with `kind: "live"`. |
| **Captured** | Fixed by its `included-tree-v1` digest, and used from an immutable object or origin | Origin, `version` and digest        | Git and archive origins. A path binding with `kind: "captured"`. A provider-set package.       |

- **A path binding states its kind.** `kind` is required on a path binding ([sources.md](sources.md) section 2).
- **A result that uses a live package is labelled mutable.** A live input is never presented as a reproducible baseline. Making a baseline is how it is frozen, explicitly.
- **A live package has no digest.** Its content is working state, like a root's. A digest would change with every edit and look like a pin.

## 3. Freshness inputs

**Freshness is checked per closure, and once for the workspace.** Each listed root is `fresh` when its closure is; `stale`, with the changes; or `missing` when the lock has no closure for it. A root's result depends only on its own closure's inputs below, so a change that only another root uses leaves it fresh. **The lock is fresh** when every listed root is, no closure is for a root that is no longer listed, and the workspace check passes.

Inputs of a closure, compared with what the closure records:

| Input                                                                                                                              | In the closure          | Why                                                                                                                         |
| ---------------------------------------------------------------------------------------------------------------------------------- | ----------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| Each tree's usages: `resource`, and `versionConstraint` or its absence                                                             | `trees[<path>].usages`  | They decide what is resolved                                                                                                |
| Each live package's own `version`                                                                                                  | `trees[<path>].version` | Constraints are checked against it. A root's own `version` is not an input unless it is also a live package in its closure. |
| The effective binding of each recorded package's IRI, recomputed from the current root and workspace bindings                      | `bindings`              | They decide which project an IRI denotes. A provider-set package's IRI must still have none.                                |
| The closure's overrides: each recorded override, and each current override that applies with the current usages and bound versions | `overrides`             | They change which versions are accepted                                                                                     |
| The root's effective selection, recomputed from the current root and workspace selections                                          | `providerSet`           | It binds the standard-library IRIs                                                                                          |

Each recorded input is recomputed from the current sources file before it is compared, so adding, changing or removing a root binding or a root selection reaches the closures it affects. A workspace binding for an IRI that a closure does not record is not an input of that closure.

**Overrides in a closure.** A recorded override that the sources file no longer has, or has with other values, is `override-removed` or `override-changed`. A current override with a key the closure does not record, and that applies in it, is `override-added`. A recorded override that no longer applies because a usage or a version changed is not reported again: the usage or version change is.

**The workspace check.** Every override and every root binding in the sources file must reach some closure. An override reaches a closure that records it or in which it is `override-added`; a root binding reaches its root's closure when that closure records a package for its IRI, where the binding comparison covers it. One that reaches none makes the lock stale (`unrecorded-override`, `unrecorded-root-binding`), whichever roots are asked about, because resolving would report it as unused. A root binding for a root with no closure is covered by `root-added`. A workspace binding that nothing uses is never a change.

**A known limit.** A new workspace binding for an IRI that a root's effective selection provides, but that no closure uses, changes no result and is not seen by freshness. The next resolution reports it as `ambiguous-iri` ([sources.md](sources.md) section 6).

**Not inputs:**

- `name`, `description`, `metamodel` and the other descriptive fields of `.project.json`;
- everything in `.meta.json`;
- properties the `.project.json` schema does not define;
- JSON whitespace, property order and escapes;
- the content of live packages;
- the manifests of captured packages. Their usages are fixed by their digest, so a change there shows up in verification.

## 4. Comparing inputs

- **Decoded strings.** `resource`, `versionConstraint` and `version` are compared as JSON-decoded strings: `"g"` equals `"g"`. There is no trimming and no Unicode normalization, as for IRIs in [package-identity.md](package-identity.md) section 2.
- **Absent is not empty.** An absent `versionConstraint` (unconstrained) differs from `""` (an unsupported constraint).
- **Usages are a set** of (IRI, constraint) pairs. Reordering them, or repeating an identical pair, changes nothing.
- **Support does not matter.** An unchanged unsupported constraint is still fresh. Resolution reports it separately.
- **Bindings, overrides and the selection** are compared by JSON value equality, keyed by `iri` and by (`usedBy`, `iri`). A root binding is compared without its `root`, in the shape the closure records.
- **A live package whose directory no longer holds a project** makes freshness `error` with `live-package-missing`, not `stale`.

## 5. Verifying captured packages

Each captured package gets two results.

**Stored object:**

| Result            | When                                                                                                                                                                            |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `verified`        | Its digest, recomputed under the recorded format and policy, equals the recorded value.                                                                                         |
| `content-changed` | It differs. This is an integrity failure. It is reported with `version: unchanged` when its `.project.json` still has the recorded version: content changed, version unchanged. |
| `missing`         | There is no object.                                                                                                                                                             |
| `invalid`         | The object breaks [included-tree.md](included-tree.md), so it has no digest. It is reported with the tree errors.                                                               |

**Origin:**

| Result             | When                                                                                                                                                                                              |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `source-unchanged` | A path origin still gives the recorded digest. A missing object can be captured again from it.                                                                                                    |
| `source-changed`   | A path origin now gives a different digest. The stored object is still good, and a refresh is available.                                                                                          |
| `source-missing`   | A path origin no longer holds a package.                                                                                                                                                          |
| `source-invalid`   | A path origin holds a package that breaks [included-tree.md](included-tree.md), so it gives no digest. It is reported with the tree errors, and a missing object can't be captured again from it. |
| `immutable`        | A Git commit or an archive. It is not read again; a moved tag or branch has no effect, because the recorded commit is used.                                                                       |

- **Verification never rewrites the lock.** Only an explicit refresh accepts new content, after showing the old and new digest, version and origin.
- **Restoring on another machine.** A captured path package can be restored only from its stored object, from a bundle, or from a source that still gives the recorded digest. It is never captured again silently.

## 6. Changes a stale result names

| Kind                                                     | Fields                                                                          |
| -------------------------------------------------------- | ------------------------------------------------------------------------------- |
| `usage-added`, `usage-removed`                           | `package`, `iri`, `constraint`                                                  |
| `constraint-changed`                                     | `package`, `iri`, `from`, `to`: one pair removed and one added for the same IRI |
| `version-changed`                                        | `package`, `from`, `to`                                                         |
| `binding-added`, `binding-removed`, `binding-changed`    | `iri`                                                                           |
| `override-added`, `override-removed`, `override-changed` | `package`, `iri`                                                                |
| `provider-set-changed`                                   | `from`, `to`                                                                    |
| `root-added`, `root-removed`                             | `root`                                                                          |
| `unrecorded-override`                                    | `usedBy`, `iri`                                                                 |
| `unrecorded-root-binding`                                | `root`, `iri`                                                                   |

- **Every change but the last two names its `root`**: the closure it was found in. `root-added` is a listed root with no closure, and `root-removed` a closure whose root is no longer listed. The last two belong to the workspace check (section 3).
- **`package`** is the closure's root path, or the IRI of a live package. For overrides it is the override's `usedBy`.
- **An absent constraint** is `null`.
- **A changed binding is reported once per closure.** The inputs of a package whose binding changed are not compared again.
- **A new root's usages are not compared**: `root-added` covers them.
- **One edit can change several closures.** A changed workspace binding is reported in each closure that records it.

## 7. Never inputs

- **`format` and `policy` identifiers.** An older lock stays valid and verifiable.
- **Machine-local settings** (`syspm.toml`) and environment variables.
- **Network state:** new upstream versions, and moved tags or branches. Finding newer versions is a separate, explicit query.
- **A date.** "Resolve as of a given date" has nothing to choose between while constraints are exact and bindings explicit. A date becomes a recorded input when candidate selection exists.
- **Local substitutions.** A machine-local path standing in for a source never changes whether the shared lock is fresh, and is never written into it.

Freshness is offline and deterministic. It reads no captured content and contacts no network. The warnings for ignored members and filtered checkouts ([included-tree.md](included-tree.md)) apply to live trees and never affect freshness.

## 8. Labels

A run that uses mutable or substituted content says so, with one label for each:

- `mutable <root>` for each listed root;
- `mutable <iri>` for each live binding;
- `local-substitution <iri>` for each machine-local substitution.

## 9. Test vectors

[tests/fixtures/freshness/](../../tests/fixtures/freshness/) holds workspaces built from one base state. Each case edits the state and gives the expected freshness result with its changes, the verification results and the labels, written by hand. The lock for each case's starting state is in [tests/fixtures/lock/](../../tests/fixtures/lock/), and the cases give the same results when the recorded inputs are read from those locks.
