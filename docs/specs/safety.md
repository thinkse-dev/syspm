# Safety and managed-state boundaries

This specification states what syspm protects, from what, and how each guarantee is tested. It covers execution, the paths syspm may write, links, resource limits and archive structure, URLs, credentials, and how untrusted text is displayed.

Not here, but bound by this specification:

- how staging, activation, run serialization and crash recovery are implemented, beyond what [environment.md](environment.md) specifies;
- the Git backend, credential helpers, TLS and host keys;
- the store layout and cache admission;
- KPAR packing and conformance;
- organisational allowlists and overrides;
- the supported platforms and file systems.

## 1. Threat model

**Assets:**

- user source: listed roots and live packages;
- credentials: tokens, SSH keys, helper output;
- managed state: the lock, the object store, environment output, the validator's cache;
- files outside managed paths;
- the integrity claim of a lock or baseline: that the bytes used are the bytes recorded.

**Untrusted input:** everything obtained from an origin (manifests, metadata, model files, archives, Git repositories with their config and attributes) and provider-set descriptions. **The workspace's own `.project-sources.json` and lock** state the user's intent, but they can arrive in a pull request. They are validated like any other input and grant no authority: they never cause execution or a write outside a managed path.

| Asset                                    | Threat                                                                                                    | Guarantee                                                                                                            | Section | Test vectors                                                           |
| ---------------------------------------- | --------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- | ------- | ---------------------------------------------------------------------- |
| Files outside managed paths, credentials | A package, origin or shared file runs code: hooks, filters, LFS, fsmonitor, transport helpers, submodules | No operation runs code from packages, origins or shared files                                                        | 2       | `git`: guarded read and fetch create no marker; unguarded controls do  |
| Files outside managed paths, credentials | A workspace or package names the validator, or a validator run changes its inputs                         | The validator comes only from user or machine configuration, by digest; inputs and executable verified after the run | 2       | `validation` vectors; validator runs not in this repository            |
| Files outside managed paths              | A managed write follows a link placed by an attacker                                                      | Managed paths are written atomically and never through a link                                                        | 3       | `links`: `lock-is-link`, `lock-dangling-link`, `materialize-into-link` |
| User source, integrity                   | A path origin or root leads through a link to other content                                               | No link in any segment of a path origin or root                                                                      | 4       | `links`: `origin-*`, `root-is-link`                                    |
| Files outside managed paths              | A materialized tree escapes staging or carries executables                                                | Only valid included trees are written, into empty staging, without execute permission                                | 5       | `links`: `materialize-*`; included-tree vectors                        |
| Availability                             | Archive bombs, huge trees, deep JSON, malformed ZIP                                                       | Bounded work; sizes counted from bytes produced; ZIP structure checked                                               | 6       | `zip`, `paths`, `json`                                                 |
| Integrity on first acquisition           | An unauthenticated transport is spoofed; a URL injects command options                                    | `https` and `ssh` only; option-like hosts refused                                                                    | 7       | `urls`                                                                 |
| Credentials                              | A token or login appears in a shared file, the lock, an error or a log                                    | No user information in stored URLs; URLs redacted in all output                                                      | 7, 8    | `redaction`; `credentials-in-url` in the shared-format vectors         |
| Managed state                            | A reader sees a partial lock; two runs interleave; a crash leaves a half-written state                    | Serialized runs, atomic replacement, last good state kept                                                            | 9       | None (section 12)                                                      |
| The user                                 | A crafted name rewrites the terminal or disguises itself                                                  | Untrusted text escaped when displayed                                                                                | 10      | `display`                                                              |

**Out of scope, stated as limits:**

- a compromised syspm, operating system or Git installation;
- exploits in modeling tools or validators. syspm runs a validator only from `syspm validate`, and only the executable that user or machine configuration names; it does not sandbox it, so what the validator does beyond its inputs, environment, time and output is not controlled ([validation.md](validation.md) section 1);
- **another process that changes a source or a managed path while a run is reading or writing it.** Such a process already has write access to the source or to syspm's own state. A written tree is read again before it is kept, so changed content is never kept, and every file is created new, so no existing file is replaced. Still, a source file swapped for a link can be read before the check discards the copy, and the staging directory or a directory in it swapped for a link after it was checked can be written through;
- **trust on first acquisition.** A digest only checks that bytes are the expected ones. An attacker who controls both the lock and the content wins. The control is review of lock changes, which change lists and update previews support ([modes.md](modes.md) section 8).

## 2. No execution

**No operation runs code from packages, origins or shared files.**

