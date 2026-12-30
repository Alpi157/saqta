# Contributing to Saqta

Thanks for helping. Bug reports and ideas go in
[issues](https://github.com/Alpi157/saqta/issues). For a bigger change, open
an issue first, so we can agree on the approach before you write the code.

## Build

Saqta is Rust, pinned to the version in `rust-toolchain.toml` (1.100.1), so
rustup picks it up by itself. You need Linux on x86_64 with kernel 5.6 or
newer to run it and its tests.

```sh
cargo build --release --locked
target/release/saqta doctor
```

Don't work on Saqta under Saqta: `saqta init` refuses its own repository,
because the tests start supervisors of their own, and a process tree can have
only one.

## Test

```sh
cargo test --locked
```

The suite runs real supervisors on the real kernel, about 980 tests, and keeps
its fixtures in `target/saqta-tests/`. Pull requests also run:

- `cargo fmt --all -- --check` and `cargo clippy --all-targets --locked -- -D warnings`,
- the capture tests through the slower `/proc` path:
  `SAQTA_FORCE_PROC_MEM=1 cargo test --locked --test capture`,
- a bulk restore and the timeout tests on two CPUs without synchronous wake-up,
  `cargo run --locked -- doctor`, and `cargo deny check licenses bans advisories`,
- the design models, below.

Variables starting with `SAQTA_TEST_` make tests stop Saqta at chosen points.
They exist only in debug builds.

## The harness

`tests/harness.rs` is a model-based harness: it plays random sequences of file
changes, commands, undos, holds and releases, and checks the result against a
model. `cargo test --locked` runs 64 cases per property, plus 8 of the property
that runs with the rules on.

Ordinary runs replay the same cases every time, from one fixed seed,
`DEFAULT_SEED` in `tests/harness.rs`
([decision 0049](docs/decisions/0049-ordinary-runs-replay-a-fixed-seed.md)).
`PROPTEST_RNG_SEED` picks another seed; never set it to an empty string. Seeds
saved in `tests/harness.proptest-regressions` replay on every run.

A nightly workflow runs 5,000 cases per property and 2,000 with rules on, from
a fresh seed. It prints the seed at the top of its log, in the job summary and
in `harness-seed.txt` in the failure artifact. Replay one with the nightly case
counts:

```sh
PROPTEST_RNG_SEED=SEED SAQTA_HARNESS_CASES=5000 SAQTA_HARNESS_RULES_CASES=2000 \
  PROPTEST_MAX_SHRINK_ITERS=20000 cargo test --locked --test harness
```

`tests/newer_sessions.rs` puts a person's work between the commands, releases
some holds, and checks that a plain undo never takes newer work away
([decision 0074](docs/decisions/0074-what-counts-as-newer-work.md)). It has its
own `DEFAULT_SEED` and runs 48 sessions, or `SAQTA_NEWER_CASES`. The nightly
workflow runs 2,000 with the same fresh seed.

`tests/git_sessions.rs` lets an agent and a person use git in one repository.
After every undo `git fsck` must report nothing new, and with the agent alone
no plain undo may refuse
([decision 0075](docs/decisions/0075-undo-leaves-git-objects.md)). It runs 32
sessions, or `SAQTA_GIT_CASES`, and 1,000 each night.

`tests/held_commands.rs` runs random commands that a rule holds, each once more
without Saqta. The hold must not take away content that the command had kept, a
release must give what the command leaves on its own, and every plain undo must
give the exact tree
([decision 0048](docs/decisions/0048-a-hold-puts-back-the-held-file.md),
[decision 0076](docs/decisions/0076-a-hold-puts-the-original-of-a-copy-back.md)).
It runs 32 commands, or `SAQTA_HELD_CASES`, and 2,000 each night.

A failing run keeps its fixtures, operations, system call results and journals
in `target/saqta-tests/harness-*`. Running the harness workflow by hand with no
seed replays the default seed; that run is part of the merge check.

The flake hunt workflow, also run by hand, repeats the suite to catch tests
that fail only sometimes.

## Design models

Two TLA+ models in [docs/models](docs/models/README.md) check how Saqta follows
Claude Code's hooks. `scripts/check-models.sh` runs them with TLC; it needs Java
11 or newer and downloads TLC into `target/tla/`.

## Measure overhead

`scripts/overhead.sh` builds a release binary and measures it on fresh,
disposable fixtures: 20,000 operations, three times. `N` and `REPS` change
those numbers. CI doesn't run it.

`scripts/size.py target/release/saqta 1000 4000` measures bulk changes and
their undos at each size you name. Build the release binary first. The tests in
`tests/size.rs` fail when a command or an undo grows faster than its files.

## Decision records

Write a record in `docs/decisions/` for a choice a reviewer would question
later: a guarantee users rely on, a tradeoff, or a limit. Give it the next
number and these sections: Context, Decision, Alternatives considered,
Consequences. Add it to [the index](docs/decisions/README.md). Records aren't
rewritten later; a new record refines an old one.

## Documentation

The docs follow [Diátaxis](https://diataxis.fr): a tutorial
(`docs/quick-start.md`), how-to guides (`docs/guides/`), reference
(`docs/reference/`) and explanation (`docs/explanation/`). When you change
behavior, change the pages that describe it in the same pull request.

- Write to "you", in short sentences, in plain words. Use the words users see:
  command, kept version, store, undo, hold, dismiss, release.
- Every example output is copied from a real run. Only the user name in paths
  may change, shown as `you`.
- Say limits plainly: "Saqta can't...", not "may not be able to".
- No em dashes and no marketing words.
- Keep a page under about 200 lines.

## Commits and pull requests

- One change per commit, with a short subject of about 50 characters and no
  body unless it's needed.
- CI must pass. Pull requests are squash-merged.
- `scripts/review-bundle.sh MILESTONE [BASE]` collects the diff, the full output
  of every check and a report into one bundle, for reviewing a milestone.

## Releases

A pushed tag `vVERSION` runs the release workflow: it checks the tag, runs the
full suite, builds the binary, checks that Ubuntu 22.04's glibc can run it,
packages it with `SHA256SUMS` and `install.sh`, smoke-tests the install,
attests where the binary was built, and publishes the release, as a prerelease
when the version has a suffix such as `-alpha.1`. Pull requests
that change the release files run the same steps as a dry run, without
publishing. The steps live in `scripts/release.sh`, so they also run outside
CI ([decision 0055](docs/decisions/0055-release-and-install.md)).

## License

By contributing, you agree that your work is licensed under Apache-2.0, like
the rest of Saqta.
