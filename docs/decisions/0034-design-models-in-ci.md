# Design models in the repository, checked in CI

## Context

During M7a a repair changed which markers PostToolBatch clears and reopened a
hole that the design model had already ruled out. The model lived outside the
repository, so nothing showed that the code had moved away from it.

## Decision

TLA+ models of the Claude Code integration live in `docs/models/`: one for
markers, one for file-tool calls. Each model has a config for the design as
built, which must pass, and one config per tempting shortcut, which must fail
on a named rule. `expected.txt` lists every config and its outcome.
`scripts/check-models.sh` runs TLC 1.7.4, pinned by SHA-256, on every config in
CI and in every review bundle. The models README maps each shortcut's
counterexample to a test that replays it against the real binary, and
`tests/models.rs` checks that those tests exist. A change that alters what a
model encodes updates the model in the same pull request.

## Alternatives considered

Models outside the repository: they drift, as M7a showed. Only passing
configs: a rule weakened until it always holds would still pass, so nothing
would show the rules can still fail. Replay tests alone: they cover the paths
someone thought of, while TLC explores every order of events within its bounds.

## Consequences

CI and review bundles need Java 11 or later and download TLC once. The models
check the design, not the Rust code; the replay tests connect the two. The
Claude Code facts in the models are the ones measured on 2.1.337 and 2.1.339,
and a probe that shows otherwise updates the models.