- No field in any standard or shared file causes execution. Unknown interchange properties are kept and never interpreted ([package-identity.md](package-identity.md) section 8).
- No modeling tool, validator or package script is invoked by resolve, use, check or update ([modes.md](modes.md) section 2).
- **A validator runs only from its own command**, `syspm validate`, and only the executable that user or machine configuration names by absolute path and SHA-256. Nothing in a workspace, package or origin can name, enable or replace it ([validation.md](validation.md) section 5).
- Only user or machine configuration can enable a helper. Nothing inside a workspace, package or repository can.

**Git is read with plumbing, in a hardened environment.** For example, reading a tree and its blobs:

```text
env  GIT_CONFIG_NOSYSTEM=1  GIT_CONFIG_GLOBAL=/dev/null  GIT_TERMINAL_PROMPT=0
     GIT_ALLOW_PROTOCOL=     (fetch: https:ssh)          GIT_NO_LAZY_FETCH=1
git  -c core.hooksPath=/dev/null -c core.fsmonitor=false -c protocol.allow=never
     ls-tree -r -z <commit>:<subdirectory>
     cat-file blob <oid>
```

- **No checkout, `git archive`, `--filters` or `--textconv`.** Blobs are read as stored, so `.gitattributes` filters, LFS smudge filters and line-ending conversion never run ([included-tree.md](included-tree.md), B2, already requires this for the digest).
- **Submodules are not followed.** A `160000` entry is `unsupported-entry` ([included-tree.md](included-tree.md), E2).
- **Repository config is never a source of commands.** Hooks, filters, `core.fsmonitor`, `core.sshCommand`, credential helpers, `url.*.insteadOf` and remote URLs from a repository's config are not used. A fetch names its URL explicitly; it never uses a configured remote.
- **Only `https` and `ssh` transports** are allowed (section 7). `ext::`, `fd::`, `file` and remote helpers are refused by the protocol allowlist as well as by the URL check.
- **Ignoring all global Git config,** as the example does, also drops the user's own credential helpers. An implementation must allow helpers configured by the user or machine while still ignoring every repository's config.

## 3. Managed paths and writes

**syspm writes only to:**

- `.project-lock.json`;
- `.project-sources.json`, and only on an explicit command;
- the object store;
- environment output, in `.syspm/` in the workspace directory ([environment.md](environment.md) section 1);
- outside every workspace, the validator's cache and its per-run home directory ([validation.md](validation.md) section 5);
- its own temporary and staging entries inside those.

It never writes to listed roots, live packages, or any path derived from untrusted data.

**Writes are atomic.** A new file is created exclusively, without following links, in the same directory as its destination; it is written, flushed and renamed over the destination. A reader sees the old file or the new one, never a partial one. No temporary file remains after success.

**Links are refused** (`managed-path-is-link`). If the destination is a symbolic link, including a dangling one, nothing is written anywhere: writing through a dangling link would create a file at a path the link's author chose. The directories leading to a managed path are checked as in section 4.

## 4. Path origins and roots

**A path origin or a listed root is resolved one segment at a time, without following a symbolic link in any segment** (`path-through-link`). The included-tree rules already reject links inside a package ([included-tree.md](included-tree.md), E1); this closes the path that leads to it.

- **A link is refused even when its target is inside the workspace.** Following links "inside the workspace only" needs a real-path check that races with changes on disk; a plain refusal is simpler to state and to test.
- Each segment is examined without following it (`lstat`, not `stat`).
- A segment that does not exist ends the check. What is missing is then reported as for any other missing path.

## 5. Writing trees to disk

- **Only a tree that passes the included-tree rules is written.** Those rules already exclude links, special files, `..`, empty segments, and case and NFC collisions ([included-tree.md](included-tree.md) sections 3 and 4).
- **Into a staging directory that is absent or empty** (`staging-not-empty` otherwise). A staging path that is a link is `managed-path-is-link`.
- **Each file is created exclusively and without following links**, so no existing entry is replaced.
- **No file has execute permission** (mode `0644` before the umask), whatever the source recorded. Permissions are not part of identity ([included-tree.md](included-tree.md), M1), and models do not need them.

## 6. Resource limits and ZIP structure

**Limits.** Exceeding one is `resource-limit:<name>`. Limits never change a digest; they only turn acceptance into refusal. The defaults are provisional: they can be changed only by user or machine configuration, and will be tuned from measurements.

