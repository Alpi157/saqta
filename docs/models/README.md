# Design models

Two TLA+ models of how Saqta works with Claude Code. `scripts/check-models.sh`
checks them with TLC 1.7.4 on every pull request. They check the design, not the
Rust code. Each design shortcut a model rejects has a test that replays its
counterexample against the real binary, listed below.

Every model has one config for the design as built, which must pass, and one
config per shortcut, which must fail on a named rule. The failing configs prove
the rules still catch what they were written for. `expected.txt` lists every
config and its outcome.

## ClaudeFileCalls: Claude's file tools (ADR 0032)

One file, one call on the main thread, one in a background subagent, and a
person who can change the file at any time. Claude Code can reject, refuse,
approve, write, lose a PostToolUse or PostToolBatch hook run, end a turn, exit,
or crash.

| Rule | Meaning |
|---|---|
| NeverDropWhileWritable | A copy is never dropped while its call could still write. |
| EveryWriteIsKept | Every write the tool made has its old version journaled. |
| YourLateEditsStayYours | A plain undo takes back only what the tool wrote, never a change you made after Claude Code's last chance to report the call. |
| NothingLeftOpen | Once Claude Code is gone and a later session started, no call is open. |

| Config | Design | TLC must report |
|---|---|---|
| ClaudeFileCalls.cfg | As built | No error (about 14,000 states) |
| ClaudeFileCalls-decide-by-event.cfg | Trust the closing event instead of looking at the file | EveryWriteIsKept |
| ClaudeFileCalls-prompt-closes-all.cfg | UserPromptSubmit closes every open call | NeverDropWhileWritable |
| ClaudeFileCalls-stop-closes-all.cfg | Stop closes every open call | NeverDropWhileWritable |
| ClaudeFileCalls-no-gone-sweep.cfg | Nothing closes a crashed session's calls | NothingLeftOpen |
| ClaudeFileCalls-any-close-reports.cfg | Every closing event counts as a report | YourLateEditsStayYours |
| ClaudeFileCalls-any-batch-reports.cfg | A batch reports every call it lists, also a refused one | YourLateEditsStayYours |
| ClaudeFileCalls-transcript-reports.cfg | A good result in the transcript counts as a report | YourLateEditsStayYours |

## ClaudeMarkers: Claude's Bash commands and your own (ADR 0028, 0029, 0030, 0032)

Three calls (main thread, subagent, background) and a person who types the
exact text of any of them with `!`.

| Rule | Meaning |
|---|---|
| YourCommandsStayYours | The person's own commands are never taken for Claude's, so the rules never hold them. |
| ClaudesCommandsGetRules | Every command Claude runs gets Claude's rules. |

| Config | Design | TLC must report |
|---|---|---|
| ClaudeMarkers.cfg | As built | No error (about 8,000 states) |
| ClaudeMarkers-no-markers.cfg | No markers at all | YourCommandsStayYours |
| ClaudeMarkers-no-transcript-check.cfg | M7a before r4: no transcript check | YourCommandsStayYours |
| ClaudeMarkers-no-agent-transcript.cfg | M7a: the check reads only the main transcript | YourCommandsStayYours |
| ClaudeMarkers-background-any-result.cfg | A background call's "running" result counts as an answer | ClaudesCommandsGetRules |
| ClaudeMarkers-batch-clears-background.cfg | PostToolBatch also removes background markers | ClaudesCommandsGetRules |

## The counterexamples and the tests that replay them

| Config | Shortest counterexample | Test |
|---|---|---|
| ClaudeFileCalls-decide-by-event | PreToolUse, approve, write, SessionEnd before PostToolUse | `claude_files::write_without_post_tool_use_is_recorded` |
| ClaudeFileCalls-prompt-closes-all | Subagent PreToolUse, Stop, UserPromptSubmit | `claude_files::waiting_subagent_call_survives_stop_and_prompt` |
| ClaudeFileCalls-stop-closes-all | Subagent PreToolUse, Stop | `claude_files::stop_closes_main_thread_calls_only` |
| ClaudeFileCalls-no-gone-sweep | PreToolUse, crash, next session | `claude_files::gone_claude_process_is_closed_by_session_start_and_gc` |
| ClaudeFileCalls-any-close-reports | PreToolUse, your edit, SessionEnd | `claude_files::a_session_that_ended_during_the_approval` |
| ClaudeFileCalls-any-batch-reports | PreToolUse, refusal, your edit, PostToolBatch | `claude_files::a_batch_reports_only_the_calls_that_worked` |
| ClaudeFileCalls-transcript-reports | PreToolUse, approve, write, both reports lost, your edit, Stop | `claude_files::a_result_in_the_transcript_closes_a_call_but_reports_nothing` |
| ClaudeMarkers-no-markers | The person types a command | `claude::person_command_is_kept_never_held` |
| ClaudeMarkers-no-transcript-check | Main-thread PreToolUse, rejection, the person types it | `claude::rejected_call_cannot_make_a_person_command_held` |
| ClaudeMarkers-no-agent-transcript | Subagent PreToolUse, rejection, the person types it | `claude::subagent_rejected_bash_call_is_never_claimed` |
| ClaudeMarkers-background-any-result | Background PreToolUse, approval, the prefix starts | `claude::background_call_with_its_running_result_is_claimed` |
| ClaudeMarkers-batch-clears-background | Background PreToolUse, approval, PostToolBatch, the prefix starts | `claude::background_marker_survives_the_batch` |

## What the models leave out

- Each Bash call has its own command text. Two identical commands in flight at
  once can swap markers (ADR 0029).
- The person can't type a `!` command while a permission prompt is open.
- A prefix starts within milliseconds of approval, so the person can't type a
  command between a call's approval and its start.
- Your change to the file between Claude's write and its report, or while the
  prompt waits. A plain undo takes that back too (ADR 0032).
- One file per file-tool call. The stale check, symlink targets and new folders
  are covered by tests, not by the model.
- The facts about Claude Code are the ones measured on 2.1.337 and 2.1.339,
  listed at the top of each spec.

## Run

    scripts/check-models.sh

It downloads TLC 1.7.4 into `target/tla/`, checks its SHA-256, and needs Java
11 or later. To use your own copy of the same release, set
`TLA2TOOLS=/path/to/tla2tools.jar`. Each config's full TLC output, with the
counterexample, is in `target/tla/run/`.

## Changing the design

A pull request that changes what a model encodes changes the model too: the
spec, a config for the new design, and `expected.txt`. A new shortcut that a
rule rejects gets a failing config and a replay test.
