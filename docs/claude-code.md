# Protect a Claude Code project

New to Saqta on WSL2? Start with the [quick start](quick-start.md).

Run `saqta init` in your project's git repository, in your own terminal.
`saqta init --claude` does the same. You can also pass the project directory
explicitly. Saqta uses the canonical git root. It refuses, and changes nothing:

- a folder that isn't in a git repository. Run `git init` there first.
- a project on another filesystem than the store (`SAQTA_HOME`). In WSL that
  includes everything under `/mnt/c`. Undo across filesystems isn't safe yet: a
  file with two names can end up only in the store. Keep projects under `~`.
- its own repository, because its tests run supervisors and the kernel allows
  one seccomp listener per process chain.

Init writes `$SAQTA_HOME/bin/claude-shell`, a small script that runs the binary
you used for init. It then adds three things to `.claude/settings.local.json`:

- `env.CLAUDE_CODE_SHELL_PREFIX`, pointing at that script.
- Ten exec-form hooks that run `saqta hook claude`: PreToolUse, PostToolUse
  and PostToolUseFailure for Bash and the file tools, and PostToolBatch,
  UserPromptSubmit, Stop, StopFailure, SubagentStop, SessionStart and
  SessionEnd. Only PreToolUse and PostToolUse ever print anything.
- `permissions.deny` rules that stop Claude's file tools from editing the
  project's Claude settings, your own Claude and Codex settings, the Saqta
  store and the Saqta config.

Existing keys, hooks and rules survive. The JSON may be reformatted. If any of
the project's settings files or `~/.claude/settings.json` already sets another
shell prefix, init refuses: Saqta never chains prefixes. An existing settings
file gets a `.saqta-backup` copy. Init excludes the file through
`.git/info/exclude` unless it is tracked, and records the project in
`$SAQTA_HOME/claude-installs.json`.

Restart Claude Code in the project, then ask Claude to run `saqta doctor`.
It should report `this command runs under the shell prefix and a supervisor`.
`saqta status` lists Claude Code installations next to Codex ones.

Run `saqta init` again after you move the binary, install it elsewhere, or
upgrade to a Saqta with other hooks. `saqta doctor` says when that is needed.
Init then repairs the project: it uninstalls and installs again, so a later
uninstall still restores the exact bytes from before Saqta. If uninstall would
refuse, init refuses with the same reason and changes nothing.

Run it again too after one of these:

- You deleted `.claude/settings.local.json`. Init makes it again with Saqta's
  entries only. What else was in it doesn't come back.
- You deleted the project and cloned it again at the same path.
- You moved or copied the project. The entries came along, but Saqta knows only
  the old path. Init records the new one, so `saqta uninstall --all` finds it.

# What is protected

Every Bash tool call, a subagent's included, runs under `saqta exec` with your
`CLAUDE_CODE_SHELL` or `SHELL` when it is bash or zsh, else `/bin/bash`. The
automatic rules in [rules.md](rules.md) apply, including exit code 77 after an
automatic restore. `saqta log` shows the agent's command, not Claude Code's
wrapper around it. The journal keeps the first 4 KiB of a longer command.

Claude Code quotes a command only when it needs quoting, so `ls` or
`./build.sh` arrives as `eval ls`. Saqta reads such a word only at the fixed end
of the invocation. It also leaves out `< /dev/null` when a command has its own
input, such as a heredoc or `< file`. Saqta reads the command at the fixed end
either way. This was checked against Claude Code 2.1.337 and 2.1.339.

If a Bash call starts but Saqta never saw it as Claude's command, you see one
line asking for `saqta doctor`. Calls that were denied before they ran, and
background calls, never trigger it.

Supervised commands can't change the project's `.claude/settings*.json`.
Claude's Edit, Write, MultiEdit and NotebookEdit tools write from inside Claude
Code, where the supervisor can't see them. The PreToolUse hook and the deny
rules refuse those tools on the same protected files, in every permission mode.
The guard reads a path's `..` both by text and through symlinks, so `dir/../file`
can't reach a protected file, whatever `dir` points to.

# Claude's file edits

Every Edit, Write, MultiEdit and NotebookEdit call that changes a file is a
command in `saqta log`, shown as the tool and the path, for example
`Edit src/app.ts`. Undo it with `saqta undo ID`. The PreToolUse hook keeps a
copy of the file before the permission prompt. When Claude Code reports the
call finished, Saqta compares the file with that copy and records the change.

Claude Code saves a file by writing a new one and renaming it over the old one,
so an edit shows as one deletion and one new file. In a folder Claude Code
can't write, it writes in place, and the edit shows as one modification. A
Write that creates folders records them too, and undo removes them.

A call is "pending" until Claude Code reports it finished. Undo refuses a
pending call. A call you reject, or one that fails, is listed with exit code 1
and changes nothing. File edits get no automatic restore and no hold: the rules
in [rules.md](rules.md) don't apply to them. Claude Code's own checkpoints
cover that. A finished Write or Edit is still an agent command of its session,
so a later Bash command that discards the file's version doesn't hold it (see
"Whose change it is" in [rules.md](rules.md)). A call still pending on a path
leaves that path's change the person's.

