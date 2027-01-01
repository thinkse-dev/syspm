# Lock and network modes

This specification says what each mode does with each state of the lock, the object store and the sources: when a run may write the lock or the store, when it may use the network, and when it fails. It uses the lock of [lock.md](lock.md) and the freshness and verification results of [freshness.md](freshness.md).

Not here:

- command and flag names, prompts and output layout;
- where and how objects are stored, and how Git content is fetched;
- execution and file system safety ([safety.md](safety.md));
- policy that forbids live packages or local substitutions in a release;
- materializing the environment and checking its state ([environment.md](environment.md)).

## 1. Two switches

| Switch      | Meaning                                                                                                  |
| ----------- | -------------------------------------------------------------------------------------------------------- |
| **Locked**  | The lock must exist, be valid and be fresh. The lock is never written.                                   |
| **Offline** | syspm makes no network request. Content must come from the workspace, the object store or a local clone. |

**The four modes** are their combinations: _default_ (neither), _locked_, _offline_, and _frozen_ (both). Frozen has no meaning of its own. The names describe behaviour, not flags.

**Locked never writes the lock, but may write the store.** Capturing again a missing object that its origin still gives byte for byte changes nothing the lock records. **Every such write is reported** with the warning `store-written <iri>`, so a locked run never changes local state unseen. Frozen includes locked, so it warns too. Default and offline mode write the store as a matter of course and do not warn.

## 2. Operations

| Operation   | Does                                                                                                                                                                           | Writes                                                       | Network                                                          |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------ | ---------------------------------------------------------------- |
| **resolve** | Makes the lock answer the current inputs                                                                                                                                       | The lock, if its text changed; captured objects              | To read tags and branches, and to fetch content not held locally |
| **use**     | Resolves if needed and allowed, obtains and verifies every captured package, then materializes and activates a new environment. Sync, restore and environment output are uses. | As resolve, plus objects obtained again, and the environment | As resolve, plus fetching missing objects                        |
| **check**   | Freshness and verification only                                                                                                                                                | Nothing                                                      | Never                                                            |
| **update**  | Resolves again with named captured bindings (or all) no longer kept as recorded, and previews the result                                                                       | As resolve                                                   | As resolve                                                       |

**Selected roots.** Every operation runs for a selection of the listed roots, all of them by default. Resolve, use and update write only the selected roots' closures ([lock.md](lock.md) section 7), except as section 8 says for update. Use obtains and verifies the captured packages of every listed root's closure, selected or not, because the environment holds all of them ([environment.md](environment.md) section 2); the selection decides only what is resolved and written. Check reports on the selected roots. How roots are selected is left to the command.

## 3. Order of checks

1. **Usage:** update in locked mode is a usage error (`update-in-locked-mode`, exit 2), before anything is read.
   Resolve, use and update then take the workspace's run lock (`workspace-busy` if another run holds it) and remove leftovers of a failed run ([environment.md](environment.md) sections 6 and 7).
2. **Read and validate the lock** ([lock.md](lock.md) section 8): section 4.
3. **Freshness** ([freshness.md](freshness.md)): an `error` stops the run with its kind, for example `live-package-missing`, in every mode and operation. Below, the lock is **fresh for the selection** when every selected root is fresh and the workspace check passes; it is **missing** when there is no lock; otherwise it is **stale**. A selected root with no closure makes it stale.
4. **Resolve**, when the lock is missing, invalid (explicit resolve only) or stale, or for update: sections 5 and 6.
5. **Obtain and verify** captured packages (use only): section 7.
6. **Materialize and activate** the environment (use only): [environment.md](environment.md) section 4.

The first failure decides the outcome. Exit codes are 0 for success, 1 for a failure and 2 for a usage error. **A failed run never writes the lock.** Objects captured before a resolution fails may stay in the store: the store is content-addressed, so they are harmless, and no lock refers to them.

## 4. Reading the lock

