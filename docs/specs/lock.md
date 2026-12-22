# Lock file

This specification defines **`project-lock-v1`**, the format of `.project-lock.json`. A lock records one resolution of a workspace, as one self-contained closure for each root. From the lock alone, offline, a tool can check freshness and verify captured packages ([freshness.md](freshness.md)). Every rule of [shared-formats.md](shared-formats.md) applies.

Not here: the sources file and provider-set description ([sources.md](sources.md)); what locked, offline and frozen runs do; and where captured objects are stored. The lock never names a storage location.

## 1. Document

```json
{
  "format": "project-lock-v1",
  "closures": {
    ".": {
      "trees": { ".": { "usages": [] } },
      "packages": {},
      "bindings": [],
      "overrides": [],
      "providerSet": null
    }
  }
}
```

| Property   | Holds                                                 |
| ---------- | ----------------------------------------------------- |
| `format`   | `"project-lock-v1"`                                   |
| `closures` | One closure per resolved root, keyed by its root path |

**A closure** is what this format would record for a workspace with that root as its only root:

| Property      | Holds                                                                      |
| ------------- | -------------------------------------------------------------------------- |
| `trees`       | One record per live directory in the closure, keyed by path (section 2)    |
| `packages`    | One record per package the root reaches, keyed by usage IRI (section 3)    |
| `bindings`    | The effective binding of each package that came from a binding (section 6) |
| `overrides`   | The overrides that apply in this closure (section 6)                       |
| `providerSet` | The root's effective provider-set selection, or `null` (section 6)         |

Every property shown is required, and `closures` holds at least one closure. A lock holds no machine-local paths and no local substitutions.

- **Self-contained.** A closure never refers to another closure. A tree or package that two roots share is recorded in both.
- **The roots are the keys.** A root listed in the sources file with no closure has not been resolved; a closure whose root is no longer listed is stale ([freshness.md](freshness.md) section 6).
- **Different roots may record different packages for one IRI** only where their effective bindings or provider-set selections differ (section 8, `inconsistent-closures`). Those differ only where the sources file has a root binding or a root selection ([sources.md](sources.md) sections 2 and 4).

## 2. Trees: live directories

`trees` maps a workspace path to `{usages, version?}`. A closure has one record for its root, and one for each live package in it, keyed by its path origin.

- **`version` is present exactly when the tree is a live package's directory in this closure.** A root's own `version` is not a freshness input, so a root that nothing in its closure uses records none.
- **Each directory is recorded once per closure.** A root's directory that is also a live dependency in its own closure has one record, with its version.
- **The same directory in two closures** is recorded in each. Its usages are the same in both, since they are read from one `.project.json`; its `version` is recorded only where it is a live package. The results of its usages may differ, because the bound versions may.
- **A captured path package is not a tree.** Its directory is an origin, not a live input.

## 3. Packages

`packages` maps a usage IRI to a record. I-JSON forbids repeated names, so each IRI appears once in a closure.

| Property  | Live                         | Captured                                            | Meaning                                                                                                   |
| --------- | ---------------------------- | --------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| `kind`    | `"live"`                     | `"captured"`                                        | [freshness.md](freshness.md) section 2                                                                    |
| `source`  | `"binding"`                  | `"binding"` or `"providerSet"`                      | Where the package came from. The binding itself is kept in the closure's `bindings`.                      |
| `origin`  | `{path}` only                | Any origin (section 4)                              | The resolved origin                                                                                       |
| `version` | Absent: it is in the tree    | Required                                            | The project's `version`, verbatim                                                                         |
| `digest`  | Absent                       | Required                                            | The `included-tree-v1` digest `{format, policy, algorithm, value}` ([included-tree.md](included-tree.md)) |
| `usages`  | Absent: they are in the tree | Required from a binding; absent from a provider set | Its `.project.json` usages (section 5)                                                                    |

- **A provider-set package** is captured, with the description entry's origin, version and digest. Its usages are not recorded or followed: the set is one unit, and resolution has checked that it is closed ([sources.md](sources.md) section 6).
- **One instance per IRI per closure.** A closure is the set of packages reachable from its root's tree.
- **Only packages the closure's root reaches are recorded.**
- **A captured package's `usages` come from its captured content**, never from a live source.

## 4. Origins

An origin is an object with exactly one property. The lock and provider-set descriptions hold resolved origins:

| Origin  | Shape                                        | Notes                                                                                                                             |
| ------- | -------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| Path    | `{"path": "<path>"}`                         | A workspace path ([shared-formats.md](shared-formats.md) section 6)                                                               |
| Git     | `{"git": {"url", "subdirectory", "commit"}}` | `commit` is the full id. A requested tag or branch stays in the binding. `subdirectory` is a path, `"."` for the repository root. |
| Archive | `{"archive": {"path" or "url", "sha256"}}`   | Exactly one of `path` and `url`. `sha256` covers the archive file's bytes.                                                        |

