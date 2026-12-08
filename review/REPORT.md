# m7b-file-tools: report

## What works now (5 lines max)
Every Claude Code Edit, Write, MultiEdit and NotebookEdit call that changes a file is a Saqta command (`Edit src/app.ts`) that `saqta undo` reverses byte for byte.
PreToolUse keeps a copy before the permission prompt. The call is "pending" until an event proves it is over, then Saqta compares the file with the copy and journals the change.
Rejected, refused and failed calls finish with exit code 1, zero effects, and their copy dropped. A copy is never dropped while the call could still write.
A file changed while the prompt waited is detected from Claude Code's `originalFile`: Saqta warns and keeps Claude Code's copy of the replaced text.
Install writes ten hooks. Doctor and re-init tell an M7a install to reinstall. A subagent's rejected Bash call can no longer claim a person's `!` command.

## How it works

**One approved Edit of `src/app.ts`, from PreToolUse to `saqta undo`.**
1. Claude Code fires PreToolUse and runs `saqta hook claude`. `claude::hook::run` reads at most 64 MiB (`read_input`), and `handle` sees `PreToolUse` with a file tool.
   `target` makes the path absolute against `cwd`. `guard` denies protected files as before. If it allows, `calls::pre_tool_use` runs.
2. `calls::open` checks the call index `$SAQTA_HOME/claude/calls/<session>/<tool_use_id>`. An entry means a duplicate PreToolUse: return.
   Otherwise `Journal::start_origin` creates command N with origin "claude", the session, the tool_use_id and the command text `Edit src/app.ts`.
3. `keep_and_record` builds a `Capture` and calls the new `Capture::keep_file` (src/capture.rs). It resolves the canonical path, checks the deny floor and runs the same `keep_copy` as supervised capture.
   The copy lands in `q/main/N/1-<ns>` with mode and mtime kept, and the file's `State` (with its generation) is recorded in a `Kept`. `patch_path` is now a thin wrapper that turns a `Kept` into Codex's one effect, exactly as before.
4. It writes `cmd/N/claude-call.json` once: tool, ids, transcript and its length, the subagent transcript path and length, Claude Code's pid and starttime (`calls::start_time`), and each watched path with its `Kept` and its missing folders.
   Then `write_index` writes the index entry atomically. The hook prints nothing. `journal::load` now reports this command as "pending" (no `end`, no live supervisor, `claude-call.json` present). Undo refuses it, gc keeps it.
5. The person approves. Claude Code writes a temp file and renames it over `src/app.ts` (new inode).
6. PostToolUse runs the hook. `calls::close_tool_use` reads N from the index and calls `calls::close(home, N, How::Post(tool_response))`.
7. `close` takes `cmd/N/claude-call.lock` (flock, 10 ms retries, 5 s). If `end` exists it only removes the index entry. If effects already exist (a closer crashed after appending), it skips straight to finishing.
   Otherwise `decide_all` reads each path with `journal::capture_state` and `decide` applies the effect table: a regular file with the same mode and bytes as the copy is unchanged (`same_bytes`); the same inode with other content is "modify"; anything else is "delete" (with the copy) then "create".
8. `stale` compares Claude Code's `originalFile` with the copy (exact, or without one BOM and with CRLF as LF). They match here, so nothing more.
9. `Journal::append_batch` writes both effects in one write. `write_births` records the birth only of a file the call created. `Journal::finish(0)` snapshots post-states and writes `end`.
   `remove_entry` drops the index entry, and `drop_unused_copies` removes copies no effect names, only after `end`.
10. `saqta undo N` is the normal undo engine: the "create" moves the new file to the undo folder, the "delete" moves the copy back. Mode and bytes return.

**Calls that never report.** A rejection at the prompt sends nothing after PreToolUse. At the next UserPromptSubmit, `calls::sweep` closes every open call of the session for which `calls::answered` finds a `tool_result` in the transcript after the recorded offset, or in the subagent's transcript. PostToolBatch closes listed file-tool calls. Stop and StopFailure close the calls whose `agent_id` equals the payload's (absent: the main thread). SubagentStop closes only that agent's. SessionEnd closes the session's. SessionStart, `saqta gc` and `saqta undo` close calls whose Claude Code process is gone (`calls::gone`: stat missing or another starttime; unknown never closes). A call closed by any event but PostToolUse finishes with exit code 1.

**Bash markers.** `Marker.agent_offset` records the subagent transcript's length. `claude::answered` now reads both transcripts through `result_since`, so a subagent's rejected Bash call is never claimed by the person's identical `!` command. SubagentStop clears that agent's foreground markers (`clear_subagent_markers`).

