# dogfood2-fixes: report

## What works now (5 lines max)
Discarding the agent's own versions no longer holds: a version chain or file lineage proves whose a version is (dogfood 214).
Paths through `/proc/self`, `/proc/thread-self`, `/dev/fd/N`, `/dev/stdout` and process links are kept, undone and checked by the deny floor.
Thread `comm` writes and pipes record nothing (224, 229). Racing mkdirs (230) and parallel tree removal leave no false gaps.
Every hold message except R1 says the command ran to the end and only the listed files were put back.

## How it works
**Part A, whose change is it.** `classify::evaluate` (`src/classify.rs`) marks each change that a rule or the kept notice would act on (`needs_owner`). `assign_owners` sends those to `ownership::decide` (`src/classify/ownership.rs`), which loads the session's earlier commands once through `History::load` (`src/classify/history.rs`). Person commands only supply the files they touched. For each discarded version, `Walk::run` follows the version chain backwards. It finds the agent command whose post-state equals the version (dev, ino, size, mtime and incarnation markers), then continues from what that command started with (`origin`: an in-place edit, a creation, or a move). The chain ends at an absent file, or at content Git has (`git_known`: index stat shortcut first, then one `hash-object` batch per repository). Untracked files can also pass `lineage`: an agent command created the file at a path that was absent, and no person command touched it. The answer, its test and its command ids go to `agent-changes.json`, shown as `agent_changes` by `saqta show ID --json`. R2 gained `!c.agent`. The old `hold::prior` and `prior_created` shortcuts are gone.

**Part B, /proc.** `context::resolve_from` passes a lookup to `procfs::resolve` when openat2 fails with EXDEV (a magic link) or the parent folder is procfs. On ENOENT it passes to `procfs::resolve_missing`, which keeps the original error unless the walk entered procfs. The walk (`Walk::run`, `src/capture/procfs.rs`) goes one component at a time. `self` becomes the traced thread's tgid and `thread-self` becomes `<tgid>/task/<tid>`. Every link in a process folder is opened as a magic link, and `object` finds the reached file again by name and inode. Pipes, sockets, terminals and unnamed files give `Outcome::Nameless`, which records nothing. The tgid lookup checks the mount and PID namespaces lazily. Elsewhere, `Outcome::Unknown` carries readings from the path text, and `handle_targets` refuses the call when any reading falls under the deny floor. `procfs::reaches` decides by `statfs` type, cached per (device, mount), and only for anonymous devices.

**Part C, missing paths.** `MissingParent::watch_from` (`src/capture/context.rs`) watches every ancestor for one name only: the next component on the path. `sys::entry_stayed_missing` (`src/sys/files.rs`) is defeated only by that name being created or moved in, an overflow, or an unmount. It reads the whole queue, up to 256 reads. `MissingParent::watch_entry` covers a delete or rmdir whose entry vanished between stat and copy. A create whose folder is missing is held as `Attempt::Create` and journaled only once proven failed.

**Part D.** `Rule::message` (`src/rules.rs`) adds the "ran to the end" line for every rule but R1.

## Step 0 findings (read-only journal)
- 214: Claude origin, session `c63267f2-…`, held by R2, exit 77. Command: `git restore apps/play/test/helpers.ts && git clean -n && git clean -f apps/play/test/graph-cache-experiment.ts && …`. Earlier in the same session, Claude Write/Edit calls made the file, an agent command committed it, and an agent `cat >> … <<'EOF'` appended to it. File calls and Bash carry the same session id.
- Claude Write and Edit replace the inode (temp file plus rename), measured with a probe. A1 and A6 replay that.
- 224 and 229: 14 and about 210 records of `not protected /proc/self/task/<tid>/comm: No such file or directory`, from Node worker threads naming themselves.
- 230: two records of `not protected apps/web/dist/assets: No such file or directory`. Two vite threads ran `mkdir dist/assets` before `dist` existed, then made `dist`. This was not a parallel removal, so the prompt's premise for Part C was wrong. Both the real cause and the prompt's scenario are fixed.

## Acceptance checklist
"Main" is the result in the 9591af9 worktree with these tests copied in (`target/dogfood2-evidence/e1-main.txt`).

