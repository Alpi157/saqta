# Reading Claude Code's invocation and markers

## Context

Claude Code appends `&& pwd -P >| /tmp/claude-<hex>-cwd` after a command, reads
that file, then removes it. It puts `< /dev/null` first unless the command has
its own input, such as a heredoc. It quotes a command only when needed, so `ls`
arrives as `eval ls`.

## Decision

Capture skips one record: creating a missing file at exactly the cwd path named
by this invocation's tail. A missing file has no old version, so no data is
lost. An existing file or a symlink target is recorded.

A bare word is read only at the fixed end and must equal the marker's command.
It has no space, so no other command can end the invocation with it, and no
quote, so a quoted command can't produce it.

A quoted command also matches when it ends at the fixed end. Inside quotes every
`'` is written `'"'"'`, so one command never holds `eval ` and a real opening
quote.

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

A live run showed background calls have the usual shape, and a rejected prompt
sends no PostToolBatch. [0030](0030-calls-that-never-ran.md) covers calls that
never ran.
