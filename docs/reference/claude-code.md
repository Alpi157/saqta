# Claude Code

How Saqta works with Claude Code, in detail. To set a project up, see
[Set up a project](../guides/set-up-a-project.md).

## What `saqta init` writes

`saqta init` writes `~/.local/share/saqta/bin/claude-shell`, a small script
that runs the `saqta` program you ran init with. Then it adds four things to
the project's `.claude/settings.local.json`:

- **The shell prefix.** `env.CLAUDE_CODE_SHELL_PREFIX` points at that script,
  so Claude Code starts every shell command through it.
- **Ten hooks** that run `saqta hook claude`: before and after Bash and file
  tool calls, and at the start and end of sessions, turns and subagents. They
  tell Saqta which commands are Claude's and record Claude's file edits. Only
  the ones that run before and after a tool call ever print anything.
- **Deny rules** that stop Claude's file tools from editing the project's
  Claude settings, your own Claude and Codex settings, Saqta's store and
  Saqta's settings.
- **`"disableAllHooks": false`**, so Claude Code runs hooks in this project even
  if `.claude/settings.json` or `~/.claude/settings.json` turns them off. All
  hooks then run here, your own included, and init says so. If the setting is
  already false in the project's own file, it's yours, and uninstall leaves it.

Your own keys, hooks and rules stay, though the file may come back
reformatted. Init refuses if this project's settings or `~/.claude/settings.json`
already set another shell prefix: Saqta never chains prefixes. It also refuses if
`.claude/settings.local.json` itself turns hooks off.

## Claude's shell commands

Every Bash tool call, a subagent's included, runs under Saqta, with your
`CLAUDE_CODE_SHELL` or `SHELL` if it is bash or zsh, else `/bin/bash`. The
[rules](rules.md) apply, and a command exits with 77 when Saqta put files back.
`saqta log` shows the command as Claude wrote it, not Claude Code's wrapper
around it, and keeps the first 4 KiB of a longer one. Claude can run
`saqta log`, `saqta show ID` and `saqta status` itself.

If a Bash call ran but Saqta couldn't match it to Claude, you see one line
asking you to run `saqta doctor`, and doctor counts such calls for 7 days.
That can mean Claude Code changed how it runs commands: update Saqta, or
report it.

Hooks and the status line also run through the prefix. Saqta recognizes them
and runs them as Claude Code would, with `/bin/sh` and without a supervisor.

## Claude's file edits

Edit, Write, MultiEdit and NotebookEdit calls don't run in a shell, so the
supervisor can't see them. Saqta records them through the hooks instead: before
the permission prompt, it keeps a copy of the file, and when Claude Code reports
the call finished, it records the change. Each call that changes a file is a
command in `saqta log`, such as `Edit src/app.ts`, and `saqta undo ID` reverses
it.

- Claude Code saves a file by writing a new one and renaming it over the old
  one, so an edit shows as one deletion and one new file. A Write that makes
  folders records them too, and undo removes them.
- A call is `pending` until it is over, and undo refuses it. A call you reject,
  or one that fails, shows exit code 1 and changes nothing.
- When Claude Code never reports that an edit finished, for example because it
  was closed, Saqta can't tell its change from yours. The call shows exit code
  1, and plain `saqta undo ID` refuses if the file changed. `--force` puts the
  old version back and keeps the current one in undo's recovery folder.
- The rules don't apply to file edits: they're kept for undo, never held.
  Claude Code's own checkpoints cover them too.

## Your own `!` commands

A command you type with `!` fires no hook, so Saqta knows it's yours. It runs
under Saqta and shows in `saqta log` as `! COMMAND`, so you can undo it. The
rules never stop, restore or hold it, but R0 still protects Saqta's files and
your agent settings. What it changes stays yours: if the agent later discards
it, Saqta holds that as it would an edit from your editor.

`! saqta release` and `! saqta dismiss` run inside the session, so Saqta
refuses them. Use a separate terminal.

## Settings your team shares

Saqta's setup is in `.claude/settings.local.json`, which `saqta init` keeps out
of git. Your team's `.claude/settings.json` holds none of it, so git can update
that file in an agent's command, as in `git pull`. Nothing else in the command
can change it, and Claude's file tools can't either. The
[rules page](rules.md#r0-saqtas-own-files) says exactly what git may do.

After a merge conflict in that file, Claude can let git finish or give up, with
`git checkout --theirs .claude/settings.json` or `git merge --abort`. To edit
the conflict by hand, do it yourself, in your own editor.

An agent can also change the shared file through git, for example with
`git apply`. What Saqta sets in `settings.local.json` wins over it: the shell
prefix and the setting that keeps hooks on. But `SAQTA_OFF` or `SAQTA_RULES` in
the shared file's `env` still turns Saqta or its rules off. `saqta doctor`
warns about it and names the file.

## Known limits

- **Moving the `saqta` program.** The script then prints one warning and runs
  commands without protection, and the hooks stop working. Run `saqta init` in
  each project with the program in its new place.
- **Editing a file while Claude's edit waits for approval.** Claude Code
  applies its edit on top of your change, but Saqta's copy is from before your
  change, so undo would also remove it. Saqta warns when this happens, and
  `saqta show ID` names Claude Code's own copy of the text it replaced.
- **Hard links.** An edit breaks a file's hard links, as Claude Code leaves
  them, and undo doesn't join them again.
- **Very large calls.** Saqta can't read a call with more than 64 MiB of input.
  It says so and keeps no version.
- **Other ways in.** MCP servers started through the prefix run supervised as
  your commands for their whole life. A plugin's own hooks run outside Saqta.
- **If a hook can't record its marker,** Saqta treats Claude's command as
  yours: it's kept for undo but not held.
- **Hooks turned off above the project.** `claude --settings` and managed
  settings win over `settings.local.json`. With `disableAllHooks` there, Saqta
  takes all of Claude's commands for yours.

How Saqta reads Claude's commands and session transcripts was checked against
Claude Code 2.1.337 and 2.1.339. Two TLA+ models check the design of the
markers and file-tool calls against Claude Code's measured behavior: see
[docs/models](../models/README.md).

## Background

[Decision 0028](../decisions/0028-claude-code-integration.md) (the prefix and
hooks), [0029](../decisions/0029-reading-claude-code-invocations.md) (reading
Claude's commands), [0030](../decisions/0030-calls-that-never-ran.md) (calls
that never ran), [0032](../decisions/0032-claude-code-file-tools.md) (file
tools), [0059](../decisions/0059-git-updates-shared-agent-settings.md)
(settings your team shares) and
[0063](../decisions/0063-init-keeps-hooks-on.md) (hooks stay on).
