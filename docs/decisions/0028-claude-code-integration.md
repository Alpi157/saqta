# Claude Code through a shell prefix and exec-form hooks

## Context

Claude Code 2.1.337 runs `CLAUDE_CODE_SHELL_PREFIX` with one argument for every
Bash call, `!` command, shell-form hook and status line refresh. Tool and `!`
arguments hold `eval <command> < /dev/null && pwd -P >| /tmp/claude-<hex>-cwd`.
Hooks run under `sh -c`. Only agent calls fire PreToolUse.

## Decision

Settings point the prefix at a script that execs `saqta __claude-shell`. A shell
parent passes through under `/bin/sh`. Everything else runs supervised like
`saqta exec`. Exec-form hooks write a marker with the agent's command, and the
prefix claims a marker whose exact command occurs in its argument. Claimed
commands get R1 to R7. Unclaimed ones are the person's: undoable, never held.
Only PostToolUse and PostToolUseFailure for foreground calls warn about an
unclaimed marker. A guard and deny rules keep file tools off Saqta's settings.

[0029](0029-reading-claude-code-invocations.md) covers how that argument and the
markers are read.

Text an agent reads is an interface. The hold message names a separate terminal
for release, because a `!` command is refused.

## Alternatives considered

A Bash rewrite misses `!` commands. Supervising the status line would journal 30
refreshes in six minutes.

## Consequences

A missing script fails open with one warning. A failed marker write makes an
agent command a person command. Journals keep 4 KiB of command text. MCP stdio
servers would run supervised. A plugin hook runs outside Saqta. `/exit` with
background jobs is unmeasured.