Origins are recorded, and never identify a package ([package-identity.md](package-identity.md) section 3). Bindings use the same three types, except that a Git binding may request a tag or branch ([sources.md](sources.md) section 2).

## 5. Recorded usages and results

A usage is `{resource, versionConstraint?, result}`.

- **Verbatim.** `resource` and `versionConstraint` are copied as read. An absent constraint stays absent, and is distinct from `""`.
- **A set.** A usage repeated with the same `resource` and the same constraint, or the same absence, is recorded once. Two records with the same pair are `duplicate-entry`.
- **Freshness compares only `resource` and `versionConstraint`.** `result` is derived, so a recorded result that has gone wrong is caught by validation, not by freshness.

The result follows [package-identity.md](package-identity.md) sections 4 and 5:

| `result`        | When                                                                                                                                                                                        |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `unconstrained` | No `versionConstraint`                                                                                                                                                                      |
| `unsupported`   | A constraint that is not exact: a range, a partial or prefixed version, build metadata, whitespace, `""`. This holds whatever version is bound, even an identical string such as `0.1.0+b`. |
| `satisfied`     | An exact constraint equal to the bound version                                                                                                                                              |
| `overridden`    | An exact constraint not equal to the bound version, where an override names an owner of this usage list, this IRI, this constraint and the bound version                                    |

**The bound version** is the package's `version` in the same closure, or for a live package, its tree's `version`.

**The owners of a usage list**, within a closure:

- a tree's list is owned by the closure's root path, if it is the root's tree, and by the IRI of the live package whose origin it is, if there is one;
- a captured package's list is owned by its IRI.

An override's `usedBy` names one owner. **An override applies in a closure** when it makes some usage in that closure `overridden`.

## 6. Recorded inputs

Each closure records the sources-file values it was resolved from, as parsed JSON, and freshness compares them by JSON value equality:

- **`bindings`** holds, for each package from `binding`, its **effective binding** in this root: the root binding for (root, IRI) if there is one, otherwise the workspace binding ([sources.md](sources.md) section 2). It is recorded with the shape of a workspace binding, `{iri, origin}` plus `kind` for a path origin, without `root`. Bindings nothing in the closure uses are not recorded.
- **`overrides`** holds every override that applies in this closure, and no other.
- **`providerSet`** holds the root's effective selection: its root selection if there is one, otherwise the workspace selection; `{path, sha256}`, or `null`. The selection already carries the description's SHA-256, so the lock adds nothing to it.

They have the shapes of [sources.md](sources.md) sections 2–4, and are checked by the same rules: bindings are unique by `iri`, and overrides by (`usedBy`, `iri`).

## 7. When a lock is written

**A lock is written only for a resolution without errors** ([sources.md](sources.md) section 6). A failed resolution leaves the existing lock untouched. Unsupported and unconstrained usages, and overrides, are results, not errors. A reader may therefore treat any lock that fails section 8 as corrupt.

**A resolution of some roots** rewrites only their closures, removes closures whose root is no longer listed, and leaves every other closure byte for byte, fresh or stale. A full resolution resolves every listed root ([sources.md](sources.md) section 6).

## 8. Validation and errors

Validation runs in the three stages of [shared-formats.md](shared-formats.md) section 8. Errors are reported and sorted as described there. Pointers into a closure start with `/closures/<root>`, written `…` below.

**Schema codes:**