**Install.** `claude::install::groups` returns ten groups. `check` counts against ten; doctor adds `run saqta uninstall --claude, then saqta init --claude` when fewer match; init on a configured project prints the reinstall advice and changes nothing. Uninstall already removes hook entries by entry, not by group, so an M7a install goes cleanly by both paths.

## Acceptance checklist
| # | Item | Result | Proven by (test name or command) |
|---|---|---|---|
| 1 | Edit journaled and undone | pass | `claude_files::edit_is_journaled_and_undone` |
| 2 | Read-only file keeps mode 444 | pass | `readonly_file_keeps_its_mode` |
| 3 | In-place write is a modify, inode kept | pass (see deviation 3) | `in_place_write_is_a_modify` |
| 4 | Write in new folders, births, R4 sees the birth | pass | `write_in_new_folders_creates_and_undoes` |
| 5 | Write over an existing file | pass (see deviation 2) | `write_over_existing_file` |
| 6 | NotebookEdit journaled | pass | `notebook_edit_is_journaled` |
| 7 | Rejected call pending, refused, kept by gc, closed by the next prompt | pass | `rejected_call_closes_on_next_prompt` |
| 8 | No result stays open; late PostToolUse records | pass | `rejected_call_without_a_result_stays_open` |
| 9 | Symlink refusal changes nothing, both paths watched | pass | `symlink_refusal_changes_nothing` |
| 10 | Identical bytes are no change | pass | `identical_bytes_are_not_a_change` |
| 11 | Stale edit keeps both versions | pass | `stale_edit_keeps_both_versions` |
| 12 | CRLF/BOM not stale; binary not checked | pass | `crlf_and_bom_are_not_stale` |
| 13 | Hard link's other name untouched | pass | `hard_link_other_name_untouched` |
| 14 | Subagent rejection closes from the agent transcript only | pass | `subagent_rejection_closes_from_the_agent_transcript` |
| 15 | SubagentStop closes only its agent | pass | `subagent_stop_closes_only_its_agent` |
| 16 | Stop and StopFailure close main-thread calls only | pass | `stop_closes_main_thread_calls_only` |
| 17 | SessionEnd closes its session only | pass | `session_end_closes_the_session_only` |
| 18 | Gone process closed by SessionStart, gc, undo; wrong start is gone; null start stays | pass | `gone_claude_process_is_closed_by_session_start_and_gc` |
| 19 | Four concurrent closers journal once | pass | `concurrent_closers_journal_once` |
| 20 | Crash after append finishes without duplicates | pass | `crash_after_append_finishes_without_duplicates` |
| 21 | Copy failure warns, records a gap; directory is quiet | pass | `copy_failure_warns_and_records_a_gap` |
| 22 | Guard still denies, opens nothing | pass | `guard_still_denies_and_opens_nothing` |
| 23 | Quiet events print nothing, also malformed | pass | `quiet_events_print_nothing` |
| 24 | Oversized input fails open with a message | pass | `oversized_input_fails_open_with_a_message` |
| 25 | Later change needs `--force`, newer version kept | pass | `edited_file_conflict_needs_force` |
| 26 | Edit then supervised command, undo chain | pass | `edit_then_supervised_command_undo_chain` |
| 27 | Duplicate PreToolUse opens one call | pass | `duplicate_pre_tool_use_opens_one_call` |
| 28 | Ten hooks, `hooks 10/10`, M7a uninstall (both paths), reinstall advice | pass | `claude::init_writes_script_settings_and_registration`, `uninstall_removes_an_m7a_install`, `init_on_old_install_advises_reinstall` |
| 29 | Subagent Bash rejection never claimed; SubagentStop clears its markers | pass | `claude::subagent_rejected_bash_call_is_never_claimed`, `subagent_stop_clears_its_markers` |
| 30 | Codex apply_patch tests unchanged and passing | pass | `cargo test --locked --test codex` (21 passed, file untouched) |
| 9.1 | fmt, clippy, all tests | pass | 369 passed, 1 ignored (main: 336) |
| 9.2 | New tests fail on main | pass | see Evidence below |
| 9.3 | Probe 2 replayed in order | pass | `probe_two_replays_in_order` |
| 9.4 | Hook time for 256 KiB | done | `scripts/file-tool-hooks.py 20`, see Measurements |
| 9.6 | `cargo deny fetch`, review bundle | pass | bundle checks fmt, clippy, test, proc-mem, harness-256, doctor, deny all PASS |

