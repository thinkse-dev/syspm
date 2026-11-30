# Freshness test vectors

Test vectors for [docs/specs/freshness.md](../../../docs/specs/freshness.md):
when a lock is fresh, and what verifying a captured package
reports. Every expected result was written by hand.

`cases.json` holds a shared `base` workspace and 45 cases. Its `_comment`
describes the case format.

- **`base`** describes a workspace: its files (`tree`), roots, bindings,
  overrides and provider-set selection, root bindings and root selections,
  machine-local settings, the commits
  that Git tags and branches point to (`network`), and the stored objects of
  captured packages.
- **Each case** patches the base twice. `before` gives the state when the lock
  was written, and `after` the state being checked. Missing expectations take
  their value from `defaults`.
- **Expectations:** the freshness result, the changes a stale result names
  (each with its root, except `root-added`, `root-removed` and the workspace
  check's `unrecorded-override` and `unrecorded-root-binding`), errors, the
  verification result for each captured package of each closure (object and
  origin, keyed by root), and the labels.

The locks for each case's `before` state are in
[../lock/freshness-locks/](../lock/freshness-locks/).

Notes:

- **Trees are described, not checked in.** Each case is built in a temporary
  directory when tested.
- **No network.** Freshness and verification never contact a network, and no
  case needs one.
- **Coverage.** The cases include a moved tag, a moved branch, a local
  substitution, a missing live package and a missing lock. Thirteen cases
  have two roots: changes in one closure only, root bindings and root
  selections (added, removed, equal, holding a root), different packages for
  one IRI, overrides recorded in one closure, and the workspace check.
- **Not yet covered:** the change kinds `binding-added`, `binding-removed`
  and `override-removed`, and a stored object with a tree error.
