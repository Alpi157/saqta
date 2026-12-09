# m7c-models: report

## What works now (5 lines max)
Two TLA+ models of the Claude Code integration live in `docs/models/`. TLC gives the expected outcome for all eleven configs.
`scripts/check-models.sh` runs in a new CI job and in every review bundle. Each rejected shortcut maps to a test that replays it against the real binary.
The Codex hook denies an apply_patch to a protected file. The guard and capture read patch headers at least as leniently as Codex does (round 1).
A path with `..` is captured and checked in both readings, by text as current Codex does and through the kernel as an older Codex would (round 2). Claude Code's guard gets the same rule.
Two gaps remain: Claude Code's file-call capture of `..` paths, and `canonical_target`. See known gaps.

## How it works

**TLC, a spec and a config.** A spec (`docs/models/ClaudeFileCalls.tla`, `ClaudeMarkers.tla`) describes a small world: Claude Code's calls, the file, the person and Saqta's records. It lists every step that can change that world. A config fixes the CONSTANTS, and the constants choose a design. TLC visits every state that any order of steps can reach within the bounds, and checks the rules in each one. With one worker it searches breadth first, so the first violation it reports is a shortest one. `scripts/check-models.sh` compares each config's outcome with `docs/models/expected.txt`.

**The five rules.**
- NeverDropWhileWritable: Saqta never throws away a copy while its call could still write the file.
- EveryWriteIsKept: if the tool wrote the file, the old version is in the journal.
- NothingLeftOpen: after Claude Code is gone and a later session has started, no call is still open.
- YourCommandsStayYours: a `!` command you type is never taken for Claude's, so the rules never hold it.
- ClaudesCommandsGetRules: every command Claude runs gets Claude's rules.

**One shortcut end to end: decide-by-event.** The shortcut says: do not look at the file when a call closes. PostToolUse means "changed", any other event means "unchanged" (`Observe = FALSE`, so `Journals(c, how)` is `how = "post"`).
TLC's counterexample has four steps on the main thread's call:
1. PreToolUse: a record opens and the copy is taken.
2. Approve.
3. Write: the file changes.
4. SessionEnd: it arrives before PostToolUse, so the shortcut drops the copy. EveryWriteIsKept is violated.

`write_without_post_tool_use_is_recorded` (`tests/claude_files.rs`) plays this with the payloads Claude Code 2.1.339 sent:
1. `p.pre("toolu_fixture02")` runs `saqta hook claude` with the real PreToolUse for an Edit of `edit-me.txt`.
2. Approval has no hook, so there is nothing to send.
3. `replace_like_claude` writes a temp file and renames it over the target.
4. A SessionEnd for the same session follows. In the binary, the `"SessionEnd"` arm of `claude::hook` calls `calls::sweep`, which reaches `calls::close` with `How::Event`. `decide_all` reads the file itself and records delete and create.

The test also plays the crash form: a write, a dead Claude Code pid, then SessionStart (`calls::gone`). Both commands finish with exit code 1, hold the old bytes, and undo restores them.

**The Codex guard** (`src/hook.rs`, `("apply_patch", "PreToolUse")` arm of `handle`). It takes the paths that `patch_paths` finds and joins them to the payload's `cwd`. Before anything is journaled it loads `paths::Protected` for the canonical store and asks `claude::hook::protected_target` about each path, both as written and with symlinks resolved. On the first protected path it prints `hookSpecificOutput` with exactly `hookEventName`, `permissionDecision: "deny"` and `permissionDecisionReason`, and returns. No command is opened. `Capture::keep_file` still refuses to copy a protected patch path, as a second line.

**Reading headers** (`patch_paths` in `src/hook.rs`, round 1). Codex trims each line before it matches a header, and accepts CRLF line ends, blank lines around the patch and a `<<'EOF'` wrapper. `patch_paths` trims every line with `str::trim`, matches the four markers and needs no envelope. Any line Codex takes as a header is therefore one for Saqta too, with the same path text: envelope and wrapper lines match no marker, so they can't hide anything. Inside an update hunk Codex only trims the end of a `Move to` line, which is stricter than what Saqta does. A line-for-line port would follow one Codex version and fail open on a later, more lenient one. A path with a NUL can't exist, so it is skipped and the rest of the patch is still kept. The one cost: header text in an update's context lines counts as a header. That file gets a copy it didn't need, or the patch is denied if the file is protected. Undo still works (`header_text_in_context_lines_is_kept_and_undo_still_works`).