| Lock                                               | resolve                                                                 | use, update        | check              |
| -------------------------------------------------- | ----------------------------------------------------------------------- | ------------------ | ------------------ |
| Absent                                             | Resolve, unless locked (`lock-missing`)                                 | As resolve         | `lock-missing`     |
| Invalid (any reading, schema or consistency error) | Resolve **from scratch** and replace it, unless locked (`lock-invalid`) | `lock-invalid`     | `lock-invalid`     |
| Unknown format (`unsupported-format`)              | `lock-unsupported`, in every mode                                       | `lock-unsupported` | `lock-unsupported` |

- **Only an explicit resolve replaces an invalid lock.** An invalid lock may be a merge conflict or corruption that someone needs to see.
- **From scratch means nothing is kept.** An invalid lock cannot be trusted, so no recorded commit or digest is reused, and tags and branches are read again. Resolving a conflicted lock can therefore pick up a moved tag. The preview of section 8 is not available, because there is no valid lock to compare with.
- **A lock in an unknown format is never replaced**, even by an explicit resolve, so a newer lock is never silently downgraded.

## 5. Resolving

| Freshness | default                             | locked         | offline                                                      | frozen         |
| --------- | ----------------------------------- | -------------- | ------------------------------------------------------------ | -------------- |
| `fresh`   | Nothing to do; nothing written      | Nothing to do  | Nothing to do                                                | Nothing to do  |
| `missing` | Resolve and write                   | `lock-missing` | Resolve from local content only, and write                   | `lock-missing` |
| `stale`   | Resolve again, minimally, and write | `lock-stale`   | Resolve again, minimally, from local content only, and write | `lock-stale`   |

- **Freshness is for the selection.** A stale closure of a root that is not selected is not resolved and is not an error; it is reported with the warning `closure-stale <root>`. An unrecorded override or root binding makes every selection stale ([freshness.md](freshness.md) section 3).
- **Minimal re-resolution.** Every captured package whose effective binding equals a binding recorded for its IRI in any closure of the lock keeps that closure's recorded origin, version and digest; only new and changed bindings are resolved. The closure rule `inconsistent-closures` ([lock.md](lock.md) section 8) makes the recorded package the same in every closure that records that binding. A moved tag or branch, or an edited captured path source, is never picked up as a side effect of an unrelated change, and a root resolved for the first time gets what the other roots already record. Live packages are read again, as always.
- **An unchanged provider-set selection is not checked again.** Its SHA-256 still fixes the description, and its entries' content was checked when the lock was written. A provided package is taken from its entry, and its content is verified when it is used (section 7).
- **The lock is written only if its text changed**, and only when resolution succeeds. A resolution error ([sources.md](sources.md) section 6) leaves the existing lock as it was.
- **Locked mode reports staleness before anything else**, so a stale lock that would also fail to resolve gives `lock-stale`.

## 6. Network

- **Reading a tag or branch always needs the network.** Refs are remote state; a local clone's copy of them may be out of date.
- **Fetching a commit needs the network unless a local clone holds it.** A commit named in a binding, or recorded in the lock, can be obtained offline from a local clone.
- **In offline mode, anything that needs the network fails with `network-required`**, naming the package. Path sources and the object store never need it. Freshness and verification never use the network.

## 7. Obtaining and verifying captured packages

For each captured package in the lock, in the UTF-8 byte order of its IRI:

| Stored object   | Origin                                      | Outcome, in every mode                                                                          |
| --------------- | ------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| Verified        | Any                                         | Used                                                                                            |
| Content changed | Any                                         | `object-content-changed`: an integrity failure. Nothing is rewritten.                           |
| Missing         | Path source still gives the recorded digest | Captured again into the store                                                                   |
| Missing         | Path source changed, invalid or missing     | `object-missing`: never captured again silently. An explicit refresh (section 8) is the remedy. |
| Missing         | Git commit in a local clone                 | Obtained from the clone                                                                         |
| Missing         | Git commit not held locally                 | Fetched, except offline: `network-required`                                                     |

