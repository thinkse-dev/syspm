# Validation

This specification says how `syspm validate` runs a model validator on one root of a locked workspace: which inputs it gives the validator, what it checks before and after the run, who may name the executable, how the run is bounded, how its result is read, and what record it leaves. It uses the lock of [lock.md](lock.md), the modes of [modes.md](modes.md) and the safety rules of [safety.md](safety.md).

Not here:

- where environment output is written, and how staging and recovery work ([environment.md](environment.md));
- whether records are kept, where, and how they are named; the final report format;
- baselines built from records;
- workspace requirements such as asking for strict mode or a validator digest;
- process control on Windows;
- sandboxing the validator.

## 1. The command

**`syspm validate` runs the configured model validator for one root.** It is the only operation that runs a validator. Resolve, use, check and update never do ([modes.md](modes.md) section 2).

- It works in every mode. syspm itself makes no network request for it beyond what a use does.
- **The validator is not sandboxed.** syspm controls what it is given, its environment variables, its time and its output, and verifies its inputs afterwards. What else the validator reads, writes or connects to is not controlled. That is a stated limit, not a guarantee.

**Steps, in order.** The first failure stops the run, and every outcome is recorded (section 8).

1. **Authority:** a validator is configured, exists and has its configured digest (section 5).
2. **Use, up to materializing:** the lock is read, resolved if needed and allowed, and every captured package obtained and verified, as for any use ([modes.md](modes.md) section 3, steps 1 to 5).
3. **Provider set:** the root's closure must select one (section 3).
4. **The invocation** for the root (section 2).
5. **The environment:** the use materializes and activates a new generation, written fresh and verified (section 3; [modes.md](modes.md) section 3, step 6).
6. **The export check** (section 4).
7. **The snapshot** of every input (section 3).
8. **The run** (section 5).
9. **Verification after the run** (section 3).
10. **Classification** of the result (section 6).

## 2. From the lock to an invocation

**One invocation per root.** It loads the root's closure ([lock.md](lock.md) section 1): every package it records, reachable from the root through the usages it records. A live package's usages are read from its tree; a captured package's are recorded in the closure; a provided package's are not followed ([sources.md](sources.md) section 6). A root with no closure in the lock is `unknown-root`. Other closures are never read.

**Files** are found in each tree as model files are found in a project ([project-metadata.md](project-metadata.md) section 3.3):

- `.sysml` and `.kerml` files, matched case-sensitively;
- hidden directories, symbolic links and nested project roots are skipped; hidden files with a model extension are kept;
- each tree's files are sorted by their UTF-8 bytes.

**Where each tree is read from:**

| Tree           | Read from                                                                                                                                                                                  |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| The root       | Its directory in the workspace                                                                                                                                                             |
| A live package | Its path, in place. It must still hold a project (`live-package-missing`).                                                                                                                 |
| A captured one | A copy of its stored object, verified first (`object-missing`, `object-content-changed`, as in [modes.md](modes.md) section 7), in the environment's package folder under its digest value |
| A provided one | A copy of its stored object, verified the same way, in the environment's library folder under its digest value. It is never in the file list.                                              |

**The library folder holds every project of the provider-set description the root's closure selects, and nothing else.** The description must still have the recorded SHA-256 (`provider-set-missing`, `provider-set-sha256-mismatch`). The whole set is given, not only the provided packages the root declares: models use the standard library without declaring it, and KerML's implicit specializations need the kernel libraries anyway. The description is the declared choice of providers. Identical content under two IRIs shares one copy.

**Order:** the root's files, then each package in UTF-8 byte order of its IRI, each with its files in discovery order.

**Paths.** The validator runs with the workspace directory as its working directory, and every path it is given is relative to it. Each file maps back to an **owner** (the root path or the package IRI) and a **member** (the path inside that tree). Findings are reported by owner and member, never by environment path.

**The environment** is the generation the run's use activates ([environment.md](environment.md) section 2). Its package folder is the generation's `packages/`, and the root's library folder is `lib/<sha256>/`, named by the SHA-256 of the provider-set selection in the root's closure. Writing it never changes the included tree of any root or live package. The test vectors place the environment at `.syspm/env`, without a generation; an implementation maps the paths.

## 3. Before and after the run

**A provider set is required.** A root whose closure selects no provider set is refused with `provider-set-required`, before anything is written. Resolution and the other operations still accept a workspace without one. Without a library, a non-strict validator run can pass with only warnings.

