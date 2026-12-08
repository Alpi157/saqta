# Reading Claude Code's invocation and markers

## Context

Claude Code appends `< /dev/null && pwd -P >| /tmp/claude-<hex>-cwd` after a
command, reads that file, then removes it. It quotes a command only when needed,
so `ls` arrives as `eval ls`. A denied call gets PreToolUse and PostToolBatch,
never PostToolUse.

## Decision

Capture skips one record: creating a missing file at exactly the cwd path named
by this invocation's tail. A missing file has no old version, so no data is
lost. An existing file or a symlink target is recorded.

A bare word is read only at the fixed end and must equal the marker's command.
It has no space, so no other command can end the invocation with it, and no
quote, so a quoted command can't produce it.

PostToolBatch silently clears pending markers of foreground Bash calls. One that
ran has claimed its marker by then. Background markers stay.

## Alternatives considered

Ignoring the cwd file at undo time still journals it, and undo, holds and
display each need the exception. Accepting any created, now missing file changes
the undo contract for every agent. Copying Claude Code's list of unquoted
characters rests on an undocumented rule. Clearing every pending marker would
strip a background call whose prefix starts later. Expiry by age fails a person
who takes minutes to approve. The environment can't tell `!` from tool commands.

## Consequences

Open: whether PostToolBatch follows a rejected prompt or Esc, and a background
call's shape under the prefix. Without the tail, a one-word background command
would run unwarned as the person's. Known gap: 2.1.339 omits `< /dev/null` when a
command has a heredoc or redirects input. Such agent commands run as the
person's, without rules, and undo needs `--force`.
