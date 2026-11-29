# Sources file and provider-set description

This specification defines two formats:

- **`project-sources-v1`**, the `.project-sources.json` file. It holds what a workspace asks for: its roots, source bindings, constraint overrides and the selected provider set, and where one root differs from the rest, its own bindings and selection.
- **`provider-set-v1`**, a provider-set description. It says which projects a standard-library set provides, and what their content is.

Every rule of [shared-formats.md](shared-formats.md) applies. How resolution uses these files is still to be specified (section 6).

## 1. The sources file

```json
{
  "format": "project-sources-v1",
  "roots": ["."],
  "bindings": [],
  "rootBindings": [],
  "overrides": [],
  "providerSet": null,
  "rootProviderSets": []
}
```

- **All seven properties are required.** Empty arrays and `null` are written explicitly, so absent never means "none".
- **`roots`** lists at least one root path, with no repeats ([shared-formats.md](shared-formats.md) section 2). An empty list is `invalid-value`.

## 2. Bindings

A binding asserts which project an IRI denotes ([package-identity.md](package-identity.md) sections 2 and 5). It is `{iri, origin}`, plus `kind` for a path origin.

| Origin requested | Shape                                                                            | `kind`                                                |
| ---------------- | -------------------------------------------------------------------------------- | ----------------------------------------------------- |
| Path             | `{"path": "<path>"}`                                                             | Required: `"live"` or `"captured"`                    |
| Git              | `{"git": {"url", "subdirectory", and exactly one of "commit", "tag", "branch"}}` | Not allowed (`property-not-allowed`): always captured |
| Archive          | `{"archive": {"path" or "url", "sha256"}}`                                       | Not allowed: always captured                          |

- **Unique by `iri`.** The IRI is a non-empty string, compared exactly.
- **An origin has exactly one property** (`invalid-origin` otherwise).
- **Live and captured.** A live package is read in place every time; a captured package is fixed by its content digest.
- **A Git request is explicit.**
  - `commit` is the full id. `tag` and `branch` are non-empty names. Naming none, or more than one, is `invalid-origin`.
  - The lock records the commit the request resolved to. A tag or branch that moves later does not change a locked resolution.
  - `subdirectory` is required, with `"."` for the repository root.
- **An archive is pinned by `sha256`**, which covers the archive file's bytes, so changing the archive changes the binding. Exactly one of `path` and `url` is given. The hash is origin data, not identity ([included-tree.md](included-tree.md) section 6).
- **A binding never changes a constraint.** If the bound project's version does not satisfy it, that is an error when resolving, unless an override accepts it.

### Root bindings

A root binding replaces the workspace binding for one IRI throughout one root's closure. It is `{root, iri, origin}`, plus `kind` for a path origin, with every rule of a binding above.

- **Unique by (`root`, `iri`).** `root` must be a listed root (`unknown-root`).
- **The effective binding** of an IRI in a root's closure is its root binding if there is one, otherwise the workspace binding. A root binding may exist with no workspace binding for its IRI.
- **The scope is the closure, not the directory.** If root A uses root B's directory as a live package, B's root bindings do not apply in A's closure; only A's do.
- **One instance per IRI per closure** still holds. Two roots record different packages for an IRI only where a root binding, or a root selection (section 4), makes them differ.
- **A root binding that nothing in its root's closure uses** is an error when resolving (`unused-root-binding`), as an unused override is.

## 3. Overrides

An override accepts a version that a constraint rejects ([package-identity.md](package-identity.md) section 5). It is `{usedBy, iri, constraint, accept, reason}`, all non-empty strings, unique by (`usedBy`, `iri`).

| Property     | Meaning                                                                                                                                                                                                                                     |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `usedBy`     | Whose usage it applies to: a listed root path, or a package IRI. Root paths have no URI scheme, so the two cannot be confused. A value that is neither is `unknown-root`.                                                                   |
| `iri`        | The used package                                                                                                                                                                                                                            |
| `constraint` | The constraint as written in that usage. It must be an exact constraint ([package-identity.md](package-identity.md) section 4), or it is `inexact-constraint`: an unsupported constraint never mismatches, so there is nothing to override. |
| `accept`     | The version accepted instead                                                                                                                                                                                                                |
| `reason`     | Why. It is always reported.                                                                                                                                                                                                                 |

- **It applies only while everything still matches:** the usage list belongs to `usedBy`, the usage names `iri` with exactly `constraint`, and the bound version is `accept`. When any of these changes, the override stops applying, and the usage is a version mismatch again.
- **Only the workspace declares overrides.** A dependency's own sources file is never read.
- **An override that makes no usage overridden, in any closure, is an error** when resolving (`unused-override`). An override scopes itself: it applies only in the closures where its owner, usage and accepted version all match.

## 4. Provider-set selection and description

**The selection** in the sources file is `{"path", "sha256"}`, or `null` when no provider set is selected. The path is the description's location in the workspace, and `sha256` covers its bytes, so changing the description changes the selection. In version 1 only a path is allowed.

**The description:**

```json
{
  "format": "provider-set-v1",
  "name": "…",
  "provides": [
    { "iri": "…", "version": "…", "origin": {}, "digest": {} }
  ]
}
```

- **`name`** is a non-empty label for people. It never identifies anything.
- **`provides`** has one entry per IRI. Each entry gives:
  - `origin`: a resolved origin, which is a path `{"path"}`, a Git commit `{"git": {"url", "subdirectory", "commit"}}` (never a tag or branch), or an archive `{"archive": {"path" or "url", "sha256"}}`;
  - `digest`: the `included-tree-v1` digest of the content at that origin;
  - `version`: the version that content declares.

  The description is the set's own binding table: it asserts which project each IRI denotes.
- **An empty set is valid.**

### Root selections

`rootProviderSets` lists `{root, providerSet}` entries, unique by `root`, where `providerSet` is a selection or `null`. An entry replaces the workspace selection for that root's closure, so a root can stay on an older standard library while the workspace moves on. `root` must be a listed root (`unknown-root`).

- **The effective selection** of a root is its entry's selection if there is one, otherwise the workspace selection.
- **An entry equal to the workspace selection is allowed.** It holds the root where it is when the workspace selection later changes.

## 5. Order and schemas

- **Arrays are written sorted** by the UTF-8 bytes of their keys:
  - `roots`: by path;
  - `bindings`: by `iri`;
  - `rootBindings`: by `root`, then `iri`;
  - `overrides`: by `usedBy`, then `iri`;
  - `rootProviderSets`: by `root`;
  - `provides`: by `iri`.
- **Schemas.** [schemas/project-sources-v1.schema.json](schemas/project-sources-v1.schema.json) and [schemas/provider-set-v1.schema.json](schemas/provider-set-v1.schema.json) (JSON Schema 2020-12) describe the structure and the rules within one object. They cannot express the reading rules, the NFC and character rules for paths, the URL rules, duplicates by key, `unknown-root`, or order; those are stated here and in [shared-formats.md](shared-formats.md).

## 6. Resolution

How resolution reads the sources file, the selected descriptions and the projects they name, and the errors that stop it, is still to be specified, together with the lock.

## 7. Test vectors

[tests/fixtures/sources/](../../tests/fixtures/sources/) holds valid documents and invalid vectors, each invalid vector with every expected error as a code and a pointer, written by hand. It includes a real description of the standard library of the SysML v2 release `2026-05` (commit `de1070ae8e79c21532b8004fc663d47b35d0e9fa`).
