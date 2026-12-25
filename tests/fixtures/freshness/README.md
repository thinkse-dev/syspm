# Freshness test vectors

Test vectors for [docs/specs/freshness.md](../../../docs/specs/freshness.md):
when a lock is fresh, and what verifying a captured package
reports. Every expected result was written by hand.

`cases.json` holds a shared `base` workspace and 50 cases. Its `_comment`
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
- **Every change kind and verification result has a case,** including a
  provider-set package (`binding-added`, which also verifies it) and a tree
  error in a stored object and in a captured path source.
- **What the tests check.** `crates/syspm-core/tests/freshness.rs` checks the
  freshness, changes and errors of every case, `verify_captured.rs` the
  verification results, and `labels.rs` the labels. The `local-substitution`
  label isn't checked yet: machine-local settings don't exist, so that case's
  freshness and verification are checked, and its `mutable` labels.
