# Saqta

Saqta is an undo layer for AI coding agents on Linux and WSL2. Saqta preserves files before deletion, replacement and in-place writes, records creations, and restores a command's effects in reverse order.

## Install (alpha)

For Claude Code on WSL2 or Linux, with Ubuntu 22.04 or newer on x86_64:

```sh
curl -fsSL https://github.com/Alpi157/saqta/releases/download/v0.1.0-alpha.1/install.sh | sh
```

Then run `saqta init` in each project you want protected. Start with the
[quick start](docs/quick-start.md).

## From source

```sh
cargo build --release --locked
saqta doctor
saqta exec -c 'sed -i s/before/after/ file'
saqta log
saqta show 1
saqta undo 1 --dry-run
saqta undo 1
```

By default Saqta restores high-confidence damage such as discarded uncommitted
edits, deleted secrets, and unusually large recursive deletes. It retains the
agent versions in a hold. An automatic restore exits with code 77 and prints a
reason and next action on stderr. Use `saqta status` to find open holds and
`saqta release ID` from a separate terminal, not inside the agent session, to apply the held versions. Release
is itself undoable. `saqta dismiss ID`, also from a separate terminal, closes a
hold and keeps your files as they are. See [rules and configuration](docs/rules.md).

For Claude Code, run `saqta init` in the project from your own terminal
and restart Claude Code. See [Claude Code](docs/claude-code.md) and [Codex](docs/codex.md).

Undo runs in your own terminal. It refuses while a command's background tree is running, after a previous undo, or when a touched path has changed since the command. `saqta undo 1 --force` restores despite newer paths and keeps displaced entries under the printed undo folder with a recovery map. When a folder above a path it must make again is gone or is now a file, plain undo refuses; `--force` moves the file aside like any newer version and makes the folder. If the folder a command renamed is no longer at its new name, `--force` makes the old folder again, empty, and restores the paths below it. A file the command only grew keeps no copy. If a later command changed it, undo it first; if it was replaced outside Saqta, `--force` leaves it as it is, says so, and undoes the rest. `--dry-run` lists conflicts and the proposed changes. A refreshed `.git/index` or `.git/worktrees/*/index` never blocks undo: Saqta keeps the newer index and restores the matching pre-command index. Existing M2 journals need no migration. `log` shows local time and duration; `log` and `show` also accept `--json` with raw nanoseconds.

Undo prints category counts, elapsed time, up to ten example paths, every unprotected item and the location of displaced versions. `--verbose` lists every effect, including with `--dry-run`. Closing stdout, for example with `saqta undo 1 | head -1`, silences further output and lets the full restore finish.

An interrupted M4 undo finishes with `saqta undo 1 --resume`. Its recovery plan
makes each move, exchange and copy safe to replay. The recovery folder retains
both pre-command and displaced versions. A partial undo from an older release
still needs manual inspection of its recovery map.

`saqta gc --dry-run` previews retention. `saqta gc --older-than 7d --max-size 5GB`
collects regenerable content after one day, then old commands, then oldest
commands until under the size limit. It protects the newest three commands,
commands that may still run, and interrupted undos. `--json` gives the plan
and byte totals. Durations accept s, m, h, d and w; sizes accept decimal KB, MB
and GB or binary KiB, MiB and GiB. Store size counts logical bytes in retained
commands and versions, once per inode. Protected entries can exceed the limit.
Undo labels collected paths as `expired (collected by gc)` and restores the rest.
Log, show, status and undo, and every supervised command when it ends, can
start GC in the background, at most once per day, so collection runs while an
agent works even if nobody uses the CLI. After a command that created or kept
files under a disk-backed `/tmp`, the same background collector expires copies
of temp files that earlier agent commands created (see
[temp rotation](docs/decisions/0040-temp-rotation.md)). A retained pre-image
whose metadata changed keeps only its own commands until they reach the age
limit. `saqta status` shows retained size, the last successful GC and any
commands it kept.

The default store is `$XDG_DATA_HOME/saqta` or `$HOME/.local/share/saqta`. `SAQTA_HOME` overrides it. `SAQTA_MAX_COPY` limits individual copies in bytes, defaulting to 256 MiB. Hard-linked captures have no size limit. The journal reports uncaptured changes that could need undo as `not protected`. Saqta skips kernel and volatile filesystems, including tmpfs. When system `/tmp` is on a disk filesystem, its files are captured and classified as regenerable. A tmpfs `/tmp` is skipped like any other tmpfs. Append opens are captured too.

Two hard links modified in place may return as separate files. Capture does not promise power-loss durability or protect against hostile filesystem races. Status: alpha. Keep your usual backups.

Rename-over capture can exceed the 25 µs added-cost target, especially when the
command and supervisor share two SMT threads of one core. On the Ryzen 9 9900X
under WSL2, the release build with synchronous wake-up added 88.75 µs with
`taskset -c 0,1`, compared with 25.31 µs on unrestricted CPUs. These are medians
of three runs of 20,000 operations. Review accepted this performance limit;
capture and undo guarantees remain unchanged. See the M5 review bundle for the full measurement.

Run `cargo test --locked` and `SAQTA_FORCE_PROC_MEM=1 cargo test --locked --test capture` for the normal and forced memory fallback suites. `scripts/overhead.sh` measures a release build on fresh disposable fixtures. Its defaults are 20,000 operations and three repetitions; `N` and `REPS` override them. It is not run in CI.

The design is described in [capture](docs/decisions/0004-capture.md), [journaling](docs/decisions/0005-journal.md), and [undo safety](docs/decisions/0006-undo-safety.md).

The model harness runs 64 cases per property in `cargo test --locked`.
`SAQTA_HARNESS_CASES=5000 cargo test --locked --test harness` runs the nightly
workload. Saved seeds in `tests/harness.proptest-regressions` replay automatically.
Ordinary runs replay the same cases every time: the properties use one fixed
seed, `DEFAULT_SEED` in `tests/harness.rs` ([decision 0049](docs/decisions/0049-ordinary-runs-replay-a-fixed-seed.md)).
`PROPTEST_RNG_SEED` overrides it; never set it to an empty string. The nightly
workflow draws a fresh seed each night and prints it at the top of its log, in
the job summary and in `harness-seed.txt` in the failure artifact. Replay a
seed with the nightly case counts:
`PROPTEST_RNG_SEED=<seed> SAQTA_HARNESS_CASES=5000 SAQTA_HARNESS_RULES_CASES=2000 PROPTEST_MAX_SHRINK_ITERS=20000 cargo test --locked --test harness`.
A manual run of the harness workflow with no input replays the default seed
(the merge check); its `seed` input takes a number or `random`.
Failures keep fixtures, JSON operations, syscall results and journals under
`target/saqta-tests/harness-*`. The harness uses `SAQTA_RULES=off` for explicit undo.
One property, `holds_release_and_undo_keep_every_version`, runs with rules on in
a Git project: agent commands under one session, with hand edits, release, undo
of a release, dismiss and `undo --force` between them. It runs 8 cases by
default and 2,000 nightly; `SAQTA_HARNESS_RULES_CASES` sets its count. The nightly and manual GitHub workflow uploads them
on failure. The fixed-namespace syscall helper and `SAQTA_TEST_ABORT_AFTER` undo
hook exist only in debug builds. Metadata-only changes are outside the model.

M4 decisions cover [resuming undo](docs/decisions/0009-resumable-undo.md),
[retention](docs/decisions/0010-retention.md) and the
[incremental index](docs/decisions/0011-incremental-index.md).
