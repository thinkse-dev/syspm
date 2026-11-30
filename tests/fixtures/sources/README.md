# Sources and provider-set test vectors

Test vectors for [docs/specs/sources.md](../../../docs/specs/sources.md): the
sources file `project-sources-v1` and the provider-set description
`provider-set-v1`. Every expected error was written by hand.

`cases.json` holds one group per format, each with `valid` and `invalid`
lists. Its `_comment` describes the case format.

- **`valid`:** files in `valid/`, in the fixed text of
  [shared-formats.md](../../../docs/specs/shared-formats.md) section 7. Each
  must validate and be rewritten byte for byte, including after its key and
  array order is changed.
- **`invalid`:** a valid document with patch operations, raw `text`, or
  `hex`. `expected` lists every error as `[code, RFC 6901 pointer]`.

| Document                              | Shows |
| ------------------------------------- | ----- |
| `freshness-base.project-sources.json` | The base workspace of the freshness cases and most invalid vectors: a live and a captured path binding, a Git binding at a tag, a provider-set selection |
| `multi-root.project-sources.json`     | The sources behind the `multi-root` lock: three roots, an override for a root, a Git binding at the repository root, an unused binding |
| `root-overrides.project-sources.json` | `multi-root` with root bindings for one IRI in two roots, a root binding with no workspace binding, and root selections of `null` and of another description |
| `minimal.project-sources.json`        | One root, nothing else |
| `all-origins.project-sources.json`    | An archive by URL, an `ssh://` Git URL with no user at a branch, and an override whose `usedBy` is a package IRI |
| `sysml-2026-05.provider-set.json`     | **Real:** the standard library of the SysML v2 release `2026-05` (commit `de1070ae8e79c21532b8004fc663d47b35d0e9fa`) |
| `example-set-a.provider-set.json`     | A set that provides nothing |
| `units-set.provider-set.json`         | A set providing one project from a workspace path, as in the `provider-set` lock |

| Group                 | Invalid vectors |
| --------------------- | --------------- |
| `sources`             | 49              |
| `providerSet`         | 10              |

Notes:

- **The real description.** It lists the five projects of the release that
  have a usage IRI (Semantic, Data Type, Function, Quantities and Units, and
  Systems libraries), each with a Git origin at the release commit, its
  version, and its `included-tree-v1` digest. The release's five domain
  libraries have no usage IRI in any file, so they are not listed.
- **Resolution.** How resolution uses these documents, and the errors that
  stop it, are tested by the `resolution` cases in [../lock/](../lock/).
- **Illustrative hashes.** Only `freshness-base` selects a description in
  `valid/` (`example-set-a`), with that file's real SHA-256. The SHA-256 values
  in `multi-root`, `root-overrides` and `all-origins` match no real content.
  Those documents can be validated, not verified.