**Declared requirements are checked by resolution and nothing else is added.** A standard-library usage whose exact version differs from the selected set's is `version-mismatch`; one the set does not provide is `unbound-iri` ([sources.md](sources.md) section 6). `.meta.json` `metamodel` is not checked ([package-identity.md](package-identity.md) section 7).

**The environment is written fresh for each run.** The run's use writes a new generation and activates it ([environment.md](environment.md) section 4); a managed path that is a symbolic link is `managed-path-is-link`. It is written as [safety.md](safety.md) section 5 requires: only verified copies, without execute permission, into an empty directory. Each copy is verified again after writing. Nothing is reused between runs.

**The snapshot.** Before the validator starts, the `included-tree-v1` digest of every input is recorded: each library copy, each captured copy, each live package and the root.

**Verification after the run.** After the validator exits, every input is verified again, and so is the executable (section 5). If anything differs, the run fails with `inputs-changed-during-run`, naming each changed owner (or `validator`). The result is discarded and reported as a failure of the run, never as findings.

- Verification after the run is on by default. The setting `verifyAfterRun: false` turns it off, and the record says so.
- Verification before the run cannot be turned off.

## 4. Export check

**Before the validator runs, the names each loaded tree declares are compared.** A tree's names are the keys of its `.meta.json` `index` ([package-identity.md](package-identity.md) section 6), compared exactly as JSON strings, with no case folding. Model files are never parsed for names.

- **Compared together:** every provided project in the library folder, the root, and every package in the root's closure, whether or not anything references them.
- **`shadowed-library-namespace`:** a name declared by a provided project and by the root or a package. The run is refused.
- **`duplicate-export`:** any other name declared by more than one tree, including identical content bound under two IRIs. The run is refused.
- **`exports-unknown`:** a tree with no `.meta.json`, an unreadable one, or one without an `index` object. This is a warning naming the owner; it never means "declares nothing". The run proceeds, and the record lists the warning.

**Reporting.** Each error is `[code, name, owners]`, with owners in UTF-8 byte order. Errors are sorted by the UTF-8 bytes of the name; the run's code is the first error's.

**Not checked here:** that an `index` matches the files, and imports from a library the set does not provide. Both need a model parser; the validator reports them.

## 5. Running the validator

**Authority.** The executable comes only from user or machine configuration, as an absolute path and its SHA-256. Workspace files, the lock, sources files, provider-set descriptions and packages cannot name, enable or replace it.

| Code                        | When                                                         |
| --------------------------- | ------------------------------------------------------------ |
| `validator-not-configured`  | No path or no digest is configured                           |
| `validator-missing`         | The path is not absolute, or no file is there                |
| `validator-digest-mismatch` | The file's SHA-256 is not the configured one, before the run |

The executable is hashed again after the run (section 3).

**Its environment.** The process starts with an empty environment, then gets exactly the variables its adapter defines (section 9). It gets its own home directory, empty and created for each run, and its cache directory. **Both are user-level state, outside the workspace:** inside a root, the validator's own writes would change that root's included tree and fail verification after the run.

**Strict by default.** The validator runs in its strictest mode unless the setting `strict: false` is given. The record states the mode. Some outcomes differ only by mode: a shadowed library name, an import from a library the set does not provide, and a run with an empty library pass a non-strict run of the pinned validator with warnings.

**The cache** belongs to the validator. It is kept between runs, in syspm's user-level state, in a directory named by the validator's SHA-256 and the provider set's SHA-256. `freshCache: true` uses a new, empty one. syspm does not verify the cache's content; it affects speed, not results.

**Process control.**

- The validator gets its own process group.
- At the timeout, or when the run is cancelled, the whole group is sent a termination signal, then killed after a grace period: `validator-timeout`, `validator-cancelled`.
- Standard output over `maxValidatorOutputBytes` stops the group, as `resource-limit:maxValidatorOutputBytes` ([safety.md](safety.md) section 6).
- Standard error is kept up to `maxValidatorStderrBytes` and then truncated with a marker. That is never a failure on its own.

**Settings.** All come from user or machine configuration; nothing in a workspace sets them.

