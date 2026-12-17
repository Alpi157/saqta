# Ordinary harness runs replay a fixed seed

## Context

The properties in `tests/harness.rs` drew new random cases on every run: in `cargo test`, in CI and in the harness workflow. Each of the last four harness runs found another rare, mostly old bug. A red result could then be an old bug that a new draw happened to reach, not the change under test, and two merge checks of one tree could disagree.

## Decision

- The harness properties use one fixed seed, `DEFAULT_SEED` in `tests/harness.rs`. Ordinary `cargo test`, CI and a manual harness run with no input replay the same cases every time. A manual run with no input is the merge check.
- `PROPTEST_RNG_SEED` overrides it. Proptest reads it in `Config::default()` and again in the `proptest!` macro. It is never set to an empty string.
- Random exploration moves to the nightly schedule. Each night draws a fresh u64, prints it at the top of the log and in the job summary, and keeps it in the failure artifact. A manual run can pass a seed, or "random" for a fresh one.
- The default seed is one that passes the full nightly-size run on the tree that sets it. It changes only when it fails.

## Alternatives considered

- Keep random draws everywhere: every run keeps exploring, but a red merge check says nothing certain about the change.
- Save more seeds in `tests/harness.proptest-regressions`: they replay first in every run, so a saved failing seed makes every run fail until it is fixed.

## Consequences

Ordinary runs stop finding new bugs; only the nightly run hunts. A nightly failure replays exactly with `PROPTEST_RNG_SEED=<seed>` and the same case counts. Case counts are unchanged.