**Two readings of a path with `..`** (round 2). Current Codex removes `..` by text (`PathUri::join`), so `link/../x` is `x`. An older Codex lets the kernel do it, and the kernel follows `link` first. Saqta can't tell which runs, so it uses both.
- Capture, `src/hook.rs`. `patch_targets` returns the path as it is when it has no `..`, which keeps today's effects (R5). Otherwise it returns the reading by text (`normalize`) and the kernel reading (`kernel_reading`: the folder through `fs::canonicalize`, the name as written). If the folder can't be reached, only the reading by text is used (R6). No target holds `..`, so capture never records a path nobody names (R3), and `canonical_target` never sees `..` from a Codex patch. `capture_targets` collects the targets and keeps one per file, using `file_key` (the folder resolved, the name kept) (R2).
- Guard, `claude::hook::protected_target`. It now checks three things: the path by text, the kernel's reading, and the kernel's reading of the path by text (the new one). Each follows symlinks through `resolve`. That last check denies `link/../alias` when `alias` points at a protected file.
- One rule for two guards. The Codex hook gives `protected_target` the joined path with its `..`, and Claude Code's `guard` gives it the tool's path. Both get the same three checks from one function, so the rule lives in one place.

## Acceptance checklist
| # | Item | Result | Proven by (test name or command) |
|---|---|---|---|
| 1 | The 23 round-1 files that round 2 may not change still match | pass | E3, `r2/unchanged-files.txt`: 23 OK. `src/capture.rs` and `src/claude/calls.rs` have no diff against `HEAD` |
| 2 | check-models prints eleven `ok` lines, exit 0 | pass | `scripts/check-models.sh` |
| 3 | Counterexample sequences match the README | pass | `target/m7c-evidence/counterexamples.txt`, quoted below. Final states also show the main, sub or bg call each README row names |
| 4 | CI `models` job added, `check` job unchanged | pass (not yet run on GitHub) | `git diff --numstat .github/workflows/ci.yml`: 13 added, 0 removed |
| 5 | `models PASS` in the bundle summary | see this bundle | `SUMMARY.txt` (the bundle runs after this report is written) |
| 6 | The two replay tests pass | pass | `write_without_post_tool_use_is_recorded`, `waiting_subagent_call_survives_stop_and_prompt` |
| 7 | Each replay test fails under its shortcut | pass | 10.3: `left: []`, `right: ["delete", "create"]`. 10.4: `left: "finished"`, `right: "pending"` |
| 8 | `models_name_real_tests` passes, and fails on a rename | pass | 10.5: `docs/models/README.md names claude::background_marker_survives_the_batch, but tests/claude.rs has no fn background_marker_survives_the_batch` |
| 9 | `patch_to_protected_files_is_denied` passes; both patch tests fail without the guard | pass | Round 0, with `HEAD`'s `src/hook.rs`: both fail with `left: ""`, `patch_add_update_delete_move_and_undo` passes |
| 10 | Nothing left behind (round 0) | pass | `src/claude and tests/claude.rs unchanged`, 28 OK, claude_files 31, codex 22, models 1 |
| 11 | fmt, clippy, 378 tests (round 1) | pass | fmt and clippy clean; `cargo test --locked`: 378 passed, 0 failed, 1 ignored across 16 binaries (codex 25) |
| 12 | The three new tests fail on round 0's `src/hook.rs` | pass | `r1/tests-on-r0.txt`: `left: ""`; a panic in `last_id` (`tests/common/mod.rs:501`); `left: ["modify"]`, `right: ["delete", "modify"]` |
| 13 | The round-0 probes no longer get through | pass | `r1/codex-header-probe.txt`: exact, leading space, trailing space, blank line and `<<EOF` all DENIED; `ordinary ` records `delete` with a copy |
| 14 | The models still give the same outcomes | pass | `scripts/check-models.sh`: the same eleven `ok` lines as round 0, rechecked in round 2 |
| 15 | T1: a patch with `missing/../ordinary` and `link/../ordinary` keeps two deletes with copies, nothing through `missing`; undo restores the tree and the other folder's file still holds B | pass | `codex::dotdot_patch_paths_keep_both_readings` |
| 16 | T2: `link/../alias`, `inlink/../hooks.json` and `missing/../.codex/hooks.json` are denied with no command opened; `link/../ordinary` is not denied | pass | `codex::dotdot_patch_paths_to_protected_files_are_denied` |
| 17 | T3: Claude Code's guard denies an Edit of `dirlink/../link.json` (and a Write of `dirlink/../cfg/settings.local.json`) | pass | new cases in `claude::guard_denies_protected_file_edits` |
| 18 | T1 to T3 fail on round 1's `src/hook.rs` and `src/claude/hook.rs` | pass | E1, `r2/tests-on-r1.txt`. T3: `left: ""` for `Edit dirlink/../link.json`. T2: `left: ""` for `link/../alias`. T1: effects were `create .../project/missing/ordinary` with no copy and no effect for `project/ordinary` |
| 19 | Each test depends on the right file | pass | E1b and E1c: with round 1's `claude/hook.rs` T2 and T3 fail and T1 passes; with round 1's `src/hook.rs` T1 fails and T2 and T3 pass |
| 20 | The `..` probe no longer gets through | pass | E2, `r2/dotdot-probe.txt`: `missing/../ordinary` and `link/../ordinary` keep a copy of `ordinary`, `link/../alias` is DENIED. The extra `create outside/ordinary` is the kernel reading's file, which doesn't exist there |
| 21 | fmt, clippy, 383 tests | pass | `r2/evidence-run.txt`: 383 passed, 0 failed, 1 ignored (378 plus five new test functions: three unit tests in `src/hook.rs`, two in `tests/codex.rs`; T3 is inside an existing test) |

