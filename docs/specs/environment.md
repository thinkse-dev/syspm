# Environment

This specification says where syspm materializes a workspace's packages, how a new environment becomes active, how its state is checked against the lock, how runs in one workspace are serialized, and what happens after a run fails or is killed. It uses the lock of [lock.md](lock.md), the operations of [modes.md](modes.md) and the safety rules of [safety.md](safety.md).

Not here:

- the environment output that tools read, and machine-local path projection;
- command and flag names, and whether a command waits for the run lock;
- removing unreferenced objects from the store;
- the supported platforms and file systems.

## 1. Location

**syspm's state in a workspace lives in `.syspm/`, in the workspace directory.**

| Path                     | Holds                                                       |
| ------------------------ | ----------------------------------------------------------- |
| `.syspm/.gitignore`      | `*` and a final LF, so nothing below `.syspm/` is committed |
| `.syspm/run.lock`        | The run lock (section 6). Empty                             |
| `.syspm/env/`            | The environment                                             |
| `.syspm/env/active.json` | The commit file: which generation is active (section 3)     |
| `.syspm/env/<name>/`     | A generation (section 2)                                    |

- **Writing it never changes an included tree.** The workspace directory can only be a package root as a root at `.`, and `.syspm` at a package root is excluded ([included-tree.md](included-tree.md) S5).
- **`.syspm/` is created by the first run that takes the run lock**, and `.gitignore` is written then. syspm never rewrites `.gitignore`, so a user's edit is kept.
- **Every path here is a managed path** ([safety.md](safety.md) section 3). If `.syspm`, `.syspm/env`, `run.lock` or `active.json` is a symbolic link, including a dangling one, the run fails with `managed-path-is-link` and writes nothing.

## 2. Generations

**A generation is one complete environment, written once and never changed.**

```text
.syspm/env/<name>/
  packages/<digest>/          one copy per captured package digest
  lib/<sha256>/<digest>/      one folder per selected provider-set description
```

- **`<name>`** is a positive decimal integer without leading zeros. The first generation in a workspace is `1`; each new one is one more than the highest such name in `.syspm/env/`, whatever kind of entry has it, compared as numbers. Other names do not count.
- **`<digest>`** is the 64 hexadecimal digits of an `included-tree-v1` digest value. **`<sha256>`** is the SHA-256 recorded in a provider-set selection.
- **`packages/` and `lib/` always exist**, even when empty.
- **It holds every listed root's closure in the lock**, whichever roots the run selected. The selection decides what is resolved, not what the environment holds, so an active generation always matches one lock. A listed root with no closure contributes nothing.
- **`packages/`** holds each captured package of those closures that comes from a binding (`source: "binding"`), once per digest. A provided package is only in its library folder. A package that several roots use, or that two IRIs bind to the same content, has one copy.
- **`lib/<sha256>/`** holds every project of that provider-set description, whether a closure uses it or not, and nothing else ([validation.md](validation.md) section 2). Each root that selects the description gets that folder as its library. Identical content under two IRIs of one description has one copy.
- **Live packages are never copied.** A root, a live binding and a local substitution are read in place every time ([freshness.md](freshness.md) section 2). A live tree can change under an active generation at any moment; freshness and the snapshot before a validator run ([validation.md](validation.md) section 3) catch that, not environment state.
- **Copies are real files**, never links to the store, so editing the environment can never change a stored object.

## 3. The commit file

`.syspm/env/active.json` names the active generation:

```json
{
  "format": "syspm-environment-v1",
  "generation": "1"
}
```

- **Both members are required and no others are allowed.** `generation` is a string holding a generation name (section 2).
- **It is written in the fixed form** of [shared-formats.md](shared-formats.md) section 7, and atomically ([safety.md](safety.md) section 3). Replacing it is the only step that changes which environment is active.
- **It records nothing about the lock.** Whether a generation matches the lock is decided by content (section 5). The lock's text also changes with things no copy depends on, such as a live package's version.
- **A later format** may add members for the environment output tools read. It gets a new identifier.

## 4. Materializing and activating

**A use materializes and activates after obtaining and verifying** ([modes.md](modes.md) section 3). In every mode, a use that succeeds leaves a new active generation. Locked mode never writes the lock, but it writes the environment, which is what a use is for.

Steps, in order. The first failure stops the run.

1. **Obtain and verify** the captured packages of every listed root's closure, and every project of each provider-set description those closures select, as [modes.md](modes.md) section 7 says for captured packages. A description must still have the recorded SHA-256 (`provider-set-missing`, `provider-set-sha256-mismatch`); each of its entries is obtained by its origin and verified against its digest.
2. **Create the generation directory** under its new name with an exclusive `mkdir`. It is the staging directory of [safety.md](safety.md) section 5, and starts empty.
3. **Write each copy** from its verified object, as [safety.md](safety.md) section 5 requires: only a tree that passes [included-tree.md](included-tree.md), each file created exclusively without following links, no execute permission.
4. **Verify each copy again** after writing: its included tree must give its digest. A difference is `object-content-changed` for the package or provided project it copies, and the generation is not activated.
5. **Activate:** replace `active.json` atomically with one naming the new generation.
6. **Remove** every other entry in `.syspm/env/`: the generation that was active, and any leftover (section 7).

- **Nothing is reused.** Every use writes a new generation, even when the active one already matches. A validator run is a use, so its environment is written fresh ([validation.md](validation.md) section 3).
- **Before step 5, the previous generation stays active.** A failure or a kill leaves it as it was, and the new generation is a leftover.
- **After step 5, the new generation is active.** A failure in step 6 leaves leftovers, never a missing environment.
- **Resolve, update and check never materialize.** After a resolve that changes the lock, the active generation may no longer match it; environment state says so.