| Setting                   | Default | Meaning                                                            |
| ------------------------- | ------- | ------------------------------------------------------------------ |
| `validator.path`          | None    | Absolute path of the executable                                    |
| `validator.sha256`        | None    | Its SHA-256                                                        |
| `strict`                  | `true`  | Run in the validator's strict mode                                 |
| `verifyAfterRun`          | `true`  | Verify every input after the run (section 3)                       |
| `freshCache`              | `false` | Use a new, empty cache                                             |
| `timeoutSeconds`          | 600     | Time before the run is stopped. A safety bound, not a measurement. |
| `graceSeconds`            | 5       | Time between the termination signal and the kill                   |
| `maxValidatorOutputBytes` | 16 MiB  | Standard output kept before the run is stopped                     |
| `maxValidatorStderrBytes` | 1 MiB   | Standard error kept before truncation                              |

## 6. Classifying the result

**A finished run is one of three:**

- **pass:** exit code 0, a valid report, and no finding of severity `error`;
- **findings:** exit code 1, a valid report, and at least one finding;
- **`validator-execution-failed`**, with a reason, for anything else.

| Reason                         | When                                                                           |
| ------------------------------ | ------------------------------------------------------------------------------ |
| `signal <n>`                   | The process ended by a signal, whatever it wrote                               |
| `exit <n>`                     | Any exit code other than 0 or 1                                                |
| `no report`                    | Standard output is empty                                                       |
| `resource-limit:maxJsonDepth`  | The report nests deeper than `maxJsonDepth` ([safety.md](safety.md) section 6) |
| `not JSON`                     | Standard output is not JSON                                                    |
| `report shape`                 | The report is not an object with a `findings` array and a `summary` object     |
| `finding shape`                | A finding lacks a field, or a field has the wrong type                         |
| `exit 1 without findings`      | Exit code 1 and no findings                                                    |
| `exit 0 with an error finding` | Exit code 0 and a finding of severity `error`                                  |

The checks apply in the order of the table; the first that fails gives the reason. A finding's fields and their types come from the adapter (section 9). **Message text never decides the outcome.**

## 7. Displaying findings

- **Each finding is shown by owner and member** (section 2). A finding in a library file is shown by the provided project's IRI and its path inside that project.
- **All text from the validator is untrusted** and escaped when displayed ([safety.md](safety.md) section 10). Validators repeat names from the model verbatim, so a crafted name reaches the output unless it is escaped.

## 8. The record

**Every run leaves one record, `validation-record-v1`, whatever its outcome.** The format is provisional: it may change in place until a released syspm writes it. It is written as the shared formats are ([shared-formats.md](shared-formats.md) section 7), so it contains no JSON numbers.

| Property      | Content                                                                                                                                                                                                                                |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `format`      | `"validation-record-v1"`                                                                                                                                                                                                               |
| `lock`        | `sha256`, of the lock's bytes, and `root`, the root that was run                                                                                                                                                                       |
| `providerSet` | The closure's selection, or `null`                                                                                                                                                                                                     |
| `validator`   | `adapter`, the executable's `sha256`, `strict` and `verifyAfterRun`; never its path. `null` when none is configured.                                                                                                                   |
| `inputs`      | `[{owner, kind, digest}]`, sorted by owner: every tree the run read, with `kind` `root`, `live`, `captured` or `provided`, and the digest value from the snapshot, or from when the run was refused. Empty when refused before step 4. |
| `outcome`     | `{category, result, detail}` (below)                                                                                                                                                                                                   |
| `warnings`    | `[{code, owner}]`: the `exports-unknown` warnings                                                                                                                                                                                      |
| `findings`    | Only for the `tool` category: `[{owner, member, line, col, stage, severity, message}]`, with `line` and `col` as decimal strings and the message as the validator wrote it                                                             |

**Outcome categories:**

| `category`  | `result`                                                                                                                                          | `detail`                                                                                                                                                                      |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `preflight` | The code of a refusal at steps 1–7                                                                                                                | For the export check, every `[code, name, owners]`; otherwise the code's detail or `null`. For the authority codes always `null`, since the configured path is machine-local. |
| `tool`      | `pass` or `findings`                                                                                                                              | `null`                                                                                                                                                                        |
| `execution` | `validator-timeout`, `validator-cancelled`, `resource-limit:maxValidatorOutputBytes`, `validator-execution-failed` or `inputs-changed-during-run` | The limit in force, the reason, or the changed owners                                                                                                                         |

**Findings are sorted** by the UTF-8 bytes of owner and member, then by line and column as numbers, then by the UTF-8 bytes of stage, severity and message.

**Deterministic.** The same inputs give the same bytes. A record holds no timestamp, duration, cache state, exit code, machine path or working directory, so moving the workspace or warming the cache does not change it. Those details belong in a separate run log, which is not part of the record.

**Records describe mutable inputs.** The root and live packages can change after the run. `kind` shows which inputs are live, and section 9's staleness check says whether they still match.