| # | Item | Result | Main | Proven by |
| --- | --- | --- | --- | --- |
| A1 | 214 replay, Claude origin: no hold, no notice | pass | fails: R2 holds `src/helpers.ts` | `claude::discarding_the_agents_own_append_after_a_write_and_commit_is_silent` |
| A2 | person edit after agent append holds | pass | passes | `rules::a_person_edit_after_the_agents_append_holds_on_discard` |
| A3 | own append or sed, then checkout or restore: silent | pass | fails: R2 holds | `rules::discarding_the_agents_own_append_or_sed_is_silent` |
| A4, A4b | agent append or sed on person's dirty file holds, both edits back | pass | passes | `rules::the_agents_append_to_a_persons_dirty_file_holds_with_both_edits` |
| A4c | sed on 3 person untracked files, then delete: R3 | pass | **fails: no hold (exit 0)** | `rules::sed_on_a_persons_untracked_files_does_not_make_them_the_agents` |
| A5 | other session holds; person `!` between holds | pass | passes | `rules::another_sessions_change_is_not_this_agents`, `claude::a_persons_bang_command_between_append_and_discard_holds` |
| A6 | Claude Write + Edit (new inode) precious, agent rm: silent; person-made precious holds | pass | fails: R4 holds `data.sqlite` | `claude::a_precious_file_the_agent_wrote_and_edited_is_its_own` |
| A7 | gap record, open file call: hold | pass | passes | `rules::a_gap_in_the_agents_history_leaves_the_change_the_persons`, `claude::an_open_file_call_on_the_path_leaves_the_change_the_persons` |
| A8 | mixed: only person's restored and listed | pass | fails: both listed | `rules::one_command_discarding_both_kinds_restores_only_the_persons` |
| A9 | moved into folder then deleted: person's R3, agent's silent | pass | passes | `rules::moving_files_into_a_folder_then_deleting_it_keeps_whose_they_were` |
| A10 | background job logs: no hold | pass | fails on the evidence line (`agent_changes` null) | `rules::a_background_jobs_growing_logs_stay_the_agents` |
| A11 | Codex patch + Bash same session silent; other session holds | pass | fails: R2 holds | `codex::discarding_a_patch_of_the_same_session_is_silent` |
| B1 | thread comm writes record nothing | pass | fails: 8 `not protected` (worker threads) | `capture::thread_comm_writes_record_nothing` |
| B2 | six spellings kept and undoable | pass | fails: nothing kept, or `not protected` | `capture::truncation_through_proc_spellings_is_kept_and_undone` |
| B3 | spellings and another process's root/cwd at Saqta config: blocked | pass | fails: 6 of 8 not refused | `capture::proc_spellings_of_saqta_config_are_refused` |
| B3b | other namespace: refused at floor, else `not protected` | pass | fails | `capture::proc_spellings_in_another_namespace_still_meet_the_deny_floor` |
| B4 | pipes, /dev/stderr, procfs, sysfs, /dev/null: nothing | pass | passes | `capture::pipes_terminals_and_pseudo_files_record_nothing` |
| C1 | two parallel removals of 300 files: GAPS 0, undo restores all | pass | fails: 8/8 rounds (rm -rf vs xargs), 4/8 (Python threads), 0/8 (two rm -rf) | `capture::parallel_removal_of_one_tree_leaves_no_gaps` |
| C1b | 230 replay, racing mkdirs: no gaps | pass | fails 10/10 rounds | `capture::racing_recursive_mkdirs_leave_no_gaps` |
| C2 | proof survives deleted and moved folders | pass | fails | `capture::context::tests::missing_parent_proof_survives_deleted_and_moved_folders` |
| C2 | old transient-race unit test | pass | passes | `missing_parent_observation_keeps_a_transient_race_visible` |
| D1 | exact R2 message; R1 unchanged | pass | fails (no new line) | `rules::checkout_hard_reset_restore_and_removal_have_the_exact_r2_message`, R1 messages in `rules.rs` |
| E2 | fmt, clippy, test, models | pass | | review bundle `checks/` |

21 other tests on main fail only because their pinned hold message lacks the new line.

## Decisions
- [0035](../docs/decisions/0035-agent-owned-versions.md): a version is the agent's by version chain or file lineage.
- [0036](../docs/decisions/0036-proc-links-and-the-deny-floor.md): paths through /proc resolve as the traced thread sees them.
- [0037](../docs/decisions/0037-missing-path-proof.md): the missing-path proof survives folders going away; creates can't lose data.

## Measurements
AMD Ryzen 9 9900X, 24 threads, 15 GiB, WSL2 kernel 6.18.58.1-microsoft-standard-WSL2. Release builds of main (9591af9) and this branch.

**E3, assessment cost** of one agent `git checkout -- .` (wall time of the whole command, median of 5; `scripts` in `target/dogfood2-evidence/e3.py`):

| History | Main | This build | Ownership time | Earlier commands read | Git processes |
| --- | --- | --- | --- | --- | --- |
| wide: 50 commands, 180 files | 0.633 s, R2 holds and restores 180 | 0.080 s, silent | 3.7 ms | 50 of 50 | 0 |
| deep: 200 commands, same 20 files | 0.093 s, holds | 0.094 s, silent | 57 ms | 200 of 200 | 0 |

