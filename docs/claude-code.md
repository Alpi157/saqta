# Protect a Claude Code project

Run `saqta init --claude` in your project's git repository, in your own
terminal. You can also pass the project directory explicitly. Saqta uses the
canonical git root. It refuses its own repository because its tests run
supervisors and the kernel allows one seccomp listener per process chain.

Init writes `$SAQTA_HOME/bin/claude-shell`, a small script that runs the binary
you used for init. It then adds four things to `.claude/settings.local.json`:

- `env.CLAUDE_CODE_SHELL_PREFIX`, pointing at that script.
- Four exec-form hooks that run `saqta hook claude`: PreToolUse for Bash and
  the file tools, PostToolUse and PostToolUseFailure for Bash, and
  PostToolBatch.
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
Saqta keeps no versions of files those tools change yet.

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
rules never stop, restore or hold it. Protected settings stay protected.

When Claude Code ends a tool batch, Saqta clears the marker of any call that
never ran. Claude Code sends no such event when your rejection ends the turn, so
before matching, Saqta also checks Claude Code's session transcript. A call that
already has a result (you rejected it, auto mode denied it, or it was stopped
before it started) is never matched. Typing the same command with `!` keeps it
yours.

# Uninstall

Run `saqta uninstall --claude [PROJECT]` in your own terminal. An unchanged
settings file returns to its exact original bytes, and a file init created is
removed. After later edits, for example permissions Claude Code added, Saqta
removes only its own entries. If it can't prove what is its own, it refuses
before changing anything. The script goes when no project uses it.

# Limits

Moving the saqta binary makes the script print one warning and run commands
unprotected. Running init again only rewrites the script and says "Already
configured", so the hooks keep the old path. Run `saqta uninstall --claude`,
then `saqta init --claude`. If a hook can't write its marker, an agent
command is treated as yours. MCP stdio servers started through the prefix would
run supervised as your commands for their whole life. `/exit` with background
jobs is unmeasured. A plugin hook runs outside Saqta. Run `saqta release` or
`saqta dismiss` in a separate terminal. A `!` release or dismiss runs inside the
session, and Saqta refuses it.

The check for calls that never ran reads only the main session transcript. If a
subagent's call is rejected and its result is written elsewhere, its marker can
stay for up to an hour, and a `!` command with exactly the same text in that
time is treated as Claude's. The check relies on Claude Code's transcript
records, a `tool_result` with the call's `tool_use_id`, as seen in 2.1.339.

Only `/tmp/claude-<hex>-cwd` has been seen as the cwd file. If Claude Code ever
writes it elsewhere, Saqta records it like any file, and undo of that command
then needs `--force`.