## 5. Environment state

**Environment state asks whether the active generation holds what the lock says.** It is the third check of [freshness.md](freshness.md) section 1, and is never combined with freshness or verification. It reads the lock, `active.json` and the active generation. It reads no store, origin or live package, and contacts no network.

**Expected content:** the copies section 2 lists for every listed root's closure in the lock.

| Result    | When                                                                                                                                                                        |
| --------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `absent`  | There is no `active.json`                                                                                                                                                   |
| `invalid` | `.syspm`, `.syspm/env`, `active.json` or the generation it names is a symbolic link; `active.json` does not follow section 3; or the generation it names is not a directory |
| `matches` | The generation holds every expected copy, with its digest, and nothing else                                                                                                 |
| `differs` | Otherwise, with the changes below                                                                                                                                           |

| Change         | When                                                                                                                                  |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `copy-missing` | An expected copy is not there                                                                                                         |
| `copy-changed` | An expected copy is there, but its included tree gives another digest, or has errors ([included-tree.md](included-tree.md) section 1) |
| `copy-extra`   | An entry of the generation that is no expected copy: a package, a library folder or a project in one, or any other entry              |

- **Each change names its path** inside the generation, such as `packages/<digest>` or `lib/<sha256>/<digest>`, and changes are listed in the UTF-8 byte order of their paths.
- **A missing or extra entry is named once, at its highest level.** A missing `lib/` is one `copy-missing lib`, and an extra library folder is one `copy-extra lib/<sha256>`; nothing below them is reported.
- **An added, removed or edited file inside a copy** is `copy-changed` for that copy, not `copy-extra`.
- **Live packages are not checked** (section 2). Editing one leaves the result as it was.
- **Without a lock, or with an invalid one**, environment state is not computed; the lock's own result ([modes.md](modes.md) section 4) is reported.
- **Check does not report environment state.** It stays a check of freshness and verification ([modes.md](modes.md) section 2). Environment state is its own operation; whether a command shows it is left to the command.

## 6. The run lock

**Runs that write in one workspace are serialized** by an advisory lock on `.syspm/run.lock` ([safety.md](safety.md) section 9).

- **Resolve, use and update take it** before they read the lock, and hold it until the run ends. Check takes none: every file it reads is replaced atomically, so it never sees a partial one.
- **`run.lock` is created if it is absent**, without following links, and never removed. Its content is not read.
- **A second run fails at once** with `workspace-busy` (exit 1) and writes nothing. It never interleaves with the first. Waiting instead is left to the command.
- **The lock ends with the process.** A killed run never leaves the workspace locked.
- **The object store needs no lock.** It is shared between workspaces, and an object is renamed into place only after verification; a run that loses a race verifies the object that won.

## 7. Recovery

**A run that fails or is killed leaves the last good lock, store and environment**, plus leftovers: a generation that was never activated, a temporary commit file, or the generation an activation replaced.

- **Leftovers are removed by the next run that takes the run lock**, right after taking it. Everything in `.syspm/env/` except `active.json` and the generation it names is removed, and each removed entry is reported with the warning `environment-cleaned <name>`, in the UTF-8 byte order of the names.
- **Removal never follows links.** A leftover that is a symbolic link is unlinked; its target is not touched.
- **If `active.json` is `invalid`, nothing is removed** at the start. A use then writes a new generation, and step 6 of section 4 removes the rest, with the same warning for each removed entry.
- **The store keeps any object a failed run wrote.** It is content-addressed, so it is harmless, and no lock refers to it ([modes.md](modes.md) section 3).

## 8. Tools that write inside a copy

A copy is checked by content. A tool that writes beside its sources inside a generation, such as a compiler leaving a cache folder in a copied package, makes that copy `copy-changed`, and during a validator run fails it with `inputs-changed-during-run` ([validation.md](validation.md) section 3). The same holds for a live package: anything written inside its directory is a member ([included-tree.md](included-tree.md) S6), so it changes the package's content. Keep installed and generated output outside every project.

## 9. Codes

| Code                                                                                               | Meaning                                                                                                         | Section |
| -------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ------- |
| `workspace-busy`                                                                                   | Another run holds the run lock                                                                                  | 6       |
| `absent`, `invalid`, `matches`, `differs`                                                          | Environment state                                                                                               | 5       |
| `copy-missing`, `copy-changed`, `copy-extra`                                                       | Changes of a `differs` result                                                                                   | 5       |
| `environment-cleaned`                                                                              | Warning: a leftover was removed                                                                                 | 7       |
| `managed-path-is-link`                                                                             | Existing code ([safety.md](safety.md) section 11)                                                               | 1       |
| `object-missing`, `object-content-changed`, `provider-set-missing`, `provider-set-sha256-mismatch` | Existing codes for obtaining and verifying ([modes.md](modes.md) section 7, [sources.md](sources.md) section 6) | 4       |

## 10. Test vectors

[tests/fixtures/environment/](../../tests/fixtures/environment/) holds cases built on the base workspace of the [freshness vectors](../../tests/fixtures/freshness/): the generation a use writes (sections 1 to 4), recovery from leftovers (section 7), the links section 1 refuses, and environment state (section 5). Every expected result was written by hand.

Limits of the vectors:

- They start after step 1 of section 4. Obtaining and verifying are [modes.md](modes.md) section 7, with its own vectors.
- The run lock and interrupted runs cannot be vectors. An implementation tests them with two processes and with injected failures at each step of section 4.
- Permissions are not checked: the expected listings give content, not modes. An implementation tests that no copy has execute permission ([safety.md](safety.md) section 5).