| Limit                     | Applies to                                                                        | Default | Value in the test vectors |
| ------------------------- | --------------------------------------------------------------------------------- | ------- | ------------------------- |
| `maxEntries`              | Entries in an archive or tree                                                     | 100 000 | 3                         |
| `maxFileBytes`            | Bytes produced for one file                                                       | 1 GiB   | 4096                      |
| `maxTotalBytes`           | Bytes produced for one archive or tree                                            | 4 GiB   | 6000                      |
| `maxRatio`                | Produced bytes ÷ compressed bytes, per entry                                      | 1000    | 100                       |
| `ratioFloorBytes`         | `maxRatio` applies only above this many produced bytes                            | 1 MiB   | 1024                      |
| `maxPathBytes`            | UTF-8 bytes in a member path                                                      | 1024    | 32                        |
| `maxDepth`                | Segments in a member path                                                         | 64      | 4                         |
| `maxJsonBytes`            | Bytes in one JSON file syspm parses                                               | 16 MiB  | 256                       |
| `maxJsonDepth`            | Nesting of objects and arrays                                                     | 64      | 4                         |
| `maxPackages`             | Packages in one closure                                                           | 10 000  | Not tested                |
| `maxValidatorOutputBytes` | Bytes of a validator's standard output ([validation.md](validation.md) section 5) | 16 MiB  | Not tested here           |

**Counting rules:**

- **Sizes are counted from the bytes actually produced**, never from the sizes a header declares. Inflation stops one byte past the limit.
- `maxPathBytes` counts UTF-8 bytes without a trailing `/`. `maxDepth` counts `/`-separated segments.
- JSON size is checked before parsing. JSON depth counts each object or array as one level; brackets inside strings do not count.
- **Order:** ZIP structure, then the entry count from the central directory, then each entry's path, then its data in central-directory order. The first failure is reported, so no data is inflated from an archive whose structure is wrong.

**ZIP structure:**

| Fault                                                                                              | Code                   |
| -------------------------------------------------------------------------------------------------- | ---------------------- |
| Two entries' byte ranges overlap                                                                   | `overlapping-entries`  |
| A record points outside the entry area, or past the central directory                              | `entry-out-of-range`   |
| Bytes before the first entry, between entries, or between the last entry and the central directory | `data-outside-entries` |
| The end record names another disk, or its counts differ                                            | `multi-disk-archive`   |
| A field is `0xFFFF` or `0xFFFFFFFF`, and there is no ZIP64 end record                              | `invalid-zip64`        |

- **The archive comment is ignored.** It is not data outside entries.
- **Consistent ZIP64 is accepted.**
- **Self-extracting archives are rejected on purpose:** an executable prefix is data before the first entry, not package content.

With the default limits, all 10 release `.kpar` archives of the pinned SysML v2 standard library (`2026-05`) and the archives of the included-tree vectors pass structure and limits.

## 7. URLs

**A stored URL names where content is, never who fetches it or how they log in.** `.project-sources.json`, the lock and provider-set descriptions hold no user information of any kind: no token, password or SSH login. This is a format rule, `credentials-in-url` ([shared-formats.md](shared-formats.md) section 6).

**Which schemes are accepted is checked when content is acquired, not by the formats.** A document with an `http` URL is well formed, and acquisition refuses it. The formats then stay stable if a policy later allows more.

| URL                                                          | Format               | Git acquisition   | Archive acquisition |
| ------------------------------------------------------------ | -------------------- | ----------------- | ------------------- |
| `https://host/path` (scheme in any case)                     | ok                   | ok                | ok                  |
| `ssh://host/path`, no user                                   | ok                   | ok                | `unsupported-url`   |
| Any URL with user information, such as `ssh://git@host/path` | `credentials-in-url` | Not reached       | Not reached         |
| scp-like `user@host:path`                                    | `credentials-in-url` | `unsupported-url` | `unsupported-url`   |
| `http://…`                                                   | ok                   | `insecure-url`    | `insecure-url`      |
| `git://…`                                                    | ok                   | `insecure-url`    | `unsupported-url`   |
| `file:…`, with or without `//`, scheme in any case           | `local-url`          | `local-url`       | `local-url`         |
| A local path, `host:path`, `ext::…`, `fd::…`, other schemes  | ok                   | `unsupported-url` | `unsupported-url`   |
| A URL or host that starts with `-`                           | ok                   | `unsupported-url` | `unsupported-url`   |

- **The login and transport come from user or machine configuration only**: the user's SSH configuration, Git credential helpers or SSH agent, or a syspm setting that says, for example, to fetch `https://example.com/…` over SSH as `git`. The stored URL is the same for everyone, so the lock does not change when someone switches transport. Until such a setting exists, an `ssh://` URL to a hosting service needs a `User` entry in the user's SSH configuration.
- **The scp-like form is refused at acquisition too.** It can only name a host with a user, which is never stored; without a user, `host:path` cannot be told apart from a relative local path with a colon.
- **A leading `-` where a command might read it as an option is refused**, for example `ssh://-oProxyCommand=…/x`.
- `insecure-url` names a transport that would work but is not authenticated, so changing the scheme fixes it; `unsupported-url` names one syspm does not offer.

## 8. Credentials and redaction