### Evidence: the new tests on main (`1bec84d`)
Run in `git worktree add target/main-wt 1bec84d` with the new and changed test files and the fixtures copied in, `CARGO_TARGET_DIR=target/main-wt-build`. Full output kept in `target/m7b-main-evidence.txt`. The worktree was removed afterwards.
- claude_files: 26 failed, 2 passed (`guard_still_denies_and_opens_nothing`, `quiet_events_print_nothing`, both expected to pass).
- 23 of the 26 fail first with `no command for toolu_...` (main journals nothing for file tools): tests 1 to 20, 25, 26 and the replay test.
- `copy_failure_warns_and_records_a_gap`: left `""`, right the couldn't-keep `systemMessage`.
- `duplicate_pre_tool_use_opens_one_call`: left 0 commands, right 1.
- `oversized_input_fails_open_with_a_message`: broken pipe (main stops reading at 16 MiB).
- claude.rs: 5 failed. `init_writes_script_settings_and_registration` (PostToolUse matcher "Bash"), `init_merges_existing_settings_and_hooks` (Stop has 1 group, not 2), `init_on_old_install_advises_reinstall` (no advice line), `subagent_stop_clears_its_markers` (`toolu_fore` still pending), `subagent_rejected_bash_call_is_never_claimed` (the person's command was held: `[saqta 1] Restored 1 file with uncommitted edits`).
- `uninstall_removes_an_m7a_install` passes on main, as expected: an M7a install is what main writes.

### Existing tests changed
- `init_writes_script_settings_and_registration`: asserts the ten groups and `hooks 10/10` (asked by the prompt).
- `init_merges_existing_settings_and_hooks`: Saqta now adds its own Stop group, so `Stop == existing` became `Stop[0] == existing Stop[0]` and two groups. It still proves the person's Stop hook survives.
- `tests/common/mod.rs`: the sandbox also strips `SAQTA_TEST_ABORT_CLOSE` from the inherited environment.
- `guard_denies_protected_file_edits` is unchanged. Its allowed edits now open one journal (they share one tool_use_id, so the duplicate rule opens only one); its assertions are about stdout and the log and still hold.

## Decisions
- [0032 Claude Code's file tools](../docs/decisions/0032-claude-code-file-tools.md): journal at PreToolUse, decide by observing when an event proves the call is over, stale check, pending status.

## Measurements
Release build, 256 KiB file, 20 runs, two runs of `scripts/file-tool-hooks.py 20`. AMD Ryzen 9 9900X (24 threads), WSL2, kernel 6.18.58.1-microsoft-standard-WSL2, ext4.

| Hook | Median | Max |
|---|---|---|
| PreToolUse (open: journal, copy, call file, index) | 2.2 ms, 2.2 ms | 5.5 ms, 5.7 ms |
| PostToolUse (close: compare, append, finish) | 1.6 ms, 1.7 ms | 1.9 ms, 2.4 ms |

## Deviations from the prompt
1. Test 4's R4 check (a later `saqta exec --session` deleting `.env.local` is not held) runs inside `write_in_new_folders_creates_and_undoes` through a helper. As a control, the person's own `.env.prod` deleted the same way is restored with exit 77.
2. Test 5: fixture05's real `originalFile` is `one\nTWO\nthree\n`, because the probe ran fixture02 first. Starting from the probe's original file would make it a stale case. The test replays fixture02, then fixture05; undoing both returns `one\ntwo\nthree\n`.
3. Test 3: undo of a modify moves the file through the undo folder, which a mode 555 folder refuses. The test asserts that the first undo fails with Permission denied and changes nothing, then makes the folder writable and runs `saqta undo ID --resume`, which restores the bytes with the same inode.
4. Test 8: there is no PostToolUse payload for fixture03. The test uses fixture02's, with the tool_use_id and `originalFile` changed.
5. Tests 7 and 8: the recorded UserPromptSubmit is from probe 2. The tests move it to session 1 (`session_id`, `transcript_path`).
6. Test 18: the hook's parent is the test process, so a gone process is made by editing `claude-call.json` (`claude_pid` of a reaped child, or `claude_start` plus one).
7. A call whose main transcript did not exist at PreToolUse (null offset) is read from 0 at UserPromptSubmit. The prompt only defines 0 for the agent transcript. Tool use ids are unique, so an older result can't exist.
8. A deny-floor path has `before: null` and `failed: true`, so the table's "absent" rows don't fit it. `decide` gives it "not protected" if something exists now, else nothing. Never a create.
9. Births are recorded for every watched path that did not exist and is now a regular file, the link target included, not only the "target" role.
10. The fault switch is a new `SAQTA_TEST_ABORT_CLOSE` (debug builds only), because `SAQTA_TEST_ABORT_AFTER` counts undo steps.
11. `remove_entry` removes an index entry only while it still names the same command.
12. A file-tool PreToolUse without `cwd`: the guard still runs for an absolute path, then the hook prints the couldn't-keep message with reason `missing cwd` and opens nothing.
13. `claude-call.json` is part of the log cache's source stamp, and the summary version went from 3 to 4, so a row cached as "incomplete" in the instant before the call file existed can't hide "pending".
14. `saqta gc --dry-run` doesn't close gone calls, because closing writes the journal.
15. If the copy can't be read for the stale check, the check is skipped and logged instead of failing the close. A file that can't be read for comparison counts as changed, so the change is recorded with its copy.
16. A leftover `replaced-<seq>` from a closer that crashed before appending is replaced: no effect refers to it yet.
17. A close that finishes after a crashed closer uses the exit status of the event that finished it, so it can say 1 although PostToolUse had fired.
18. Added `scripts/file-tool-hooks.py` for 9.4, and the unit test `agent_transcript_follows_the_live_layout`.

## Known gaps and risks
- Undo of an edit Claude Code wrote in place in a read-only folder needs the folder writable. It stops before changing anything, and `--resume` finishes later (documented).
- Stale case: undo also removes the person's change made while the prompt waited. Saqta warns and keeps Claude Code's text, but builds no restorable version from it.
- Two file-tool calls on the same file at once: the second call's copy can predate the first call's write, so the first call's output survives only as Claude Code's replaced text from the stale check. Not seen in the probes; Claude Code ran file edits one at a time there.
- If PostToolBatch ever arrived before PostToolUse, the call would finish with exit code 1 and no stale warning. Not seen in the probes.
- `calls::gone` assumes a hook's parent is Claude Code itself, as measured in 2.1.339. If a version put a short-lived process in between, SessionStart, gc or undo could close a call early. A file changed after such a close would not be journaled.
- MultiEdit is matched but untested live: it does not exist in 2.1.339.
- The subagent transcript path is the 2.1.339 layout. A different layout means rejected subagent calls close only at PostToolBatch, SubagentStop or SessionEnd.
- An open call keeps its copy until it closes. A crashed Claude Code leaves calls pending until the next SessionStart, gc or undo.

## Questions for review
1. Should undo of a stale edit offer a way to reapply the person's change from `replaced-<seq>`, or is the warning enough?
2. Is recording births for a "link target" right, given Claude Code refuses symlink targets today?
3. Should undo learn to restore a modify in place when the folder is read-only, instead of needing `--resume` after a chmod?
4. Is exit code 1 for a call closed by a batch, Stop or SessionEnd the right signal in `saqta log`, or should such calls get their own status word?

## r1
### Fixes
1. `in_place_write_is_a_modify` decided by the user's permissions, so it failed as root (or with CAP_DAC_OVERRIDE, or in a user namespace mapped to root): root ignores the mode 555 folder and the first undo succeeds. The test now probes with `folder_refuses_writes` after the call closes. When the folder refuses writes, it keeps r0's assertions: the first undo fails with Permission denied and leaves `A\n`, then `undo --resume` succeeds after the folder is made writable. Otherwise it prints `SKIP: a mode 555 folder does not stop this user (root or CAP_DAC_OVERRIDE); checking a plain undo` and asserts that a plain `saqta undo ID` succeeds. Both branches end with `a\n` and the same inode.
2. `saqta undo ID --dry-run` closed a pending call whose Claude Code process was gone: it wrote `end` and `post.log` and dropped the copy. `restore::run` now closes gone calls only without `--dry-run`. A dry run refuses a pending call, and when the process is gone (`calls::is_gone`) the message adds `. Claude Code has exited, so `saqta undo ID` without --dry-run records it first`. `docs/claude-code.md` now says dry runs change nothing and refuse a pending call.
3. `docs/claude-code.md`: init adds "three things", not four.

### Evidence
`unshare -r true` works on this machine (uid 0 inside). Outputs are in `target/m7b-r1-evidence/`.

| Run | Result |
|---|---|
| r0's `in_place_write_is_a_modify` under `unshare -r` | FAILED at tests/claude_files.rs:393, `assertion failed: !o.status.success()` (reproduces the review) |
| r0's test, normal user | ok |
| r1's test under `unshare -r` | ok, printed the SKIP line (plain undo, inode kept) |
| r1's test, normal user | ok, no SKIP line (refusal branch, then `--resume`) |
| new `dry_run_never_closes_a_pending_call` against r0 (r0 bundle source under `target/`, own `CARGO_TARGET_DIR`) | FAILED at the first assertion, `assertion failed: !o.status.success()`: r0's dry run exits 0 |
| new test on r1 | ok |

The r0 copy and its build folder were removed afterwards.

### New test
`dry_run_never_closes_a_pending_call`: a pending call whose process is gone. `undo --dry-run` fails with the pending message and the "Claude Code has exited" hint. The command stays pending with no `end` and its copy still in `q/main/ID/`. A real undo then exits 0 and the command is finished with zero effects. A dry run on a call whose process is alive fails with the pending message and no hint.

### Test count
370 passed, 1 ignored (r0: 369). `tests/claude_files.rs`: 29 tests.
