# Sources file and provider-set description

This specification defines two formats:

- **`project-sources-v1`**, the `.project-sources.json` file. It holds what a workspace asks for: its roots, source bindings, constraint overrides and the selected provider set, and where one root differs from the rest, its own bindings and selection.
- **`provider-set-v1`**, a provider-set description. It says which projects a standard-library set provides, and what their content is.

It also specifies how resolution uses them, and the errors that stop it. Every rule of [shared-formats.md](shared-formats.md) applies.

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
- **Live and captured.** A live package is read in place every time; a captured package is fixed by its content digest ([freshness.md](freshness.md) section 2).
- **A Git request is explicit.**
  - `commit` is the full id. `tag` and `branch` are non-empty names. Naming none, or more than one, is `invalid-origin`.
  - The lock records the commit the request resolved to. A tag or branch that moves later does not change a locked resolution.
  - `subdirectory` is required, with `"."` for the repository root.
- **An archive is pinned by `sha256`**, which covers the archive file's bytes, so changing the archive changes the binding. Exactly one of `path` and `url` is given. The hash is origin data, not identity ([included-tree.md](included-tree.md) section 6).
- **A binding never changes a constraint.** If the bound project's version does not satisfy it, that is an error (section 6), unless an override accepts it.

### Root bindings

A root binding replaces the workspace binding for one IRI throughout one root's closure. It is `{root, iri, origin}`, plus `kind` for a path origin, with every rule of a binding above.

- **Unique by (`root`, `iri`).** `root` must be a listed root (`unknown-root`).
- **The effective binding** of an IRI in a root's closure is its root binding if there is one, otherwise the workspace binding. A root binding may exist with no workspace binding for its IRI.
- **The scope is the closure, not the directory.** If root A uses root B's directory as a live package, B's root bindings do not apply in A's closure; only A's do.
- **One instance per IRI per closure** still holds. Two roots record different packages for an IRI only where a root binding, or a root selection (section 4), makes them differ.
- **A root binding that nothing in its root's closure uses** is an error (`unused-root-binding`, section 6), as an unused override is.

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
- **An override that makes no usage overridden, in any closure, is an error** (`unused-override`, section 6). An override scopes itself: it applies only in the closures where its owner, usage and accepted version all match.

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
  - `origin`: a resolved origin ([lock.md](lock.md) section 4): a path, a Git commit or an archive;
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

Resolution reads the sources file, the selected descriptions, and the projects they name, and either writes a lock ([lock.md](lock.md)) or fails. **No lock is written when it fails.**

**Selected roots.** A resolution resolves some of the listed roots, or all of them; a full resolution selects every root. The sources file and every selected description are checked as a whole whatever the selection. The walk and the later steps run for each selected root, over its effective bindings and effective selection, and give it one closure. The lock is written only if every selected root resolves without errors, and then only their closures change ([lock.md](lock.md) section 7).

**For each distinct effective selection**, resolution:

1. **Checks the description.** It must exist (`provider-set-missing`) and be readable (`unreadable-provider-set`), its bytes must hash to the selected `sha256` (`provider-set-sha256-mismatch`), and it must follow `provider-set-v1` (`invalid-provider-set`).
2. **Checks every entry, used or not.** The content at its origin must be obtainable and hold a project (`provider-set-content-unavailable`), with a valid `.project.json` (`provider-set-content-invalid`). Its included tree must then be readable and pass [included-tree.md](included-tree.md) (`provider-set-content-unavailable`): content with a tree error has no digest. It must have the declared digest and version (`provider-set-content-mismatch`). Every usage inside it must name an IRI the set provides (`provider-set-not-closed`).
3. **Refuses an IRI from two places.** For each listed root, a workspace binding or one of the root's root bindings for an IRI that the root's effective selection provides is `ambiguous-iri`, used or not.
4. **Records provided packages without usages.** Each is a captured package with `source: "providerSet"` and the entry's origin, version and digest. Its usages are not recorded or followed: the set is one unit, and cycles inside it are not package cycles. Step 2 makes this safe, because nothing inside the set can reach a package outside it.
5. **Checks constraints as for any package.** A usage of a provided IRI is checked against the entry's version ([package-identity.md](package-identity.md) section 7).

**Errors and their order.** Resolution stops at the first failing step, in this order:

1. the sources file: `unreadable-sources` when it is missing, is not a regular file or cannot be read, and `invalid-sources` when it does not follow `project-sources-v1`;
2. the provider-set descriptions (step 1 above): the workspace selection first, then root selections in the order of their roots. A selection whose path passes through a symbolic link is `path-through-link`;
3. their entries, in the same order of descriptions and each description's array order (step 2). An entry whose path origin passes through a symbolic link is `path-through-link`;
4. ambiguity (step 3), roots in UTF-8 byte order;
5. the walk from each selected root, roots in UTF-8 byte order, which obtains each package:
   - `invalid-root-manifest`: a root has no `.project.json`, or one that cannot be read or is not valid;
   - `unbound-iri`: a used IRI with no binding and no provider-set entry;
   - `unknown-revision`: a Git tag or branch the repository does not have;
   - `live-package-missing`: a live binding's directory holds no project;
   - `invalid-package-manifest`: a bound package's `.project.json` cannot be read or is not valid;
   - `unavailable-origin`: content the resolver cannot obtain, for example an archive origin (not read yet), a repository it cannot reach, a captured path that holds no project, or captured content whose included tree cannot be read or breaks [included-tree.md](included-tree.md), which is checked after its `.project.json`. Content with a tree error has no digest, so it cannot be captured. An offline run that needs the network fails with `network-required` instead ([modes.md](modes.md) section 6);
   - `path-through-link`: a root, or the path of a live or captured binding, passes through a symbolic link;
   - `resource-limit:maxPackages`: the root's closure would record more than `maxPackages` packages;