Saqta knows a call is over from PostToolUse, PostToolUseFailure, PostToolBatch
or Stop. A rejection at the prompt sends none of these, so at the next prompt
Saqta looks for the call's result in the session transcript, or a subagent's
own transcript. SubagentStop closes that subagent's calls, and SessionEnd the
whole session's. SessionStart, `saqta gc` and `saqta undo ID` close calls whose
Claude Code process is gone. A dry run (`saqta gc --dry-run`,
`saqta undo ID --dry-run`) changes nothing: it refuses a pending call and says
when Claude Code has exited. `saqta status` counts calls that are still open.

Claude Code ends each command with `pwd -P >| /tmp/claude-<hex>-cwd`, reads
that file, then removes it. Saqta doesn't record creating it: a new file has no
old version to keep, and recording it would make every undo refuse. Only a new
file at the exact path Claude Code named is skipped. If something already
exists there, Saqta keeps its old version, and a symlink's target is captured.

Hooks and the status line run through the prefix too, under `sh -c`. Saqta
runs them with `/bin/sh`, as Claude Code would, without a supervisor or a
journal entry.

# Your own ! commands

A command you type with `!` fires no hook, so Saqta knows it is yours. It runs
supervised and is journaled as `! <command>`, so `saqta undo` works for it. The
rules never stop, restore or hold it. Protected settings stay protected. What
it changes stays yours: if the agent later discards that version, Saqta holds
it as it would your editor's edit.

When Claude Code ends a tool batch, Saqta clears the marker of any call that
never ran. Claude Code sends no such event when your rejection ends the turn, so
before matching, Saqta also checks Claude Code's session transcript, and for a
subagent's call that subagent's own transcript. A call that already has a
result (you rejected it, auto mode denied it, or it was stopped before it
started) is never matched. Typing the same command with `!` keeps it yours.
When a subagent stops, Saqta clears the markers of its foreground calls, which
can no longer run.

# Uninstall

Run `saqta uninstall [PROJECT]` in your own terminal. It removes every Saqta
installation recorded for the project, Claude Code's and Codex's. `--claude` or
`--codex` removes only that one. `saqta uninstall --all` does it for every
recorded project. It names each project, goes on past one it must refuse, and
exits with an error if it refused any.

A project you deleted is no obstacle: uninstall forgets it and writes nothing.
`saqta uninstall PATH` works for a deleted folder too, and for one that is no
longer a git repository. If you deleted only a settings file, Saqta's part went
with it: uninstall doesn't make the file again, and cleans up the rest. A file
that holds nothing of Saqta's, as in a fresh clone, stays byte for byte as it is.

An unchanged settings file returns to its exact original bytes, and a file init
created is removed. After later edits, for example permissions Claude Code
added, Saqta removes only its own entries. The script goes when no recorded
project is left.

If you moved or copied a project after setting it up, run `saqta uninstall`
inside it, then `saqta uninstall --all`. `--all` knows only recorded projects,
and the settings of the others would still name the script it deletes. Saqta
finds its entries there without a receipt. Your own settings stay, but may come
back reformatted.

Uninstall refuses before it changes anything when it can't read a settings file,
or when Saqta's line is in `.git/info/exclude` more than once. The message names
the file and says what to correct by hand. Then run the same command again.

# Limits

Moving the saqta binary makes the script print one warning and run commands
unprotected, and the hooks stop working. Run `saqta init` in each project with
the binary at its new place. If a hook can't write its marker, an agent
command is treated as yours. MCP stdio servers started through the prefix would
run supervised as your commands for their whole life. `/exit` with background
jobs is unmeasured. A plugin hook runs outside Saqta. Run `saqta release` or
`saqta dismiss` in a separate terminal. A `!` release or dismiss runs inside the
session, and Saqta refuses it.

The check for calls that never ran relies on Claude Code's transcript records, a
`tool_result` with the call's `tool_use_id`, as seen in 2.1.339. A subagent's
transcript is found at `<session transcript without .jsonl>/subagents/agent-<id>.jsonl`,
the layout seen in 2.1.339.

If you change a file while Claude's edit waits for approval, Claude Code applies
the edit on top of your change. Saqta's copy is from before your change, so
`saqta undo` would also remove it. Saqta warns when this happens and keeps
Claude Code's copy of the text it replaced, named in `saqta show ID`. A Saqta
version built from that text would break undo's checks, so there is none.

An edit breaks a file's hard links, as Claude Code leaves them, and undo
doesn't join them again: the other name keeps the old content. Claude Code
refuses to edit through a symlink. Undo of an edit Claude Code wrote in place,
in a folder you made read-only, needs that folder writable: it stops before
changing anything, and `saqta undo ID --resume` finishes once the folder is
writable. If Claude Code crashes, its open calls stay pending until the next
session starts, `saqta gc` runs, or you run `saqta undo ID` on one. A call that holds more than 64 MiB of input
can't be read: Saqta says so and keeps no version.

Only `/tmp/claude-<hex>-cwd` has been seen as the cwd file. If Claude Code ever
writes it elsewhere, Saqta records it like any file, and undo of that command
then needs `--force`.

Two TLA+ models check the design of markers and file-tool calls against Claude
Code's measured behavior: see [docs/models](models/README.md).
