# Architecture

This document records what is **decided** today and what is **planned or
deferred**. Anything not listed under "Design rules" should be treated as open.

## Purpose and scope

`syspm` is a standalone, open-source package manager for SysML v2 and KerML
projects that puts security and integrity first. A project's dependencies are
identified exactly, verified by their content, and restored without running
code that a package contains or refers to. Reproducible, verifiable model
baselines follow from this, including in offline and restricted environments
and in monorepo workspaces that hold many projects. syspm is independent of
any modeling environment: it works on the standard project files that modeling
tools read and write.

In scope (eventually): reading and validating standard project metadata,
resolving and locking project dependencies, fetching and caching packages, and
reading and writing standard interchange archives (KPAR).

Out of scope: SysML and KerML semantic analysis and validation (left to
modeling tools, which syspm can hand a prepared environment to), general task
orchestration, and model editing.

## System context

```text
user / CI ──▶ syspm (CLI) ──▶ syspm-core ──▶ project files on disk
                                  │           (.project.json, .meta.json)
                                  └──(planned)──▶ package sources: local paths, Git, archives
modeling tools read and write the same standard files
```

Only local files are read today, and only `.project.json`. Everything marked
"planned" is on the [roadmap](roadmap.md), not implemented.

## Design rules

- **Language:** Rust, Cargo workspace, edition 2024, pinned toolchain
  (`rust-toolchain.toml`).
- **Executable:** a single CLI binary named `syspm`, with argument parsing via
  `clap` (derive).
- **Crate split:** `syspm-cli` (user interface) and `syspm-core` (reusable
  library). A library lets editor integrations and other tools use the same
  behavior as the CLI, without parsing its output.
- **Authoritative manifest:** the standard KerML `.project.json` file. syspm
  does not invent a replacement for it, so a project stays usable by every tool
  that reads the standard.
- **Standard metadata:** `.meta.json` is part of the standard interchange
  format, and is read and written as the standard defines.
- **No implicit execution:** reading, resolving, fetching and restoring a
  package never run code that the package, its origin or a shared file
  selects. Validation runs only a tool the user chose.
- **No task runner:** task scheduling, caching and affected-work execution are
  left to external tools. syspm can report which projects a change affects,
  but it does not run work.

## Crates and dependency direction

```text
syspm-cli  ──depends on──▶  syspm-core
(binary: syspm)             (library)
```

`syspm-core` must never depend on `syspm-cli`.

### `syspm-cli` (package `syspm`)

- Parses arguments, dispatches commands, formats user-facing output, and maps
  errors to exit codes.
- Holds no package-management logic of its own. A command is a thin function
  that calls into `syspm-core` and prints the result.