Counterexample sequences (each starts at `Initial`):

```
ClaudeFileCalls-decide-by-event          PreToolUse Approve Write SessionEnd
ClaudeFileCalls-no-gone-sweep            PreToolUse Crash NextSession
ClaudeFileCalls-prompt-closes-all        PreToolUse Stop UserPromptSubmit
ClaudeFileCalls-stop-closes-all          PreToolUse Stop
ClaudeMarkers-background-any-result      PreToolUse Approve Start
ClaudeMarkers-batch-clears-background    PreToolUse Approve PostToolBatch Start
ClaudeMarkers-no-agent-transcript        PreToolUse Reject PersonTypes
ClaudeMarkers-no-markers                 PersonTypes
ClaudeMarkers-no-transcript-check        PreToolUse Reject PersonTypes
```

## Decisions
- [0033](../docs/decisions/0033-codex-patch-guard.md): deny Codex patches to protected paths.
- [0034](../docs/decisions/0034-design-models-in-ci.md): keep the design models in the repository and check them in CI.

## Measurements
Machine: AMD Ryzen 9 9900X, 24 threads, WSL2, kernel `6.18.58.1-microsoft-standard-WSL2`. Java: `openjdk version "21.0.13.1" 2026-11-17`.

- `check-models.sh`: 10.1 s with the TLC download, 8.7 to 10.5 s with it cached.
- Distinct states, in `expected.txt` order: 5978, 96, 70, 18, 52, 7982, 3, 25, 57, 67, 189.
- `cargo test --locked` (round 2): 383 passed, 1 ignored, 38 s wall. codex 27 tests in 1.87 s, claude 47 in 4.58 s, claude_files 31 in 2.02 s.
- Skips printed here: tmpfs mount (needs root), pnpm, pytest, backing-device collision (twice).