6. results: `version-mismatch`, an exact constraint the bound version does not meet, with no override;
7. cycles: `package-cycle`, among packages outside the provider set;
8. unused inputs:
   - `unused-override`: an override that applies in no closure of the lock that would be written, kept closures included;
   - `unused-root-binding`: a root binding of a selected root that nothing in its closure uses.

The step decides the code. Each step runs for every selected root before the next step starts. Within step 5, which problem is met first depends on the order of traversal, which the resolver defines.

- **A selected description is checked once**, however many roots select it.
- **An override for a root that is not selected** can fail a resolution of other roots with `unused-override`, when that root's kept closure does not yet record it. Resolving that root too is the remedy.
- **A full resolution from the same inputs** gives the same lock bytes as before.
- **Differences are reported.** A successful resolution lists each IRI that resolves to different packages in different closures, with the root binding or root selection that causes it (see Diagnostics below).

**Links and limits** ([safety.md](safety.md) sections 4 and 6):

- **A path is checked when it is first resolved,** in the step that resolves it. A missing segment ends the check, and the path is then reported as missing by that step's own code.
- **A `.project.json` over `maxJsonBytes` or `maxJsonDepth`** fails with the code of the step that reads it: `provider-set-content-invalid`, `invalid-root-manifest` or `invalid-package-manifest`. The limit is its cause, as it is for a sources file in `invalid-sources` and a description in `invalid-provider-set`.
- **`maxPackages` counts the packages of one closure,** of every kind, provided packages included. A root's result therefore does not depend on which other roots are selected.

**Diagnostics.** A failure names what a user needs to find its cause, and a successful resolution reports what differs between closures. This section fixes what each one names. How a front end words or displays it is not fixed.

**A path from a root** to a package lists the packages between them: the root uses the first, each uses the next, and the last uses the package. It is empty when the root uses the package itself.

- **It is a shortest path.** Among shortest paths, it is the first when they are compared usage by usage from the root, each usage by its position in its `.project.json`, counting a repeated usage once (lock.md section 5). A breadth-first walk in usage order reaches each package by this path first, but any traversal may be used.
- **No path passes through a provided package**, since its usages are not followed.

**What each failure names**, beyond its code:

- **The step 5 failures that are met while walking** (`unbound-iri`, `unknown-revision`, `live-package-missing`, `invalid-package-manifest`, `unavailable-origin` and `network-required`) name the root, the IRI, and the path to it.
- **`path-through-link`** names the path as written and the segment that is a symbolic link, which is what has to change.
- **`resource-limit:maxPackages`** names the root and the limit.
- **`version-mismatch`** names:
  - **the first failing usage.** This means its root, the owner of its usage list (lock.md section 5), its IRI, its constraint and the bound version. Within a root, step 6 takes trees in UTF-8 byte order of their paths, then captured packages in UTF-8 byte order of their IRIs, each list in usage order. The first failing usage is the first in that order.
  - **the path to the owner of that list**, ending with the owning package. It is empty for the root's own tree. When several live packages own one tree, the path goes to the owner with the shortest path, and the first in UTF-8 byte order of IRI among equals.
  - **the input that chose the bound version.** This is the workspace binding, a root binding, the workspace selection or a root selection.
  - **every usage of that IRI in the closure**, the failing one included, in the same order. Each comes with the owner of its list, the path to that owner, its constraint or its absence, and its result, or that it mismatches. A conflict therefore shows every requirement involved.
- **`package-cycle`** names the root and every package on any cycle, in UTF-8 byte order. It also names one cycle for each strongly connected component that is a cycle: a component of more than one package, or a package that uses itself.
  - **The entry** is the member with the shortest path from the root, and the first in UTF-8 byte order of IRI among equals. The cycle names it and that path.
  - **The way around** lists the packages from the entry: each uses the next, and the last uses the entry. It is as short as possible within the component. Among equals, it is the first when compared usage by usage from the entry, as for a path. A package that uses itself has a way around of one.
  - **The cycles are listed** in UTF-8 byte order of their entries' IRIs.

**The differences report** lists each IRI that two or more closures record as different packages, in UTF-8 byte order.

- **The same package.** Two records are the same package when they have the same `kind`, `source`, `origin`, `version` and `digest`, and the same usages by `resource` and constraint. This is the comparison of lock.md section 8. Results are not compared, since they depend on the versions each closure binds.
- **For each IRI**, the report gives each package recorded, in the order of the first root that records it. With each package come the roots that record it, in UTF-8 byte order, and for each root the input that chose it: the workspace binding, a root binding, the workspace selection or a root selection.
- **A difference always involves a root binding or a root selection** (sections 2 and 4). Roots that use only the workspace's bindings and selection record the same package for an IRI.

## 7. Test vectors

[tests/fixtures/sources/](../../tests/fixtures/sources/) holds valid documents and invalid vectors, each invalid vector with every expected error as a code and a pointer, written by hand. It includes a real description of the standard library of the SysML v2 release `2026-05` (commit `de1070ae8e79c21532b8004fc663d47b35d0e9fa`). The resolution steps and their errors are tested by the `resolution` cases in [tests/fixtures/lock/](../../tests/fixtures/lock/).
