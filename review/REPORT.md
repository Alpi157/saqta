# m7a-claude-code: report

## What works now (5 lines max)
`saqta init --claude` points Claude Code's shell prefix at a Saqta script and adds three exec-form hooks and deny rules.
Every Claude Bash call, a subagent's included, runs supervised with rules R0 to R7. `saqta log` shows the agent's command.
A person's own `!` command is supervised and undoable, journaled as `! <command>`, and never stopped, restored or held.
Hooks and the status line pass through with no supervisor and no journal entry.
File tools can't edit Saqta's settings, store or config. Uninstall restores exact bytes or removes only proven entries.

## How it works

**One agent `git checkout -- .`, from tool call to exit 77.**
1. Claude decides to call Bash. Claude Code fires PreToolUse and runs `saqta hook claude` directly (exec form), outside any supervisor.
   `claude::hook::handle` sees `PreToolUse` + `Bash`, and `mark` writes `$SAQTA_HOME/claude/pending/<session>/<time_ns>-<tool_use_id>.json` with the command, tool_use_id and agent_id (temp file, then rename, mode 0600).
2. Claude Code runs `$SAQTA_HOME/bin/claude-shell '<invocation>'`. The script (`claude::install::script`) checks that the saqta binary is executable and execs `saqta __claude-shell "$@"`.
   If the binary is gone, it prints one `[saqta] not protected` line and runs `/bin/bash -c "$1"` (fail open, ADR 0002).
3. `main` dispatches `__claude-shell` to `claude::shell::run`. It sees one argument and a parent that is not a shell (the claude binary), so the call is a tool command.
   It picks bash or zsh from `CLAUDE_CODE_SHELL` or `SHELL`, and the session from `CLAUDE_CODE_SESSION_ID`.
4. `claude::claim` lists pending markers in name (age) order. A marker matches when `eval '<command with every ' as '"'"'>' < /dev/null` occurs in the invocation (`claude::needle`).
   It claims the oldest match by renaming it into `claimed/<session>/`. ENOENT means another process won the race, so it tries the next one.
5. The claimed marker becomes a `journal::Origin { command, origin: "claude", tool_use_id, agent_id }`.
   `exec::supervise(Launch { args: [shell, -c, invocation], session, origin })` is the same code `saqta exec` runs, with no clap and no second saqta.
6. W forks S, which re-execs as `saqta __supervisor ...` with the origin as one JSON argument. `supervisor::internal` calls `Journal::start_origin`, so `meta.command` is the agent's command and `meta.origin` is "claude".
   Rules load as usual because the origin is not "person".
7. C installs the seccomp filter and execs bash. Bash runs Claude Code's preamble and `eval`s the command. Git's unlinks and renames over `src/app.ts` are captured (M2).
8. At the end, `classify::evaluate` sees a dirty tracked file reverted to its index version that Git can't recover (R2). `hold::start` restores it through the undo engine and keeps git's version in `holds/1/`.
   S reports status 77 and the message to W, which writes `[saqta 1] Restored 1 file with uncommitted edits ...` to stderr and exits 77. Claude reads that as the tool result.
9. PostToolUse and PostToolBatch run `saqta hook claude`. `settle` finds the tool_use_id in `claimed/`, removes it and prints nothing.
   Had the marker still been in `pending/`, it would print the `systemMessage` asking for `saqta doctor`.

**One status line refresh.** Claude Code runs `sh -c "<script> '<status command>'"`. The script execs `saqta __claude-shell`. `shell_parent` reads `/proc/<ppid>/exe`, finds `dash`, and `direct` execs `<shell> -c "$1"` with SIGPIPE reset to default. There is no supervisor, no marker lookup and no journal. Cost: about 0.9 ms (see Measurements).

**Agent or person.** A `!` command fires no hook, so no marker matches. `claude::shell::origin` then journals `"! " + claude::extract(invocation)` with origin "person". `supervisor::internal` skips `Policy::load` for that origin. R0 still applies because the deny floor lives in `Capture`, so the command is captured and undoable but never stopped, restored or held.

**Protection.** `paths::Protected` is now the one deny-floor predicate. `Capture::denied_path` (R0) and the edit guard `claude::hook::protected_target` both call `Protected::denies`. It reads both `codex-installs.json` and `claude-installs.json` through `install::registered_projects`. An unreadable registry still protects every agent settings file. The guard resolves the target like the kernel: relative to `cwd`, symlinks in parents and in the final name. It checks the lexical and the resolved path. The deny rules repeat the same set for Claude Code's own permission system.

**Install.** `src/install.rs` now holds what Codex and Claude Code share: receipts with exact before and after bytes, first backup, `.git/info/exclude`, commit-before-write, uninstall that checks every file before changing any, and span removal. `codex.rs` keeps only its Codex edits. `claude::install::remove_settings` removes the env key if it still names our script, hook entries whose command and args are ours, and the deny rules init added. It also drops containers that are now empty and did not exist before. Invalid JSON or a container of the wrong type refuses before anything changes.