- Exit codes: `0` success, `1` command failure (including "not implemented
  yet"), `2` usage error (emitted by `clap`).
- Results go to stdout. Stderr is for execution failures.

`inspect [PATH]` finds the project at or above `PATH` (default: the current
directory) and prints its manifest, its metadata, its model files and every
validation finding. It exits `0` when there are no errors (warnings are
allowed), and `1` on an error finding or a `.meta.json` that can't be read.
When `.meta.json` can't be read, or some directories can't be listed, it still
prints what it could find and marks those parts as partial.

`init [PATH]` creates a `.project.json` in `PATH` (default: the current
directory) with a name (`--name`, default: the directory's name) and a version
(`--version`, default: `0.1.0`). It never overwrites anything already named
`.project.json`, even a broken symbolic link, and it creates no `.meta.json`.

`install` and `update` exit `1` with "not implemented yet".

The package is named `syspm` so that `cargo run -p syspm` and the binary name
match; the directory is `crates/syspm-cli` to make its role explicit.

### `syspm-core`

- Reusable library for any front end: the CLI, editor integrations, or other
  tools.
- Exposes typed errors (`thiserror`, for example `ReadManifestError`) rather
  than printing; the CLI adds context and reports them with `anyhow`.
- Reads every Table 12 property of `.project.json` (`read_manifest`) and every
  Table 13 property of `.meta.json` (`read_metadata`), checking JSON structure
  and types only. Properties the schema doesn't define are kept
  (`additional_properties`). Both readers apply the JSON limits of
  [specs/safety.md](specs/safety.md) section 6 (`JsonLimits`) before parsing.
  A file over `maxJsonBytes` is refused without being read in full, and nesting
  deeper than `maxJsonDepth` is refused before `serde_json` sees it.
  `inspect_project` uses the default limits.
- Validates both files against the spec and the files on disk
  (`validate_manifest`, `validate_metadata`). It reports every problem at once
  as a `Diagnostic` with a stable rule identifier and a severity, and verifies
  `SHA256` checksums. Other checksum algorithms are reported as not verified.
- Finds the project root from any path inside the project
  (`find_project_root`), and lists its `.sysml` and `.kerml` files in a stable
  order (`list_model_files`, or `scan_model_files` to carry on past unreadable
  directories).
- Reads the shared resolution formats (`parse_json`, `read_document`) and
  checks their values (`check_path`, `check_url`, `check_commit`,
  `check_sha256`), following [specs/shared-formats.md](specs/shared-formats.md).
- Reads and checks the sources file and provider-set descriptions
  (`read_sources`, `read_provider_set`, and `read_sources_file` and
  `read_provider_set_file` for a regular file), following
  [specs/sources.md](specs/sources.md). It reports every error as a code and a
  JSON Pointer. It also decides whether a constraint is exact
  (`is_exact_constraint`). No command reads the sources file yet.
- Reads a lock (`read_lock`, and `read_lock_file` for a regular file) and
  checks it in the three stages of [specs/lock.md](specs/lock.md) section 8:
  the reading rules, the schema, and the consistency rules. Consistency runs
  the record rules on every closure, then the graph rules (unknown packages,
  results, overrides, reachability and cycles), then the closure rules, which
  compare closures that record the same tree, binding or selection. Each stage
  runs only if the one before found nothing wrong, so the graph rules see only
  whole records. `write_lock` gives a lock's fixed text (lock.md section 9),
  with its arrays sorted whatever order they are held in. It uses `write_json`,
  which writes any document in the fixed form of shared-formats.md section 7.
  A `Lock` comes only from `read_lock` or from a `Resolution` (`Lock::from`),
  so `write_lock` never writes a lock that `read_lock` would refuse.
- Reads and writes a workspace's `.project-lock.json`. `read_lock_in` finds it
  absent, unsupported (an unknown `format`), invalid or valid, the states of
  [specs/modes.md](specs/modes.md) section 4. `write_lock_file` writes it only
  if its text changed. The text goes to a temporary file in the workspace,
  which is flushed, given mode `0644` on Unix and renamed into place, so a
  reader never sees part of a lock. A link at the lock path, even a dangling
  one, is refused by both (`managed-path-is-link`), so nothing is read or
  written through it ([specs/safety.md](specs/safety.md) section 3).
- Resolves every listed root of a workspace into one closure per root
  (`resolve`), following [specs/sources.md](specs/sources.md) section 6. A
  closure holds the trees and packages the root reaches, each usage's result
  under exact constraints, and the bindings, overrides and provider set it
  used. Only local path bindings are walked, and each captured one records
  the `included-tree-v1` digest of its content. Git and archive origins fail
  with `unavailable-origin` until fetching exists, and provider-set entries
  are checked by digest and version. Package cycles, unused overrides and
  unused root bindings are refused.
- Resolves against a kept lock, inside the crate, for the operations
  ([specs/modes.md](specs/modes.md) section 5). A captured package whose
  effective binding equals one the lock records for its IRI keeps the recorded
  package, and its origin isn't read, so a pinned Git package resolves without
  Git. A provider-set selection the lock records doesn't have its entries
  checked again. Only the selected roots are walked, and the other listed roots
  keep their closures. Unused overrides are counted over every closure, kept
  ones included. Offline, a Git or archive binding that isn't pinned is
  `network-required`.
- Treats a package cycle as a cycle of usages between packages. Resolution
  reads only the usages in each `.project.json`, never model files, so imports
  between model files, cyclic or not, never make one.
- Checks every selection, entry path, root and binding path one segment at a
  time without following links ([specs/safety.md](specs/safety.md) section 4).
  A link in any segment is `path-through-link`, even one whose target is inside
  the workspace. The check uses `lstat` and then reads, so it guards against
  what the workspace contains, not against another process changing it in
  between. `resolve` takes `ResolveLimits`: the JSON limits for every file it
  reads, and `maxPackages`, which caps the packages of each closure on its own,
  provided ones included. So one root's result doesn't depend on which other
  roots are resolved.
- Reports what a user needs to find the cause of a failed resolution, following
  the Diagnostics part of [specs/sources.md](specs/sources.md) section 6. A
  failure found while walking or checking results names the packages between
  the root and the failure. A version mismatch also names what chose the bound
  version and every usage of the IRI in the closure. A package cycle names one
  cycle for each group of packages on a cycle, with the path to where the root
  enters it. A successful resolution lists each IRI whose package differs
  between closures, with the root binding or root selection behind each root's
  package.
- `read_included_tree` reads a package's included tree from a directory
  ([specs/included-tree.md](specs/included-tree.md)). It walks the tree
  without following links, applies selection policy `default-v1`, refuses
  symbolic links and special entries among the selected entries, checks the
  paths `.meta.json` records against what selection excluded, checks member
  paths, and only then hashes each member, streaming its bytes. The result is
  the members in canonical order, the excluded entries (each where the walk
  stopped, with its rule), the portability warnings and the `included-tree-v1`
  digest. A tree with any error has no members, and every error is reported.
  The steps are also public: `check_member_paths` for section 3, and
  `tree_manifest` and `tree_digest` for section 5. Git trees and ZIP archives
  are not read yet.
- `capture` copies a package's included tree into the object store, and
  `verify_object` reports a stored object as verified, missing, changed or
  invalid. Each object is a directory, `<store>/sha256/<hex>/`, that holds the
  members at their canonical paths. A capture checks that the source has the
  digest, writes the tree into a staging directory in `sha256/`, and renames it
  into place only if the copy has the digest
  ([specs/safety.md](specs/safety.md) sections 3, 5 and 9). An existing object is verified and never replaced, and one that
  changed is `object-content-changed` ([specs/modes.md](specs/modes.md)
  section 7). If another run's object appears first, that object is verified
  instead. `sha256/` and each object are refused if they are links
  (`managed-path-is-link`). The store directory itself isn't checked, because
  on macOS every temporary directory is under the link `/var`. `capture`
  returns whether it wrote the object, which the operations report.
- `copy_object` copies a stored object into a destination that is absent or
  empty. It reads the object first, and writes nothing if the object is missing
  (`object-missing`), has changed or has tree errors
  (`object-content-changed`). Nothing calls it yet.
- `capture` and `copy_object` both write trees with the crate's tree writer
  ([specs/safety.md](specs/safety.md) section 5). The staging directory must be
  absent or empty (`staging-not-empty`), and a link there is
  `managed-path-is-link`. Its parent isn't created. Each member file is created
  new, never through a link, with mode `0644` on Unix. The copy is then read
  again and must have the tree's digest. On a failure, whatever was written
  stays for the caller to remove.
- `check_freshness` checks a lock against the workspace
  ([specs/freshness.md](specs/freshness.md) sections 3, 4 and 6). It doesn't
  run `resolve`. It recomputes each closure's inputs from the current sources
  file and the manifests of the roots and live packages, never reads captured
  content, and contacts no network. Each listed root is fresh, missing, or
  stale with the changes that explain it. Changes that belong to no closure
  (`root-removed`, `unrecorded-override`, `unrecorded-root-binding`) are
  reported for the lock as a whole. The first input that can't be read is an
  error, with the code `resolve` gives the same failure. With no lock, every
  root is missing.
- `verify_captured` verifies each captured and provided package of a lock
  ([specs/freshness.md](specs/freshness.md) section 5). The stored object is
  verified, changed (with whether its version changed too), missing or
  invalid. A path source is unchanged, changed, missing or invalid. Git and
  archive origins are immutable and never read again. An object or source that
  several closures share is read once, unless they record different digests
  for it. It never changes the lock.
- `labels` gives the `mutable` labels of
  [specs/freshness.md](specs/freshness.md) section 8 from the sources file,
  for each listed root and each live binding. `local-substitution` labels wait
  for machine-local settings.
- `resolve_lock`, `use_lock`, `check_lock` and `update_lock` are the four
  operations of [specs/modes.md](specs/modes.md). Each runs for a selection of
  the listed roots in one of the four modes (`RunOptions`, `Mode`), and ends in
  a `Report` (what was written, warnings, labels and update's preview) or one
  `OperationError` with its code. No command calls them yet.
  - All four check in the same order. Update in locked mode is a usage error.
    Then the lock is read, then the selection is checked, then freshness. So
    the lock's own outcome comes before anything else is read.
  - Resolve leaves a lock alone if it is fresh for the selection, and refuses
    to resolve in locked mode. Otherwise it resolves again minimally, or from
    scratch when the lock is missing or invalid. It captures every captured
    path package it read before it writes the lock.
  - Use resolves in the same way, then obtains and verifies the captured and
    provided packages of the selected closures. A missing object is captured
    again from an unchanged path source. A changed or missing source is a
    warning if the stored object is verified. A missing Git object can't be
    fetched yet, so it is `object-missing`, or `network-required` offline.
  - Check only reports, and does the same in every mode.
  - Update unpins its targets and resolves the selected roots, plus every
    closure that records a binding of a target. It leaves alone a root that
    isn't selected and holds the target with its own root binding. Its preview
    lists each change of `digest`, `origin` or `version`.
- Uses **Unicode 18.0.0** for NFC, case folding and unassigned code points, as
  [specs/included-tree.md](specs/included-tree.md) section 3 requires an
  implementation to document. The data comes from `unicode-normalization`
  0.1.26, `unicode-properties` 0.1.5 and `unicase` 2.10.0. A test checks that
  the first two report this version. `unicase` has no version constant, so a
  test checks a fold that is new in 18.0 instead. Updating any of the three
  crates means updating this line.

New abstractions are added to `syspm-core` when a concrete command needs them,
not in anticipation.

## Project files

| File                    | Status                                         | Owner                 | Purpose                                                                                                                           |
| ----------------------- | ---------------------------------------------- | --------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| `.project.json`         | Standard, read                                 | User / modeling tools | Project identity and declared dependencies (`usage`)                                                                              |
| `.meta.json`            | Standard, read                                 | Tools                 | Standard interchange metadata                                                                                                     |
| `.project-sources.json` | **Specified, read by the library**             | User                  | Shared resolution intent: which projects are roots, where each package comes from, and the selected standard-library provider set |
| `.project-lock.json`    | **Specified, read and written by the library** | Package manager       | Exact, deterministic result of resolution, pinning the bytes of every package. Not hand-edited                                    |
| `syspm.toml`            | **Proposed, optional**                         | User                  | syspm-specific settings only (for example cache settings). Must never duplicate or override what `.project.json` declares         |

How `.project.json` and `.meta.json` are found, read and validated is
specified in [specs/project-metadata.md](specs/project-metadata.md). What
identifies a package, how versions and constraints are read, and which data
syspm owns is specified in [specs/package-identity.md](specs/package-identity.md).
Which files make up a package's content, and its content digest
(`included-tree-v1`), are specified in
[specs/included-tree.md](specs/included-tree.md). Root `syspm.toml` and the
shared resolution files are not part of that content.

The sources and lock files use tool-neutral formats, so that another tool can
read them and reproduce a result. The rules all of them follow (JSON reading,
values, the exact text written and error reporting) are specified in
[specs/shared-formats.md](specs/shared-formats.md). The sources file and
provider-set descriptions, and how resolution uses them, are specified in
[specs/sources.md](specs/sources.md). The lock is specified in
[specs/lock.md](specs/lock.md), and when a lock is fresh in
[specs/freshness.md](specs/freshness.md). What each lock and network mode does
is specified in [specs/modes.md](specs/modes.md), and the safety rules for
execution, managed paths, links, resource limits, URLs and output in
[specs/safety.md](specs/safety.md). Where the environment is written, how it
becomes active, how runs are serialized and how a failed run is recovered are
specified in [specs/environment.md](specs/environment.md), which nothing
implements yet. How `syspm validate` hands a locked
root to a model validator the user configures is specified in
[specs/validation.md](specs/validation.md). `syspm.toml` holds nothing
another tool would need to reproduce a result.

## Planned package-management architecture

Future work is expected to separate:

1. **Project discovery and metadata:** find and read `.project.json` and
   `.meta.json`, and validate them.
2. **Resolution:** turn declared usages into a concrete set of packages, with
   one closure per root project.
3. **Locking:** record the resolution, including a content digest of each
   package, in a tool-neutral lock file.
4. **Sources and fetching:** local paths, then Git, then archives.
5. **Store and cache:** integrity-verified, content-addressed package storage.
6. **Archives:** KPAR reading and writing.

| Area                                               | Owner                                                                          |
| -------------------------------------------------- | ------------------------------------------------------------------------------ |
| CLI user interaction                               | `syspm-cli`                                                                    |
| Interchange metadata and future KPAR handling      | `syspm-core`                                                                   |
| Package source resolution and version constraints  | `syspm-core` (`resolve`, `resolve_lock`, `update_lock`), path bindings for now |
| Integrity verification and content-addressed cache | `syspm-core` (`capture`, `verify_captured`), local objects for now             |
| Task scheduling, caching and affected work         | External tools                                                                 |
| SysML semantic analysis and validation             | External modeling tools                                                        |
| Model repository and search                        | Separate future registry project                                               |

These may become modules of `syspm-core` or separate crates; that decision is
deferred until there is code to split.

### Guiding principles

1. A distributable model project is distinct from the SysML namespaces
   declared in its source files.
2. Project dependencies come from the standard project usage declarations.
   References between model elements need semantic analysis, which syspm does
   not do.
3. The lock file and shared source bindings use documented, tool-neutral
   formats; the cache is implementation-specific. None of them replaces the
   interchange standard.
4. Two versions that export the same SysML qualified names are not assumed to
   load together in one model context.
5. KPAR interoperability is not claimed until it has been checked against
   normative fixtures and at least one independent implementation.
6. The first version uses no database and no background service.

### Delivery order

Releases, their order, and their exit checks are in [roadmap.md](roadmap.md).

## Known constraints

- Validation checks what the spec lists, not full conformance to the
  interchange schema, and not that `index` names match the elements in each
  file.
- Of the checksum algorithms the standard allows, only `SHA256` is verified.
- No network access, background service, or database is used.
- The only supported toolchain is the pinned one (see
  [CONTRIBUTING.md](../CONTRIBUTING.md)).

## Deliberately deferred decisions

These are **open** and must not be treated as designed:

- Mapping between packages and SysML and KerML namespaces.
- Version constraint semantics beyond exact equality, and the resolution
  algorithm.
- Registry sources, protocol and hosting.
- The `syspm.toml` format.
- Cache layout.
- Whether `syspm-core` is split into further crates.

Also deferred: a remote registry, a web UI, a full semantic model parser,
editor plugins, a task runner, semantic interface diffing, package signing,
and automatic dependency inference.