The ownership time comes from `ownership-stats.json`, written by `assign_owners` (`Instant` around `decide`). Main has no matching timer, so the comparison is the full command. Every chain ended at a version the index stat shortcut proves, so nothing was hashed. A command with no change that needs a test writes no stats file and reads no earlier command (checked with 30 earlier commands).

**Capture overhead**, `scripts/overhead.py`, N=20000, with `SAQTA_RULES=off`, because the script predates the rules and R1 now stops its 20,000 deletes on both builds. Medians in ms, main against build: deletes 872 / 865, creates 1941 / 2015 (rerun with 7 reps: 1997, 1984 / 1961, 1990), rename-overs 1434 / 1615 (rerun: 1476, 1467 / 1531, 1434), read-only stats 46 / 48, git status 36 / 28. The differences are within run-to-run noise. `exec::overhead_p95_is_below_fifty_milliseconds`: main median 6.70 ms, p95 7.00 to 7.06 ms; build median 6.69 to 6.72 ms, p95 7.02 to 8.78 ms over three runs (one outlier). `tests/speed.rs`: 15 of 15 pass on both.

**E4, /proc** (`target/dogfood2-evidence/e4.md`, sandbox with HOME, XDG_* and SAQTA_HOME inside it):

| Spelling | Main | This build |
| --- | --- | --- |
| truncate /proc/self/fd/3, /dev/fd/3, /dev/stdout | nothing journaled, not undoable | kept, undo restores |
| truncate /proc/self/root, /proc/self/cwd, /proc/thread-self/root | `not protected` (EXDEV) | kept, undo restores |
| pipes, /dev/stderr, /proc/self/comm, /dev/null | nothing | nothing |
| worker threads, /proc/self/task/<tid>/comm | `not protected` x4 | nothing |
| Saqta config via /proc/self/fd/3, /dev/stdout, /proc/self/root | **truncated** | blocked, unchanged |
| config, `unshare -Urm` or `-Urpf --mount-proc` | **truncated** | blocked, unchanged |
| app.ts, `unshare -Urm` /proc/self/root | `not protected` | `not protected` (by design) |

## Known gaps and risks
- Ownership limits, documented in `docs/rules.md`. Unseen reads and copies count as the agent's. A person's in-place editor edit of an agent-created untracked file passes file lineage. A same-size edit in one clock tick looks unchanged. A whole-file rewrite over the person's version holds. A new Claude Code session is a new scope.
- A background job's file created after its foreground ended counts by its create call when born within 1 s of it. An unseen process replacing the file within that second would pass. Without this, A10 failed about 1 run in 20 under load.
- In another mount or PID namespace, /proc paths stay `not protected`; the deny floor still refuses them.
- A mount appearing on a path during a call isn't seen by the missing-path proof, as before. Past 256 inotify reads, the gap stays.
- `scripts/overhead.py` doesn't set `SAQTA_RULES=off`. Its deletes workload now exits 77 under the rules on main too. I didn't change the script.
- `target/main-wt` still holds the copied tests, so `git worktree remove target/main-wt` will refuse without `--force`. I left it in place.

## Questions for review
1. I made no commits: the prompt forbids `git add` and `git commit` here. Suggested commits are below. `src/capture.rs`, `src/capture/context.rs`, `tests/capture.rs`, `tests/rules.rs` and `docs/rules.md` mix parts and need `git add -p`.
   - Part A, `classify: decide whose version a command discarded`: `src/classify.rs`, `src/classify/{history,ownership,index}.rs`, `src/journal.rs`, `src/hold.rs`, `src/supervisor.rs`, capture's `prior_created` removal, `tests/{claude,codex}.rs`, A tests in `tests/rules.rs`, ADR 0035, `docs/claude-code.md`, the ownership section of `docs/rules.md`.
   - Part B, `capture: resolve /proc paths as the traced thread sees them`: `src/capture/procfs.rs`, procfs hunks in `src/capture.rs` and `context.rs`, B tests, ADR 0036, the deny-floor paragraph.
   - Part C, `capture: keep the missing-path proof when folders go away`: `src/sys/files.rs`, `MissingParent` and `Attempt` hunks, C tests, ADR 0037, the gaps paragraph.
   - Part D, `rules: say the command ran to the end`: `src/rules.rs`, message strings and `held` in `tests/rules.rs`, the opening paragraph of `docs/rules.md`.
2. Is the 1 s window for background-job logs acceptable, or should those holds stay?
3. A mixed hold that R1 decides gets no "ran to the end" line, because R1 stops the command. Is that the intended reading?