## Acceptance checklist
| # | Item | Result | Proven by (test name or command) |
|---|------|--------|---------------------------------|
| D1 | Prefix script, 0700, atomic, fails open with one line | pass | init_writes_script_settings_and_registration; `claude::install::write_script` |
| D2 | `__claude-shell`: one arg, SAQTA_OFF, shell-parent pass-through, supervised otherwise, shell and session choice | pass | hook_and_status_line_pass_through, tool_command_runs_supervised |
| D2 | Marker claim by exact quoted match, oldest first, atomic rename | pass | marker_needs_exact_quoted_match, agent_marker_claims_and_rules_apply |
| D2 | Person command: captured, R0 kept, never held, `! cmd` in journal | pass | person_command_is_kept_never_held, registered_settings_are_denied_to_supervised_commands |
| D2 | exec::run refactored; same code path, no second saqta | pass | `exec::supervise`; group_sigterm_leaves_nothing, claude_shell_quoting_matches_bash |
| D3 | `hook claude`: markers, guard, unclaimed warning, prune, silent errors | pass | unclaimed_marker_warns, guard_denies_protected_file_edits |
| D4 | init/uninstall --claude, one of --codex/--claude required, Codex unchanged | pass | init_* and uninstall_* tests, init_refuses_saqta_repo, all of tests/codex.rs |
| D4e | R0 reads both registries; unreadable fails closed | pass | registered_settings_are_denied_to_supervised_commands; nonregular_project_registry_keeps_the_deny_floor_without_blocking_supervision |
| D4 | status lists Claude Code installs | pass | init_writes_script_settings_and_registration |
| D5 | doctor reports install, prefix and supervisor | pass | doctor_reports_the_claude_code_installation (extra test) |
| D5 | WSL2 `init(` PID 1 treated as init | pass | doctor::tests::wsl2_distribution_init_is_a_normal_host |
| D5 | Read-only store message no longer names only Codex | pass | readonly_home_has_one_line_and_runs_command (expected text updated) |
| 1 | init_writes_script_settings_and_registration | pass | tests/claude.rs |
| 2 | init_merges_existing_settings_and_hooks | pass | tests/claude.rs |
| 3 | init_refuses_foreign_prefix | pass | tests/claude.rs |
| 4 | init_refuses_saqta_repo | pass | tests/claude.rs |
| 5 | uninstall_restores_exact_bytes, uninstall_keeps_later_edits, uninstall_refuses_ambiguity | pass | tests/claude.rs |
| 6 | registered_settings_are_denied_to_supervised_commands | pass | tests/claude.rs |
| 7 | tool_command_runs_supervised | pass | tests/claude.rs |
| 8 | hook_and_status_line_pass_through | pass | tests/claude.rs |
| 9 | agent_marker_claims_and_rules_apply | pass | tests/claude.rs |
| 10 | person_command_is_kept_never_held | pass | tests/claude.rs |
| 11 | marker_needs_exact_quoted_match | pass | tests/claude.rs |
| 12 | unclaimed_marker_warns | pass | tests/claude.rs |
| 13 | guard_denies_protected_file_edits | pass | tests/claude.rs |
| 14 | shell_form_hook_cannot_write_the_store | pass | tests/claude.rs |
| 15 | group_sigterm_leaves_nothing | pass | tests/claude.rs (tree gone after 2.01 s) |
| 16 | claude_shell_quoting_matches_bash (48 cases) | pass | tests/claude.rs `quoting::` |
| 17 | release_refuses_from_tool_commands | pass | tests/claude.rs |
| 18 | doctor unit test for the WSL2 PID 1 name | pass | src/doctor.rs |
| V | fmt, clippy -D warnings, cargo test, forced proc-mem capture, harness 256 | pass | scripts/review-bundle.sh m7a-claude-code |
| Docs | ADR 0028, docs/claude-code.md, rules.md paragraph, README lines | done | files listed below |

Fixtures in `tests/fixtures/claude-code/` come from the probe logs, with `/home/alpi` replaced by `/home/user` and the session, tool, agent and prompt ids replaced. No other probe file was copied. Unit tests in `src/claude.rs` cover extraction and id components.

Two mutation checks confirm the tests can fail. Disabling the shell-parent rule failed test 8. Disabling marker matching failed tests 9, 11, 12 and 17. Both edits were reverted from scratch copies.

## Decisions
- [docs/decisions/0028-claude-code-integration.md](../docs/decisions/0028-claude-code-integration.md): shell prefix plus exec-form hooks, agent markers, shell-parent pass-through, guard plus deny rules.

## Measurements
AMD Ryzen 9 9900X, WSL2 kernel 6.18.58.1-microsoft-standard-WSL2, release build, 200 interleaved runs after 10 warm-ups:

| Case | Median | p95 |
|---|---|---|
| `sh -c '<script> true; true'` (pass-through) | 2.02 ms | 2.39 ms |
| `sh -c 'bash -c true; true'` | 1.15 ms | 1.56 ms |
| Added by pass-through | 0.86 ms | |

For context (100 runs, python parent): a supervised tool command `true` took a median of 4.90 ms (p95 6.98 ms), against 0.65 ms (p95 0.99 ms) for `bash -c true`.
Group SIGTERM to a tool command with a TERM-ignoring child and a setsid grandchild: the whole tree was gone after 2.01 s (S escalates to SIGKILL after 2 s).

**CLAUDE_CODE_EXECPATH check.** In my own Bash tool: `printf '%s\n' "$CLAUDE_CODE_EXECPATH"` printed `/home/alpi/.local/share/claude/versions/2.1.337`, and `readlink /proc/$PPID/exe` printed the same path.
Recommendation: don't add the comparison as a gate. The variable comes from the same parent whose identity it would confirm, so anything that can start the prefix can also set it. It would only turn real Claude Code updates or wrappers into false failures. The shell-parent rule only ever decides "don't supervise" for a shell parent, and everything unknown is supervised, so a mismatch has nothing to protect. A mismatch could be logged later as a diagnostic.