- **No credentials or logins in shared files or the lock** (section 7).
- **Credentials come only from the user's Git credential helpers or SSH agent**, as configured by the user or machine.
- **Offline runs start no networking subprocess or helper** ([modes.md](modes.md) section 6).
- **Every URL is redacted in output**: errors, warnings, logs, labels and previews. Stored URLs carry no user information, but URLs also come from user configuration and from Git's own messages.

| Part                                   | Rule                                                                                            | Example                             |
| -------------------------------------- | ----------------------------------------------------------------------------------------------- | ----------------------------------- |
| User information in `http` and `https` | Always replaced; a token can be the user name                                                   | `https://***@example.invalid/r.git` |
| User information in other schemes      | Replaced only if it has a password; a login such as `git` from user configuration is not secret | `ssh://git@…` kept; `ssh://***@…`   |
| Query and fragment                     | Everything after the first `?` or `#` replaced                                                  | `…/lib.kpar?***`, `…/r.git#***`     |
| scp-like and non-URLs                  | Unchanged                                                                                       | `git@example.invalid:r.git`         |

## 9. Concurrency and crashes

This section is a contract; its implementation is tested with injected failures when sync is built.

- A reader never sees a partial lock or object (section 3).
- Runs that write in one workspace are serialized by an advisory lock in a managed path. A second run fails with `workspace-busy`; it never interleaves ([environment.md](environment.md) section 6).
- An interrupted run leaves the last good lock, store and environment. Objects are written under a temporary name and renamed into place only after verification. A new environment becomes active in one atomic step, and leftovers are removed by the next run ([environment.md](environment.md) sections 4 and 7).

## 10. Displaying untrusted text

**Strings from untrusted data are escaped when displayed**: names, paths, IRIs, versions and messages from origins. This extends the `format-character` path warning ([included-tree.md](included-tree.md)) to all output.

- Escaped: C0 controls (U+0000–U+001F), DEL and C1 controls (U+007F–U+009F), and invisible or bidirectional format characters: U+061C, U+180E, U+200B–U+200F, U+202A–U+202E, U+2060–U+2064, U+2066–U+2069, U+FEFF.
- Each is written `\u{XXXX}`, with four or more uppercase hexadecimal digits.
- A backslash is written `\\`, so the escaped form is unambiguous.
- Everything else, including non-ASCII letters, is shown as is.
- Machine-readable output in JSON is escaped by JSON's own rules instead.

## 11. Codes

| Code                                                                                                       | Meaning                                                                          | Section |
| ---------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | ------- |
| `managed-path-is-link`                                                                                     | A managed write's destination or staging directory is a symbolic link            | 3, 5    |
| `path-through-link`                                                                                        | A segment of a path origin or root is a symbolic link                            | 4       |
| `staging-not-empty`                                                                                        | A staging directory already holds something                                      | 5       |
| `workspace-busy`                                                                                           | Another run holds the workspace's run lock                                       | 9       |
| `resource-limit:<name>`                                                                                    | A limit of section 6 was exceeded                                                | 6       |
| `overlapping-entries`, `entry-out-of-range`, `data-outside-entries`, `multi-disk-archive`, `invalid-zip64` | ZIP structure faults                                                             | 6       |
| `insecure-url`, `unsupported-url`                                                                          | A URL refused at acquisition                                                     | 7       |
| `credentials-in-url`, `local-url`                                                                          | Existing format codes ([shared-formats.md](shared-formats.md) section 6)         | 7       |
| `unsupported-entry`, `symbolic-link`                                                                       | Existing included-tree codes, also reported for Git submodules and links         | 2       |
| `validator-not-configured`, `validator-missing`, `validator-digest-mismatch`, `inputs-changed-during-run`  | Validator authority and verification ([validation.md](validation.md) section 10) | 2       |

## 12. Test vectors

[tests/fixtures/safety/](../../tests/fixtures/safety/) holds hand-written cases for each group: crafted ZIP archives, path and JSON limits, URLs, redaction, display, link operations on a real directory, and a hostile Git repository. Every expected result was written by hand.

The hostile repository's own config sets a required smudge and clean filter, a textconv driver, an fsmonitor command, an LFS smudge filter and an `ext::` remote; it has hooks, a submodule entry, an LFS pointer and an executable file, and every hostile command writes a marker file. The guarded read and fetch of section 2 create no marker. As a control, an ordinary checkout of the same repository runs the fsmonitor command, the post-checkout hook and both smudge filters, and an ordinary fetch with `ext` allowed runs the `ext::` command.

Limits of the vectors:

- Consistent ZIP64 is allowed but untested; only the inconsistent case is tested.
- Bytes after the end record, beyond the comment length, may make a reader report that the file is not a ZIP archive. Which code it uses is not fixed here.
- `maxPackages` and section 9 are described, not tested.
- Global or system Git configuration planted by another program is out of scope (a compromised machine).
- The cases run as the current user. Permission and ownership cases are not covered.