## Known gaps and risks
- The Codex guard is not live-tested. There is no Codex subscription to test with.
- **Claude Code's file-call capture of a `file_path` with `..`** (`claude::calls::keep_and_record`) is unchanged. Only the guard got the second reading. Which file Claude Code writes, by text or through the kernel, needs a live probe.
- **`canonical_target` in `src/capture.rs`** still drops a `..` that walks up past a folder that doesn't exist, so it can name a path nobody touches. Codex patches no longer reach that branch. Claude Code's file-call capture still can.
- The kernel reading comes from `fs::canonicalize` (glibc `realpath`). It follows symlinks in order, but it does not check that the kernel would let it step through a folder before `..`. It can name a file the real kernel would refuse. The extra copy is harmless.
- A kernel-reading file that doesn't exist gets a `create` record. If an older Codex creates it, undo removes it. Otherwise undo finds nothing.
- A patch for another environment (`*** Environment ID:`) is read against the local disk, so it can get unneeded copies or a needless denial.
- The hook reads at most 16 MiB of input. A larger payload fails open.
- Header text in an update's context lines can cause an unneeded copy or a needless denial.
- The models check the design, not the Rust code. The replay tests connect the two.
- The models assume: each Bash call has its own command text; you can't type a `!` command while a permission prompt is open; a prefix starts within milliseconds of approval; one file per file-tool call; Claude Code behaves as measured on 2.1.337 and 2.1.339.
- If Codex sends PostToolUse for a denied patch, `hook.log` gets one harmless line. It is `no matching patch PreToolUse`, or `No such file or directory` when the store has no command yet (round 0 of this report named only the first).
- `models` needs the network once per checkout. A bundle run in an offline sandbox with no cached jar will show `models FAIL`, unless `TLA2TOOLS` points at a copy.
- `target/m7c-evidence/` is not copied into the bundle. The key lines are quoted here.

## Questions for review

**Round 1's question is answered.** Both readings are now kept and checked (R1 to R6). Claude Code's guard got the missing check through `protected_target` (R4). Its file-call capture and `canonical_target` are left as the prompt said.

**1. R2 and R5 meet.** `capture_targets` keeps one target per file, found with `file_key`, for every path, not only for paths with `..`. Two headers that name one file through different symlinked spellings used to give two effects. They now give one. I read that as R2 ("two headers name the same file"). If R5 should win for plain paths, `file_key` would apply only to targets that came from a path with `..`.

**2. Should a missing kernel-reading file get a `create` record?** Probe row 3 shows `create outside/ordinary` when that file doesn't exist. I kept it: R1 wants a create for a missing file, and it lets undo remove a file an older Codex creates there. It costs one extra row in `saqta show`.

**3. Is `fs::canonicalize` close enough to the kernel's reading?** See the third known gap. I added `unreadable_folder_leaves_the_reading_by_text` for the case where it does fail (looking inside a closed folder). A reading that succeeds where the kernel would refuse only adds a copy.

**Deviations from the prompt.**
- No content of the prompt is contradicted. The prompt gave no code, so every function, test name and comment is mine.
- Extra tests beyond T1 to T3: three unit tests in `src/hook.rs` (`patch_targets_keep_both_readings_of_dotdot`, `capture_targets_name_each_file_once`, `unreadable_folder_leaves_the_reading_by_text`), a control patch in T2, and a Write case in T3. No existing assertion was changed. `git diff --numstat tests/claude.rs` shows additions only.
- clippy failed twice on my own new unit-test code (`cloned_ref_to_slice_refs`, `non_octal_unix_permissions`). I fixed only that test code and reran E1 to E4 on the final files, so the checksums in `r2/sums-r2.txt` and `r2/sums-changed.txt` are the final ones.
- My first version of the unreadable-folder test assumed the wrong thing about `realpath` and failed. It left two folders under `target/saqta-tests/`. I removed them (after `chmod`), and rewrote the test.
- E1 ran with `--no-fail-fast`, because plain `cargo test` stops at the first failing binary and the Codex tests never ran. I also ran the two halves separately (E1b, E1c) to show which file each test depends on.
- The ADR is 292 words by `wc -w`, which counts the heading marks.
- No network was used this round. Round 0's `curl` of two public Codex parser files is the only extra network use of the whole task.
- Round 2's probes and scripts are in `target/m7c-evidence/r1/` and `r2/`. Small helper scripts are in the session scratchpad.
