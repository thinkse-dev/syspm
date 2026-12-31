# Validation test vectors

Test vectors for [docs/specs/validation.md](../../../docs/specs/validation.md):
the parts of a validator run that need no validator. Every expected outcome
was written by hand.

Each directory holds a `cases.json` whose `_comment` describes its case
format.

| Directory         | Specification section                                                     | Cases                        |
| ----------------- | ------------------------------------------------------------------------- | ---------------------------- |
| `environment/`    | 2, from the lock to an invocation: closure, discovery, order, library, errors | 10                       |
| `exports/`        | 4, the export check                                                       | 12, with 13 root invocations |
| `classification/` | 6, classifying a finished run from its exit code or signal and its output | 26                           |

Notes:

- **The environment cases build on the
  [freshness vectors](../freshness/).** Each starts from their base workspace,
  so captured packages come from a path and from simulated Git. They assume
  the environment at `.syspm/env`, with the library at `lib`. An
  implementation maps those paths to the active generation and the root's
  `lib/<sha256>` ([environment.md](../../../docs/specs/environment.md)
  section 2).
- **The export cases are self-contained.** `base` holds a small provider set:
  three provided projects under `stdlib/`, one without an `index`, and two
  descriptions. Each case adds its own projects. Every file is given as its
  exact text, so the descriptions' digests and SHA-256 values can be checked.
- **Classification uses the `sysmlv2-0.11.3` report shape** and the default
  `maxJsonDepth` of 64. Each case gives the whole standard output as text.
  A `line` or `col` written as `3.0`, `2e1`, `-1` or above 2^64 − 1 is not an
  integer, so it is `finding shape`.
- **Not covered here:**
  - runs of a real validator, and everything that needs one: process
    control, timeouts, cancellation, output limits, the environment
    variables, verification after the run, and records;
  - standard output that is not valid UTF-8;
  - `staging-not-empty` and `managed-path-is-link` for the environment.