## Known gaps and risks
- If the PreToolUse hook can't write its marker (store full, hook disabled), the agent's command runs as a person command: captured and undoable, but with no rules. PostToolUse can't warn, because no marker exists.
- A marker left by an interrupted call stays pending for up to an hour. A later identical `!` command typed by the person would claim it and get the rules. This fails toward more protection, and a hold is recoverable with `saqta release`.
- If supervision itself fails open after a claim, the marker is already claimed, so PostToolUse stays silent. The `[saqta] not protected` line still reaches Claude.
- Edit and Write pre-images are M7b. Today the guard only blocks protected targets.
- MCP stdio servers started through the prefix would run supervised as person commands for their whole life. `/exit` with background jobs is unmeasured. A plugin hook the agent installs runs outside Saqta. Claude Code's own `run_in_background` shape is unmeasured: a different shape would leave the marker pending and trigger the warning, not a silent gap.
- `saqta release` is refused from `!` commands too, because they are supervised. Docs say to release from your own terminal.
- Init reformats `.claude/settings.local.json` with sorted keys, as Codex init does for hooks.json. serde_json's preserve_order would need a new dependency.
- Pre-existing, found while testing, not changed: nested `saqta exec` and the fail-open fallbacks exec the command with SIGPIPE still ignored (Rust's startup default), while the supervised path resets it. `saqta exec -c "saqta exec -c 'yes | head -1'"` prints `yes: standard output: Broken pipe`. Pass-through in `__claude-shell` resets it.

Deviations from the prompt, each deliberate:
- Uninstall removes the script only when no other Claude Code project uses it. The script lives in SAQTA_HOME and is shared, and deleting it would break every other project. uninstall_restores_exact_bytes checks this.
- Codex and Claude installs share one lock, `$SAQTA_HOME/install.lock`, instead of `codex-install.lock`, because both now rewrite the shared `projects` list.
- Without `CLAUDE_CODE_SESSION_ID`, the prefix searches every session's markers instead of none. If the markers can't be read for another reason, it keeps the rules (origin "claude") instead of guessing "person".
- `saqta hook claude` honors `SAQTA_OFF=1` like the Codex hook.
- `tests/common` now strips every inherited `CLAUDE*` variable for all suites, not only tests/claude.rs. The read-only store test's expected text changed with the message.
- Background-phase journals now carry the origin, tool_use_id and agent_id of their command.

## Questions for review
1. Should the SIGPIPE reset move into `Prepared::execute`, so nested and fail-open `saqta exec` match the supervised path?
2. Is "person" the right default when the session id is missing but markers exist in other sessions? Today any session's marker can claim it.
3. Should init refuse when `.claude/settings.local.json` is tracked by git (today it warns, like Codex)? A tracked file would share the absolute script path with collaborators.
4. Should `saqta doctor` compare `CLAUDE_CODE_EXECPATH` with the parent executable as a diagnostic only?

## Follow-up r1

All review items are fixed on top of the r0 working tree. Nothing was reverted, and nothing is committed.
To prove the new tests, I copied the r0 tree to `target/r0-snapshot/` before any change, put the r1 test files in it, and ran them with that copy's own target folder.

| Item | Fix | Proven by | On the r0 code |
|---|---|---|---|
| A. `%` breaks log and status | Every `Origin.command` goes through `journal::command_text` (cap, then `journal::encode`). The index import stores the raw text when `decode` fails, so one bad record no longer breaks `log`. Plain `log` and `show` print `journal::display_command` (decoded, lossy UTF-8, then `one_line`). `--json` keeps the encoded form. | percent_tab_and_heredoc_commands_display_and_encode (agent and person, `%`, tab, heredoc; log, log --json, status, show, show --json). marker_needs_exact_quoted_match now expects `printf '%25s\|' ...`. | FAILED: `saqta log` exit 125, `invalid digit found in string`. marker test: stored `%s`, expected `%25s`. |
| B. Large commands | `journal::command_text` keeps at most 4096 bytes, cut on a UTF-8 boundary, plus ` ... (N bytes)`, before encoding. That bounds the origin argument at about 12 KiB. `claude::matches` now compares the full needle only where `eval '` starts. The old window scan was quadratic for a 120 KB marker. | large_commands_run_like_bash (120,010-byte agent and person commands: same stdout, stderr and status as `bash -c "$1"`; journal holds the capped text; the command reads `/proc/$PPID/cmdline` and finds the origin argument at 8,272 bytes for the agent and 8,241 for the person). Unit tests `origin_argument_stays_small_for_any_command` (worst-case bytes stay under 32 KiB) and `command_text_cuts_on_a_character_boundary`. | FAILED: `saqta: cannot execute command` / `saqta: supervisor lost`, exit 125 (bash exits 3). |
| C. False tripwire | Init adds a PostToolUseFailure group with matcher Bash, so there are now 4 hooks (uninstall, status and doctor follow `groups()`). Only PostToolUse and PostToolUseFailure for Bash warn, and only when `run_in_background` is not true. PostToolBatch removes claimed copies and never warns. | batch_alone_never_warns (1), unclaimed_marker_warns (2), background_call_keeps_its_marker (3), claimed_markers_are_cleaned_up (4), init_writes_script_settings_and_registration (4/4). | (1) FAILED: the batch printed the warning. (2) FAILED: PostToolUseFailure printed nothing. (3) FAILED: the background PostToolUse warned and deleted the marker. init FAILED: no PostToolUseFailure group. (4) passes on r0, as it should, since that behavior is unchanged. |
| D. Pass-through shell | Pass-through execs `/bin/sh -c "$1"`. Tool commands and SAQTA_OFF keep the bash or zsh choice. | hook_and_status_line_pass_through: with SHELL=/bin/bash, `/proc/$$/exe` equals `canonicalize(/bin/sh)`. | FAILED: `/usr/bin/bash`, expected `/usr/bin/dash`. |
| E. SIGPIPE | `Prepared::execute` resets SIGPIPE to the default before `execve`, so nested exec, every fail-open fallback and pass-through behave alike. The duplicate reset in `claude::shell::direct` is gone. | nested_exec_starts_commands_with_default_sigpipe; fail_open_fallback_starts_commands_with_default_sigpipe (SAQTA_HOME below a regular file reaches the `can't write` fallback; the read-only bind mount needs a namespace this machine lacks). | Both FAILED: `yes: standard output: Broken pipe` on stderr. |
| F. Probe UUID in unit test | Replaced with a made-up UUID. | claude::tests::component_keeps_real_ids_and_hashes_others | n/a |
| G. Doctor in the Saqta repo | Inside Claude Code, an uninstalled project whose Cargo.toml names `saqta` gets `info: Saqta can't protect its own repository`. | doctor_reports_the_claude_code_installation (a temp checkout named saqta, with CLAUDECODE=1) | FAILED: `warn`, expected `info`. |
| H. Moved binary | docs/claude-code.md now says to run `saqta uninstall --claude`, then `saqta init --claude`. | docs | n/a |

r0 totals: tests/claude.rs had 9 of 25 fail, and the two new tests/exec.rs tests both failed. r1: everything passes.
ADR 0028 (293 words) and docs/claude-code.md describe the new tripwire rules, `/bin/sh` pass-through and the 4 KiB cap.

Notes:
- The PostToolUseFailure payload in the tests is built from the probe's PostToolUse payload: event renamed, `tool_response` replaced by `error`. The probe didn't capture a real one.
- An r0 installation has 3 hooks. The r1 status shows it as 3/4, and doctor fails its settings check until `saqta uninstall --claude` and `saqta init --claude`. r1 uninstall still removes r0's entries, because a missing group is skipped.
- `cargo deny fetch` ran first and succeeded.

## Follow-up r2

Alpar ran r1 against real Claude Code 2.1.337 in auto mode. Restore with exit 77, the settings deny, the tripwire, a person `!` command and uninstall all worked. Two problems came up. Both are fixed on top of the r1 working tree. Nothing is committed.

### Problem 1: undo refused every Claude Code command

Claude Code ends every invocation, agent and `!` alike, with ` < /dev/null && pwd -P >| /tmp/claude-<hex>-cwd`. It reads that file after the command and removes it. Saqta journaled the file as created, so undo saw a path that had changed after the command and refused. `saqta log` also showed one new file for every command. The tests missed it because their invocation helper swapped that path for a sandbox file that nobody removed.

Fix: `claude::cwd_file` returns the path only when the invocation ends exactly with that tail (1 to 16 lowercase hex digits, `/tmp` only, nothing after it). `claude::shell::origin` stores it in `Origin.cwd_file` for agent commands, person commands and the marker-error case, and `Journal::start_origin` copies it into `Meta.cwd_file`. Old journals parse because of a serde default. In `Capture::capture`, the `Kind::Open` branch for a missing file with `O_CREAT` returns without a record only when the resolved path equals `meta.cwd_file`. A missing file has no old version, so skipping it can't lose data. An existing file still gets its old version kept. A symlink is resolved first, so its target is recorded. `Capture::background` copies the field like `tool_use_id`. The fixture's `/tmp/claude-f1x7-cwd` is now `/tmp/claude-f1a7-cwd`, because `x` isn't hex.

### Problem 2: the hold message led to advice that Saqta refuses

The last hold line said "they can run: saqta release 153". Claude passed that on as "type `! saqta release 153`", and release refuses a `!` command by design. The line now reads "If the user really wants them discarded, they can run saqta release {id} in a separate terminal, not inside this agent session." The message stays at 4 lines. When `CLAUDECODE` is set, the release refusal adds "In Claude Code, a ! command runs inside the agent session, so use a separate terminal." Which cases refuse is unchanged.

### New tests

| Test | What it proves | On r1 |
|---|---|---|
| `claude::tests::cwd_file_shape_is_strict` (unit) | Accepts the fixture and 1, 4 and 16 hex digits. Rejects 0 and 17 digits, uppercase, `f1x7`, a trailing newline or space, `>` without `\|`, `/var/tmp`, `/tmp/sub`, a relative or quoted path, a missing ` < /dev/null && pwd -P`, and the pattern inside the agent's quoted command. | Doesn't compile: `cwd_file` doesn't exist. |
| `undo_works_after_claude_code_removes_its_cwd_file` | Agent and person: `printf 'agent\n' >> src/app.ts` with a real `/tmp/claude-<hex>-cwd` tail. The test then removes the file, as Claude Code does. It checks exit 0, `meta.cwd_file`, no effect on that path, 0 created in the log, and that undo exits 0 and brings back "committed\n". No rule fires on an append to a tracked file. | FAILED: `left: Some(125) right: Some(0)`, `saqta: paths changed after command 1; refusing to overwrite newer work: /tmp/claude-15ea08dfcabdc96e-cwd` |
| `claude_code_cwd_file_never_hides_existing_data` | Person `true` with the cwd path set up first. (a) A regular file "precious": a modify with a kept copy, and undo restores it. (b) A symlink to a project file "my notes": the target is modified and kept, and undo restores it. (c) A dangling symlink: the new project file's creation is recorded, and undo removes it. | Passes, as it should. It guards against skipping too much. |
| `person_release_through_claude_code_is_refused` | A real hold (local edit, agent `git checkout -- .`, exit 77). Stderr ends with the new release line exactly. Then `saqta release 1` runs as a `!` command with CLAUDECODE=1: exit 125, both refusal phrases, src/app.ts still "local edit\n", and status still shows the hold. | FAILED at its first new assertion: stderr ended with `If the user really wants them discarded, they can run: saqta release 1` |

`agent_marker_claims_and_rules_apply` now asserts that stderr ends with the full new line. On r1 it fails the same way. `release_refuses_from_tool_commands` is unchanged and passes. The nine hold-message assertions in tests/rules.rs now expect the new line exactly.

r1 run of the copied tests/claude.rs: 25 passed, 3 failed (the two above plus `agent_marker_claims_and_rules_apply`). The snapshot is deleted.

### Harness

`CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true SAQTA_HARNESS_CASES=2000 cargo test --release --locked --test harness` on a Ryzen 9 9900X, WSL2 kernel 6.18.58.1:

`test result: ok. 50 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 368.84s`

The ignored test is the same one that is ignored in every run.

### Differences from the prompt

- `SAQTA_HARNESS_CASES=2000 cargo test --release --locked --test harness` runs 0 tests, because tests/harness.rs starts with `#![cfg(debug_assertions)]`. I ran it optimized with `CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true` and its own target folder, `target/harness-release`.
- In test 3 case (a), a tmpfs `/tmp` prints SKIP, because Saqta never captures tmpfs. Here `/tmp` is ext4, so the case ran.
- The release refusal text joins its two sentences with ". ", so it reads "...their own terminal. In Claude Code, ...".
- I found no case the prototype design missed. If an agent command creates the cwd file itself (it would have to read the name from `/proc`), Claude Code's tail then truncates an existing file. That is recorded as a modify, so undo refuses rather than loses anything.
- docs/codex.md doesn't quote the release line, so it is unchanged.

## Follow-up r3

**Read first: one problem found during r3 is still open.** Claude Code 2.1.339 omits `< /dev/null` for commands with a heredoc or an input redirect, so those agent commands get no rules. Details under "Found, not fixed".

The r2 live run on Claude Code 2.1.339 found two problems. Both are fixed on top of the r2 working tree. Nothing is committed.

### Problem 1: one-word commands escaped the rules

Claude Code quotes a command only when it needs quoting. A plain `ls` arrives as `eval ls`, but `matches` and `extract` only knew `eval '...'`. The agent's one-word command ran as the person's, so R1 to R7 never applied. The probe missed it because every command it ran had a space or a quote.

Fix: `claude::bare` returns the word only when the invocation ends with the strict cwd tail, `&& eval ` comes right before the word, and the word has no whitespace and no quote. `matches` accepts it only when it equals the marker's command exactly. `extract` returns it, so a person's `!pwd` shows as `! pwd`. The quoted search is unchanged.

### Problem 2: a denied call could get the person's own command held

A denied call gets PreToolUse and PostToolBatch but no PostToolUse, so its marker stayed pending. When the person then typed the same command with `!`, it claimed that marker and was held.

Fix: `claude::hook::batch_ended` silently clears the pending marker of every foreground Bash call in the batch. A foreground call that ran has claimed its marker by then. Background markers stay for their late prefix. `settle` is now split into `finished`, `batch_ended` and `remove_markers`, with the same PostToolUse behavior.

### The corrected test

`batch_alone_never_warns` asserted that a denied call's marker was still pending after the batch. That expectation was the bug. It now asserts the marker is gone and keeps its no-warning assertion.

### Note for M7c

The M7 model's proposed design closed records at batch end. r1 narrowed that to claimed markers to fix a false warning, and that reopened the hole. The models added in M7c must include denied calls and background calls. This replaces the r0 known gap that called a leftover marker failing "toward more protection".

### Tests

| Test | What it proves | On r2 |
|---|---|---|
| `claude::tests::bare_command_shape_is_strict` (unit, new) | `bare` and `extract` read `ls` from the live fixture and leave the quoted fixture alone. Every near miss is None. | Doesn't compile: `error[E0425]: cannot find function `bare` in this scope` |
| `one_word_agent_command_gets_the_rules` (new) | Agent `./wipe.sh` is held, the edit is back, the log shows `./wipe.sh`, PostToolUse is silent. | FAILED: `left: Some(0) right: Some(77)` |
| `one_word_person_command_shows_its_command` (new) | A person's `pwd` is logged as `! pwd`. | FAILED: `left: String("! source /home/user/.claude/shell-snapshots/... && eval pwd < /dev/null && pwd -P >| ...") right: "! pwd"` |
| `bare_form_cannot_claim_another_commands_marker` (new) | A quoted command containing `eval ls < /dev/null` can't take the `ls` marker. The real `ls` then claims it. | FAILED at its last step: `left: String("person") right: "claude"` |
| `denied_call_cannot_make_a_person_command_held` (new) | After a denied call and its batch, the person's identical command runs, is logged with `!` and can be undone. | FAILED: `[saqta 1] Restored 1 file with uncommitted edits ...` `left: Some(77) right: Some(0)` |
| `background_marker_survives_the_batch` (new) | The batch leaves a background marker, and the late prefix claims it. | Passes, as it should. It guards against clearing too much. |
| `batch_alone_never_warns` (changed) | The batch clears a denied call's marker without a warning. | FAILED: `assertion failed: c.markers("pending").is_empty()` |

The r2 copy was built with its own target folder. Both are deleted. All 312 tests pass on r3 (1 ignored, as before).

### Found, not fixed: heredoc and input redirect commands

This session is Claude Code 2.1.339 with no prefix set. Its Bash tool wraps commands the same way as the fixtures, and I read that wrapper from the parent shell's `/proc/<pid>/cmdline`. I expect the prefix to get the same text, but the next live run should confirm it with one heredoc command:

| Command | Wrapper ends |
|---|---|
| heredoc, `cmd < file`, or `cmd "a < b"` | `eval '...' && pwd -P >| /tmp/claude-<hex>-cwd` |
| `cmd</dev/null` (no space), pipes, `;`, `&&` | `eval '...' < /dev/null && pwd -P >| ...` |

A temporary replay of the first shape against r3 (agent `git checkout -- src/app.ts` with a heredoc, over a local edit) gave:
- exit 0, origin person, no rule, the edit discarded;
- the log shows the whole invocation;
- PostToolUse prints the tripwire line;
- `saqta undo` exits 125 on the cwd file and needs `--force`. The old version is kept.

So `matches`, `extract` and `cwd_file` all miss this shape, and r2's undo fix doesn't cover it either. Agents use heredocs all the time. The fix means letting the quoted matching and the cwd file skip accept a missing `< /dev/null`, and this prompt said not to change either, so I didn't. I recommend an r4 before M7a is committed. It needs a live fixture of this shape, and a check that a quoted command ending in `'` right before ` && pwd -P` can't be faked from inside another command.

`percent_tab_and_heredoc_commands_display_and_encode` builds its heredoc with `< /dev/null`, which this probe says Claude Code doesn't send. The spoof in `bare_form_cannot_claim_another_commands_marker` contains ` < ` too. Its test shape is still a useful guard, but not what 2.1.339 would send.

### Open

- Unknown: whether Claude Code sends PostToolBatch when the person rejects a permission prompt in default mode, or presses Esc before a call starts. If not, Problem 2 can still happen there.
- Unknown: a background call's invocation under the prefix. If it lacks the usual tail, a one-word background command runs as the person's without a warning. In this session (no prefix) a one-word background call did have the usual tail. The next live run should confirm both. This corrects the r0 known gap that said a different background shape would warn.
- From reading the code, unchanged since r1: markers are claimed by text, so two identical commands running in parallel can take each other's marker.

### Differences from the prompt

- `denied_call_cannot_make_a_person_command_held` records the pending markers after the batch but asserts on them after the person's run. In the prompt's order, r2 would stop at the marker and never show exit 77.
- I added the heredoc gap to docs/claude-code.md (Limits, and one line under "What is protected") and to ADR 0029, because the docs would otherwise promise rules these commands don't get.
- ADR 0028's Context line no longer shows the command in quotes.
- I probed the wrapper in this session, which the prompt didn't ask for. It only read my own shells' command lines.

## Follow-up r4

The r3 live run (Claude Code 2.1.339, default permission mode) confirmed the bare-word fix (journal 169) and showed that a background call has the usual shape (172). It also showed two problems. Both are fixed on top of the local commit "claude: run Claude Code commands under Saqta". Nothing new is committed. This replaces r3's "Found, not fixed" section and its first two open items.

### Finding 1: heredoc and redirect commands got no rules

Journal 170 (a heredoc) and 171 (`wc -l < story.txt`) ran as person commands. The tripwire fired and the cwd file was recorded. Claude Code leaves out ` < /dev/null` when a command has its own input. Everything else is unchanged.

Fix: one parser, `claude::fixed_end`, reads `&& pwd -P >| /tmp/claude-<hex>-cwd` with or without ` < /dev/null` before it. `cwd_file` and `bare` use it. `matches` also accepts `&& eval ` plus `quote(command)` ending exactly there. `extract` reads the quoted command that closes there (`quoted_ending_at`, `unquote`). The old quoted search is unchanged. This is safe because Claude Code appends everything after the closing quote, and inside quotes every `'` is `'"'"'`.

### Finding 2: a rejected call could get the person's own command held

Journal 173: Claude asked to run `git checkout -- story.txt`, Alpar rejected the prompt, then typed the same command with `!`. It claimed the rejected call's marker and was held. hook.log has no "cleared marker" line, because a rejection ends the turn and PostToolBatch never fires. The transcript did record the rejection, as a `tool_result` with `is_error` true, 21 seconds before the `!` command.

Fix: `mark` stores the transcript path, its length and the background flag in the marker. Before claiming, `claim` calls `answered`, which reads what was written since and looks for a `tool_result` with the call's id (`has_result`). An answered marker is removed and logged, and the next one is tried. A background call counts only an error result. r3's PostToolBatch clearing is unchanged.

### Two expectations that were wrong

- `cwd_file_shape_is_strict` rejected `x && eval 'true' && pwd -P >| /tmp/claude-0d8c-cwd`. That was written in r2, before this shape had been seen. It is Claude Code's real shape for a command with its own input, so it moved to the accepted cases. Every other rejected case stays.
- `percent_tab_and_heredoc_commands_display_and_encode` built its heredoc with ` < /dev/null`, which Claude Code never sends. It now uses the live shape. Its assertions are unchanged.

### Tests

| Test | What it proves | On r3 |
|---|---|---|
| `claude::tests::fixed_end_reads_every_live_shape` (unit, new) | The heredoc, redirect, bare and quoted fixtures parse, extract their command and match it. The hook fixture has no fixed end. | Unit tests were not run on r3. They use new functions. |
| `claude::tests::quoted_matching_never_confuses_two_commands` (unit, new) | 60,000 seeded pairs, both tails: a match means the same command, and each command matches and extracts from its own invocation. 0.46 s. | Not run. |
| `claude::tests::only_a_later_result_for_this_call_answers_it` (unit, new) | Another id, a text mention, an earlier or missing result and an unreadable file don't answer. Old markers parse. | Not run. |
| `cwd_file_shape_is_strict` (changed) | See above. | Not run. |
| `heredoc_agent_command_gets_the_rules` (new) | Held, edit restored, claimed, PostToolUse silent. | FAILED: `left: Some(0) right: Some(77)` |
| `redirect_agent_command_is_claimed` (new) | Claimed, and 0 created files. | FAILED: `left: "person" right: "claude"` |
| `heredoc_person_command_displays_and_undoes` (new) | Logged as `! cat <<'EOF' ...`, undo exits 0. | FAILED: log shows `! source /home/user/.claude/shell-snapshots/...` |
| `rejected_call_cannot_make_a_person_command_held` (new) | With no batch, the person's command runs, is theirs and can be undone. | FAILED: `[saqta 1] Restored 1 file ...` `left: Some(77) right: Some(0)` |
| `partial_transcript_line_does_not_hide_a_rejection` (new) | The same when the marker's offset lands in the middle of a record. | FAILED: `left: Some(77)` |
| `approved_call_with_a_transcript_is_claimed` (new) | No result yet: held, claimed. | Passes. Guards against dropping too much. |
| `background_call_with_its_running_result_is_claimed` (new) | A "running" result doesn't drop the marker. | Passes. Same guard. |
| `rejected_background_call_cannot_make_a_person_command_held` (new) | A background error result does. | FAILED: `left: "claude" right: "person"` |
| `missing_transcript_claims_as_before` (new) | No transcript: claimed. | Passes. Same guard. |
| `percent_tab_and_heredoc_commands_display_and_encode` (changed) | See above. | FAILED: `left: 1` pending marker, expected 0. |

r3 run of the copied tests/claude.rs: 35 passed, 7 failed. The snapshot and its target folder are deleted. All 324 tests pass on r4 (1 ignored, as before).

Two sensitivity checks, on disposable copies of the r4 source:
- Dropping the `&& eval ` requirement from the end match fails the property test at once.
- Giving up at the first unparsable line fails `partial_transcript_line_does_not_hide_a_rejection` with exit 77.

### Hold 165

`saqta show 165`: an agent command, `git checkout -- story.txt` in `/home/alpi/saqta-live`, 2026-12-08 10:50:35 local, session `ba2deaa2-...`, tool_use_id `toolu_01EhCzzCKMu5DcWwrAmG271v`. R2 restored `story.txt` and held the old version. It is still an open hold. I did not release anything.

r3's temporary replay did not create it. That replay ran at about 10:14, with a temporary SAQTA_HOME and project under `target/r2-snapshot`, on `src/app.ts`. The r3 bundle was built at 10:15. Entry 165 is 36 minutes later, in the real store, from a real Claude Code session. The journal alone can't say whether Claude's call was approved, or whether a `!` command claimed a rejected call's marker as in 173. Both are recorded this way.

### Open edges

- A subagent's rejected call: its result may be in another transcript, so its marker can stay for up to an hour.
- Two identical commands running in parallel can still take each other's marker.
- Stopping a call with Esc before it starts has not been seen live. It relies on the same transcript record.
- The check assumes a foreground call has no result before its command starts.
- A process that is already running could append a fake result to the transcript and make a pending call run without the rules. This is outside Saqta's guard against accidents (ADR 0004).

### Differences from the prompt

- `answered` skips a line it can't parse instead of stopping there with "not answered". The marker's offset can land inside a record Claude Code is still writing, and that fragment can name the call. Stopping would hide the later rejection. A line that can't be parsed still never counts as an answer.
- Added `partial_transcript_line_does_not_hide_a_rejection` and two unit tests.
- "Both old fixtures": the hook fixture is a bare script path with no fixed end, so the test asserts it is rejected.
- The property test cuts the second command out of the first in half the pairs, where a confusion would hide, and also checks `extract`.
- ADR 0030 states the escape claim more narrowly than the prompt: a command can't forge its own result in advance, but a process already running could.
- `tempfile` is named in AGENTS.md but is not in Cargo.toml, so the unit test makes its own folder under `target/saqta-tests/`.
- `transcript-rejected.jsonl` is redacted as specified (home path only). It still holds the live run's session, request and message ids and token counts.

## F16: closing a hold

### The problem

1. A hold could stay open forever. Release refuses when a restored path changed again ("changed after automatic restore: X. Hold kept."). That is right, because it must never overwrite newer work. But nothing else closed a hold, so after the person dealt with the file themselves, the hold stayed in `saqta status`. Alpar's store has four such holds: 58, 153, 165 and 173.
2. Held data never aged out (F8). gc kept any command with `holds/<id>/plan` (`hold::protected`), open or released, and never deleted a hold folder.

### The design and why

- `saqta dismiss ID` (`hold::dismiss`, `src/hold.rs`) closes an open hold and changes no files. It starts no journal entry. Under the command's `undo.lock` it writes `holds/<id>/notice-read` (if missing) and then `holds/<id>/dismissed`. It prints `dismissed hold on command ID: your files stay as they are`. It is a separate verb and not a release flag, because release overwrites files and dismiss doesn't. The two shouldn't be one forgotten flag apart.
- Who may run it: release's person check moved into `require_person(verb)`. Dismiss refuses with `SAQTA_SUPERVISED`, under a Saqta supervisor ancestor, or without a terminal unless `release_without_terminal = true`. The Claude Code hint is included. Release's message is byte for byte the same.
- Dismiss refuses a pending automatic restore, an unfinished release, a released or dismissed hold, and a command with no hold, using the same words undo and release use.
- Retention: `hold::keeps_command` replaces `hold::protected`. No plan: false. Plan without ready: true. Released: true while the release command's folder is in `cmd/` (undoing a release checks `released`); unreadable `released`: true. `release/id` without `released`: true. Otherwise: true for an open hold, false for a dismissed one.
- When gc collects a command it also removes `holds/<id>` (`gc::remove_hold`): rename to `holds/.collect-<id>`, fsync `holds/`, then delete. The command folder still goes last. A non-dry collection first removes leftover `holds/.collect-*` entries (`gc::remove_tombstones`).
- The journal: `Record.dismissed`; `"dismissed"` in the log JSON row; `source_stamp` stamps `holds/<id>/dismissed` and its summary version goes from 2 to 3, so cached rows rebuild. The log table and show's first line say `dismissed`. `open_holds` skips dismissed holds. Show prints how to release or dismiss an open hold, and `hold dismissed: the files were left as they were` for a dismissed one.
- Release's "changed after automatic restore" refusal now ends with " To keep your files as they are and close the hold, run saqta dismiss ID."
- Docs: `docs/rules.md` "Holds and release", `docs/claude-code.md` Limits, `README.md`. Decision: [0031](../docs/decisions/0031-closing-a-hold.md).

### Tests

| # | Test | What it proves | On main |
|---|---|---|---|
| 1 | `dismiss_keeps_files_and_closes_the_hold` | Show names `saqta dismiss 1`; dismiss prints the line; content and inode unchanged; status, log JSON (after a cached read), log table and show JSON all report dismissed; release and a second dismiss then say "no open hold". | FAILED: `show 1` text has no `saqta dismiss 1` (rules.rs:1414) |
| 2 | `dismiss_closes_a_hold_whose_file_changed_again` | Release's refusal names dismiss; dismiss keeps "newer edit". | FAILED: stderr is `...src/app.ts. Hold kept.` without the new sentence (rules.rs:1453) |
| 3 | `dismiss_is_refused_outside_a_person_terminal` | No terminal, inside supervision, and supervised with the marker dropped plus the override: all 125 with the exact message; hold still open. | FAILED: `unrecognized subcommand 'dismiss'`, exit 2 |
| 4 | `supervisor_ancestry_refuses_release_with_a_pty_and_without_the_marker` (extended) | A supervised ancestor with a PTY refuses dismiss too. | FAILED: `unrecognized subcommand 'dismiss'` (rules.rs:499) |
| 5 | `dismiss_refuses_an_interrupted_release` | Exact incomplete-release message; release then resumes and applies the agent version. | FAILED: `unrecognized subcommand 'dismiss'` |
| 6 | `dismiss_refuses_an_incomplete_automatic_restore` | Exact "stopped partway" message; after `undo 1 --resume`, dismiss succeeds and both files stay. | FAILED: `unrecognized subcommand 'dismiss'` |
| 7 | `dismiss_without_a_hold_is_refused` | A command with no hold and a missing id both say "no open hold". | FAILED: `unrecognized subcommand 'dismiss'` |
| 8 | `gc_collects_a_dismissed_hold_and_its_folder` | `cmd/1` and `holds/1` are gone, `holds/` is empty, the file is unchanged. | FAILED: `unrecognized subcommand 'dismiss'` |
| 9 | `gc_keeps_a_released_hold_until_its_release_command_is_gone` | First gc removes `cmd/2` and keeps `cmd/1` and `holds/1/released`; second gc removes both. | FAILED at rules.rs:1588, `assertion failed: !store(&s).join("cmd/1").exists()` after the second gc. Every earlier assertion passed. This is F8. |
| 10 | `gc_keeps_an_open_hold` | gc leaves an open hold, its command and the status line. | Passes. main already kept open holds; this guards the new rule from dropping them. |
| 11 | `gc_removes_a_leftover_hold_tombstone` | `holds/.collect-7` is removed; no open hold. | FAILED: `assertion failed: !tombstone.exists()` (rules.rs:1620) |
| 12 | `dismissing_a_background_hold_silences_its_notice` | After dismissing a detached hold, the session's next command prints nothing. | FAILED: `unrecognized subcommand 'dismiss'` |
| 13 | `person_dismiss_through_claude_code_is_refused` (tests/claude.rs) | A `!` dismiss exits 125 with the message and the hint; the hold stays open. | FAILED: `left: Some(2) right: Some(125)`, `unrecognized subcommand 'dismiss'` |

Evidence run: the tree before any change was copied to `target/main-snapshot`, the new tests/rules.rs and tests/claude.rs were copied in, and the tests ran with their own target directory. Result: rules 1 passed, 11 failed; claude 0 passed, 1 failed. The snapshot and its target directory are deleted. With the change, all 336 tests pass (1 ignored, as before), clippy is clean, and `cargo deny fetch` succeeded. Machine: WSL2, kernel 6.18.58.1-microsoft-standard-WSL2.

### Differences from the prompt

- Leftover tombstones are removed after gc's "undo in progress, collection deferred" check, not before it. A deferred gc changes nothing in the store, which seemed the safer reading. It is still before any collection.
- `remove_hold` fsyncs `holds/` after the rename, so the rename is on disk before deletion starts. If a tombstone with the same id is already there, it is removed first. `remove_tombstones` also removes a stray `.collect-*` file, not only folders.
- Show's first line says `dismissed` only when the command is not undone. Show never prints "undone", so an undone, dismissed command shows its status as before. This follows "keep undone ahead of dismissed".
- Test 12 waits for the supervisor's run marker to go before dismissing. The supervisor holds `undo.lock` a moment after writing `ready`, and dismiss doesn't wait for the lock, so without this the test could fail with "another restore is in progress".
- Test 1 sets `COLUMNS=120` for the log table so the status column is always shown. Test 4 also checks `dismissed` is false. Test 13 checks the message and hint as one exact string.
- I did not touch Alpar's real store. To close holds 58, 153, 165 and 173 once this is installed, run `saqta dismiss ID` (or `saqta release ID`) in your own terminal. A dismissed hold's data then goes with its command under normal retention: at the next gc for a command older than 7 days, later for a recent one such as 165 or 173.