## 9. Staleness and the adapter

**Staleness.** A record is current when all of the following still hold. Otherwise checking it lists each reason, without running the validator:

| Reason          | When                                                                                                                                       |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `lock`          | The lock's bytes differ. This is then the only reason given, because everything else follows from the lock.                                |
| `provider-set`  | The selected description is missing or has another SHA-256                                                                                 |
| `adapter`       | The configured adapter differs                                                                                                             |
| `validator`     | The configured executable's SHA-256 differs from the recorded one, or the file no longer has it                                            |
| `strict`        | The configured mode differs                                                                                                                |
| `input <owner>` | A live tree's or the root's digest, computed now, differs; or a captured or provided object in the store no longer has its recorded digest |

The cache and the workspace's location never make a record stale.

**Comparing validators.** Before a new validator version is adopted, the same workspace can be recorded with both and the records compared by `outcome` and `findings`. A change of stage names, severities or messages then shows as a difference in findings; a change of exit-code conventions shows as `validator-execution-failed`.

**Adapters.** An adapter states how one validator version is invoked and read. Each version gets its own adapter identifier, recorded in every record. The first adapter:

| Item       | `sysmlv2-0.11.3`                                                                                                                                                                                                                                                                               |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Validator  | The `sysmlv2` command of sysml-toolkit 0.11.3 (tag `v0.11.3`, commit `4d1dc460eed5ebaf773934de383a47c90b00e5fc`), built without its default features. Its SHA-256 depends on the build, so each machine configures the digest of its own binary.                                               |
| Arguments  | `check --format json --lib <library folder> [--strict] <files…>`, all paths relative to the workspace (section 2)                                                                                                                                                                              |
| Variables  | Exactly `HOME` (the per-run home), `SYSMLV2_CACHE_DIR` (the cache) and `SYSMLV2_AMBIENT=off`. No `PATH` or locale.                                                                                                                                                                             |
| Report     | A JSON object with `findings` and `summary`. Each finding has string `unitName`, `stage`, `severity` and `message`, and integer `line` and `col`. An integer is written with digits only, with no sign, fraction or exponent, and is at most 2^64 − 1; `3.0`, `3e0` and `-1` are not integers. |
| Mapping    | `unitName` is the path as given, or a path under the library folder for a library file                                                                                                                                                                                                         |
| Exit codes | 0 without errors, 1 with findings                                                                                                                                                                                                                                                              |

## 10. Codes

| Code                                                                               | Meaning                                                                 | Section |
| ---------------------------------------------------------------------------------- | ----------------------------------------------------------------------- | ------- |
| `validator-not-configured`, `validator-missing`, `validator-digest-mismatch`       | The executable is not configured, not there, or not the configured file | 5       |
| `provider-set-required`                                                            | The closure selects no provider set                                     | 3       |
| `duplicate-export`                                                                 | Two loaded trees declare the same name                                  | 4       |
| `shadowed-library-namespace`                                                       | A provided project and a user tree declare the same name                | 4       |
| `exports-unknown`                                                                  | Warning: a tree's declared names are unknown                            | 4       |
| `inputs-changed-during-run`                                                        | An input or the executable differs after the run                        | 3       |
| `validator-timeout`, `validator-cancelled`                                         | The run was stopped                                                     | 5       |
| `resource-limit:maxValidatorOutputBytes`                                           | Standard output exceeded its limit                                      | 5       |
| `validator-execution-failed`                                                       | The run finished without a usable result                                | 6       |
| `unknown-root`, `live-package-missing`, `object-missing`, `object-content-changed` | Existing codes, also reported when deriving the invocation              | 2       |
| `managed-path-is-link`, `staging-not-empty`                                        | Existing codes, also reported when writing the environment              | 3       |

## 11. Test vectors

[tests/fixtures/validation/](../../tests/fixtures/validation/) holds hand-written cases for deriving the invocation, the export check and classification. They need no validator.

**Why the steps before the run matter.** The pinned validator alone accepts what those steps refuse: a version mismatch, an unprovided library IRI, a changed provider-set description, a changed library object, and unreferenced duplicate names. It is also silent on two clashes the export check reports: duplicates nothing references, and identical content under two IRIs.

Limits:

- Runs of a real validator are not in this repository: they need the validator binary and the standard library's release repository.
- Process control is specified for Unix process groups and signals only.
- There is a window between hashing the executable and starting it by path.
- The validator's own file and network access is not controlled.