| Code                                                         | Meaning                                                                                                                                                                |
| ------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `unknown-property`, `missing-property`                       | Against the shapes in sections 1–6                                                                                                                                     |
| `invalid-type`                                               | A value of the wrong JSON type                                                                                                                                         |
| `invalid-value`                                              | `result`, `kind` or `source` outside its values; an empty package IRI; an empty string where text is required; empty `closures`                                        |
| `invalid-origin`                                             | Not exactly one of `path`, `git` and `archive`; an archive with both or neither of `path` and `url`; a Git binding without exactly one of `commit`, `tag` and `branch` |
| `invalid-digest`                                             | `algorithm` not `sha256`, or `value` (or an archive's `sha256`) not 64 lowercase hexadecimal digits                                                                    |
| `duplicate-entry`                                            | A repeated usage pair, binding IRI or override key within a closure, reported at the later entry                                                                       |
| `property-not-allowed`, `unknown-root`, `inexact-constraint` | As in [sources.md](sources.md) sections 2 and 3                                                                                                                        |
| Value codes                                                  | [shared-formats.md](shared-formats.md) section 6; a closure's key is a path                                                                                            |

**Consistency runs the record rules first and, if they pass, the graph rules, then the closure rules.** Record and graph rules apply within each closure. The graph rules run only when every closure passes the record rules, so a record error in one closure means no graph rule is checked in any closure.

Record rules:

| Code                   | Pointer                                              | Rule                                                                                                                                                                                                                     |
| ---------------------- | ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `missing-tree`         | `/closures/<root>` or `…/packages/<iri>/origin/path` | The closure's root, and every live package's path origin, has a tree.                                                                                                                                                    |
| `inconsistent-package` | `…/packages/<iri>`                                   | A live package comes from a binding, has a path origin, and has no `version`, `digest` or `usages`. A captured package from a binding has all three. A provider-set package has `version` and `digest`, but no `usages`. |
| `missing-binding`      | `…/packages/<iri>/source`                            | A package from `binding` has a binding for its IRI.                                                                                                                                                                      |
| `binding-mismatch`     | `…/packages/<iri>`                                   | A package from a binding has its binding's kind, and an origin the binding resolves to.                                                                                                                                  |
| `ambiguous-iri`        | `…/packages/<iri>/source`                            | A provider-set package's IRI has no binding.                                                                                                                                                                             |
| `missing-provider-set` | `…/packages/<iri>/source`                            | A provider-set package needs a selection.                                                                                                                                                                                |
| `unused-binding`       | `…/bindings/i`                                       | Every binding names a package recorded in the closure. A binding for a provider-set package gives `ambiguous-iri` alone.                                                                                                 |
| `unused-tree`          | `…/trees/<path>`                                     | A tree is the closure's root or a live package's path origin.                                                                                                                                                            |
| `inconsistent-tree`    | `…/trees/<path>`                                     | A tree has `version` exactly when it is a live package's directory.                                                                                                                                                      |

Graph rules:

| Code                  | Pointer               | Rule                                                                                                  |
| --------------------- | --------------------- | ----------------------------------------------------------------------------------------------------- |
| `unknown-package`     | `…/usages/i/resource` | Every usage names a package recorded in the closure.                                                  |
| `inconsistent-result` | `…/usages/i/result`   | The result is the one section 5 gives. A version mismatch, which no lock may record, also lands here. |
| `unused-override`     | `…/overrides/i`       | Every override applies in the closure. Checked when every usage names a known package.                |
| `unreachable-package` | `…/packages/<iri>`    | Every package is reachable from the closure's root.                                                   |
| `package-cycle`       | `…/packages/<iri>`    | Reported for every package on a cycle, including a package that uses itself.                          |

Closure rules compare closures with each other. Closures are taken in UTF-8 byte order of their roots, and each is compared with the **first** closure that records the same tree (or, for `version`, the first that records a version for it), or the same binding or selection for a package. A difference is reported at the later closure, so a fault in one closure is reported once, where it is:

| Code                    | Pointer            | Rule                                                                                                                                                                                                                               |
| ----------------------- | ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `inconsistent-tree`     | `…/trees/<path>`   | A path recorded as a tree in two closures has the same usages, by `resource` and constraint, in both, and the same `version` where both record one.                                                                                |
| `inconsistent-closures` | `…/packages/<iri>` | Two closures that record the same binding for an IRI, or the same selection for a provider-set package, record the same package for it: `kind`, `source`, `origin`, `version`, `digest` and `usages` by `resource` and constraint. |

In pointers, `<root>`, `<iri>` and `<path>` are escaped as RFC 6901 requires (`~0`, `~1`).

**One fault, one error.** A live package's path origin counts as using its tree even when the package record is otherwise inconsistent. A live package with a digest therefore gives `inconsistent-package` alone, not also `unused-tree`. Closure rules run only when every closure passes the record and graph rules.

## 9. Writing, order and schema

- **Fixed writing.** A lock is written in the form of [shared-formats.md](shared-formats.md) section 7. `closures`, `trees` and `packages` are objects, so their keys follow that section's order.
- **Array order**, by the UTF-8 bytes of the keys:
  - `usages`: by `resource`, then by constraint, with an absent constraint first;
  - `bindings`: by `iri`;
  - `overrides`: by `usedBy`, then `iri`.
- **UTF-8 byte order and UTF-16 code unit order differ** only for characters above U+FFFF compared with characters from U+E000 to U+FFFF. The vector `utf8-order` sorts U+FF21 before U+1D538 in `bindings`, while its `packages` keys, an object, follow UTF-16 code units.
- **Reading accepts any order and layout.** Order is a property of writing, so an unsorted lock is valid, and rewriting it gives the fixed form.
- **Schema.** [schemas/project-lock-v1.schema.json](schemas/project-lock-v1.schema.json) (JSON Schema 2020-12) describes the structure and the rules within one record. It cannot express the reading rules, the NFC and character rules for paths, the URL rules, duplicates by key, order, or the consistency rules of section 8; those are stated here.

## 10. Test vectors

[tests/fixtures/lock/](../../tests/fixtures/lock/) holds:

- **valid locks**, each of which must validate and be rewritten byte for byte; seven of them are also exactly the lock built from a stated workspace;
- **invalid vectors**, each with every expected error as a code and a pointer, written by hand;
- **resolution cases**, workspaces that must not produce a lock, each with its expected code;
- **the locks of the freshness cases**, which must be built byte for byte.

The resolution cases include a consumer of the real provider set in [tests/fixtures/sources/](../../tests/fixtures/sources/).