- **Obtained content is verified** against the recorded digest before it is used; a mismatch is `object-content-changed`.
- **In locked mode, each object written to the store** (captured again, or obtained from a clone or the network) **is a warning**, `store-written <iri>` (section 1).
- **A changed or missing path source is a warning**, `source-changed <iri>` or `source-missing <iri>`, when the stored object is verified. The stored copy is used, and the warning offers a refresh. A source with tree errors (`source-invalid`, [freshness.md](freshness.md) section 5) no longer gives the recorded digest either, so it warns `source-changed`.
- **Archive origins are not read yet**, so a missing archive object is `object-missing`.

**Check** reports the same verification without obtaining anything: a missing object is `object-missing`, a changed one `object-content-changed`, and source warnings do not fail it. Check behaves the same in every mode.

## 8. Update and refresh

- **Update is the only operation that reads tags and branches again or accepts new captured bytes.** It resolves with the named captured bindings, or all of them, no longer kept as recorded. Everything else follows section 5.
- **Targets name IRIs.** A named IRI that no binding names releases nothing. The run goes on as if it hadn't been named.
- **A workspace binding is updated in every closure that records it**, selected or not, so that one binding never gives two packages ([lock.md](lock.md) section 8). Those closures are rewritten. A root binding is updated in its root's closure only.
- **Holding a root.** To keep a root on what its closure records while the workspace moves on, give it root bindings that pin each captured package it records (the exact commit, or the archive's hash), and a root selection equal to its recorded one. Its closure then records no workspace binding that an update can move. A live package cannot be held this way, and is reported.
- **Preview.** Before the lock is written, update lists each package whose `origin`, `version` or `digest` would change, with the old and new values. A moved tag with an unchanged version is shown as such. Whether the user must confirm is left to the command.
- **Nothing new, nothing written.** If the result is the existing lock, the lock is not rewritten.
- **Locked and frozen:** `update-in-locked-mode`, a usage error.
- **Offline:** a refresh of a captured path source works; reading a tag or branch is `network-required`.

## 9. Live packages and local substitutions

Allowed in every mode, frozen included, and always labelled (`mutable …`, `local-substitution …`, [freshness.md](freshness.md) section 8). Frozen cannot forbid them: every root is live. Forbidding them for a release or baseline is policy, not a mode.

## 10. Truth tables

The test vectors (section 12) give the outcome of each state in all four modes. In summary, with _ok_ meaning success and the effects in brackets (lock written, store written, network used):

**resolve**

| State                                                   | default                             | locked             | offline                         | frozen             |
| ------------------------------------------------------- | ----------------------------------- | ------------------ | ------------------------------- | ------------------ |
| Fresh                                                   | ok                                  | ok                 | ok                              | ok                 |
| Missing lock, empty store                               | ok (lock, store, network)           | `lock-missing`     | `network-required`              | `lock-missing`     |
| Missing lock, commit in a local clone                   | ok (lock, store)                    | `lock-missing`     | ok (lock, store)                | `lock-missing`     |
| Stale (root usage added; tag moved; path source edited) | ok (lock); commit and digest kept   | `lock-stale`       | ok (lock)                       | `lock-stale`       |
| Stale (Git binding now names another commit)            | ok (lock, store, network)           | `lock-stale`       | `network-required`              | `lock-stale`       |
| Stale, and resolution fails                             | `version-mismatch`                  | `lock-stale`       | `version-mismatch`              | `lock-stale`       |
| Invalid lock                                            | ok (lock, network)                  | `lock-invalid`     | `network-required`              | `lock-invalid`     |
| Unknown lock format                                     | `lock-unsupported`                  | `lock-unsupported` | `lock-unsupported`              | `lock-unsupported` |
| Stored object corrupted, lock fresh                     | ok                                  | ok                 | ok                              | ok                 |
| Root B selected; only root A's closure stale            | ok, `closure-stale` warning         | ok, warning        | ok, warning                     | ok, warning        |
| Root B selected; B's closure stale, A's fresh           | ok (lock); only B's closure written | `lock-stale`       | ok (lock)                       | `lock-stale`       |
| Override in the sources file recorded in no closure     | ok (lock), or `unused-override`     | `lock-stale`       | ok (lock), or `unused-override` | `lock-stale`       |

**use** (where it differs from resolve)

| State                                       | default                  | locked                               | offline            | frozen                      |
| ------------------------------------------- | ------------------------ | ------------------------------------ | ------------------ | --------------------------- |
| Fresh, objects verified                     | ok                       | ok                                   | ok                 | ok                          |
| Tag moved, lock fresh                       | ok; recorded commit      | ok                                   | ok                 | ok                          |
| Path source edited or deleted               | ok, warning              | ok, warning                          | ok, warning        | ok, warning                 |
| Object corrupted                            | `object-content-changed` | same                                 | same               | same                        |
| Path object missing, source unchanged       | ok (store)               | ok (store), `store-written`          | ok (store)         | ok (store), `store-written` |
| Path object missing, source edited          | `object-missing`         | same                                 | same               | same                        |
| Git object missing                          | ok (store, network)      | ok (store, network), `store-written` | `network-required` | `network-required`          |
| Git object missing, commit in a local clone | ok (store)               | ok (store), `store-written`          | ok (store)         | ok (store), `store-written` |
| Invalid lock                                | `lock-invalid`           | same                                 | same               | same                        |
| Live package directory gone                 | `live-package-missing`   | same                                 | same               | same                        |
| Local substitution                          | ok                       | ok                                   | ok                 | ok                          |

**check:** the same in every mode. Fresh with verified objects: ok, with source warnings. Otherwise `lock-missing`, `lock-stale`, `lock-invalid`, `lock-unsupported`, the freshness error, `object-missing` or `object-content-changed`.

**update**

| State                                                                              | default                                                                | locked      | offline            | frozen      |
| ---------------------------------------------------------------------------------- | ---------------------------------------------------------------------- | ----------- | ------------------ | ----------- |
| Tag moved, update all                                                              | ok (lock, store, network); preview: digest and origin                  | usage error | `network-required` | usage error |
| Path source edited, update that package                                            | ok (lock, store); preview: digest; the moved tag is untouched          | usage error | ok (lock, store)   | usage error |
| Nothing new                                                                        | ok (network); nothing written                                          | usage error | `network-required` | usage error |
| Tag of a workspace binding that roots A and B record moved; update with B selected | ok (lock, store, network); both closures rewritten, preview lists both | usage error | `network-required` | usage error |
| As above, but A holds the package with a root binding                              | ok (lock, store, network); only B's closure changes                    | usage error | `network-required` | usage error |

## 11. Codes

| Code                         | When                                                                                                                                                   |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `lock-missing`, `lock-stale` | A required fresh lock is absent or stale (locked mode; check)                                                                                          |
| `lock-invalid`               | The lock fails validation, and the operation may not replace it                                                                                        |
| `lock-unsupported`           | The lock's `format` is unknown                                                                                                                         |
| `live-package-missing`       | Freshness `error`                                                                                                                                      |
| `network-required`           | Offline, and the network is needed                                                                                                                     |
| `object-missing`             | A captured package's object is missing and cannot be obtained as recorded                                                                              |
| `object-content-changed`     | A stored or obtained object does not have the recorded digest                                                                                          |
| `update-in-locked-mode`      | Usage error (exit 2)                                                                                                                                   |
| `workspace-busy`             | Another run holds the workspace's run lock ([environment.md](environment.md) section 6)                                                                |
| Warnings                     | `source-changed <iri>`, `source-missing <iri>`, `closure-stale <root>`, and in locked mode `store-written <iri>`. Warnings never change the exit code. |
| Resolution codes             | [sources.md](sources.md) section 6                                                                                                                     |

## 12. Test vectors

[tests/fixtures/modes/](../../tests/fixtures/modes/) holds 44 cases, each run in all four modes, with every expected outcome written by hand. Each case starts from the base workspace of the freshness vectors and runs one operation.

Limits of the vectors:

- **A model, not syspm.** Git is simulated: commits map to content, refs map to commits, and a list of commits stands for a local clone. No real fetch, clone or network denial is exercised.
- **Provider sets.** The base selects a set that provides nothing, so the rule for an unchanged selection and the use of provided packages are not exercised by a case.
- **Not covered:** archives (not read yet), a branch binding under update, a lock that is stale and also has a missing object, and local substitutions beyond being allowed.
