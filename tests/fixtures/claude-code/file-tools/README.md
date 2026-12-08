# Claude Code file-tool fixtures

Recorded from Claude Code 2.1.339 on December 8, 2026, in two probe runs without Saqta.
Probe 1 used shell-form hooks, probe 2 exec-form hooks; the payloads have the same shape.
Each line of `file-tool-hooks.jsonl` is one hook payload in the order Claude Code sent it,
with one added field, `probe` (1 or 2). Probe 2's hook shortened strings longer than 300
characters to `...(N)`; one such string remains (the Agent call's tool_response).

Scrubbing: session ids are `00000000-0000-4000-8000-00000000000N`, tool_use_ids
`toolu_fixtureNN`, agent ids `a000000000000000N`, prompt ids `...0000aa`, prompt and
assistant texts `(text removed)`. Placeholders: `{project}` is the probe's project folder,
`{transcripts}` Claude Code's transcript folder for it, `{home}` the user's home,
`{claude_tmp}` Claude Code's temp folder. Tests replace them with sandbox paths.

What each probe did (tool_use_id: what happened):
- fixture02 Edit edit-me.txt, approved. File replaced (new inode).
- fixture03 Edit edit-me.txt, rejected at the prompt. PreToolUse only; no PostToolUse and no
  PostToolBatch. `transcript-file-rejected.jsonl` is its transcript record (is_error true).
- fixture04 Write new-dir/fresh.txt. Claude Code created new-dir/.
- fixture05 Write over edit-me.txt (type "update", originalFile set).
- fixture07 Edit link.txt (a symlink). PreToolUse, then a permission-rule refusal with no
  prompt; only PostToolBatch follows.
- fixture09 Edit readonly.txt (mode 444). Worked: replaced, new file still 444.
- fixture12 NotebookEdit nb.ipynb (notebook_path, cell_id, new_source; response has
  original_file and updated_file). Replaced.
- fixture14 Edit hard.txt with a second hard link hard2.txt. Replaced; hard2.txt kept the
  old inode and old content.
- fixture16 Edit ro-dir/f.txt in a mode 555 folder. Written in place (same inode).
- fixture17 Write edit-me.txt/x.txt (ENOTDIR). No PreToolUse; PostToolBatch only.
- fixture19 Edit busy.txt while the person appended a line during the permission prompt.
  Claude Code applied the edit on top of the new content (staleRecovered true,
  originalFile includes the person's line). Replaced.
- fixture23 subagent Edit sub.txt, approved (agent_id a0000000000000001). Replaced.
- fixture24 subagent Edit sub.txt, rejected. PostToolBatch follows (the subagent goes on).
  `transcript-subagent-rejected.jsonl` is its record from
  `{transcripts}/<session>/subagents/agent-a0000000000000001.jsonl`, not the main transcript.
- SubagentStop for a0000000000000002 and a0000000000000003 are Claude Code's own helper
  agents; they arrived while a0000000000000001 was still running.
In every hook, the parent process was the Claude Code main process (same pid and start time).
