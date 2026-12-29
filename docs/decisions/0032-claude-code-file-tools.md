# Claude Code's file tools

## Context

Claude Code's Edit, Write, MultiEdit and NotebookEdit write from its own
process, so no supervisor sees them. PreToolUse fires before the permission
prompt. A rejected, refused or failed call can send no further event.

## Decision

PreToolUse opens a journal and keeps a copy of the target. When an event proves
the call is over (PostToolUse, a batch, Stop, SubagentStop, a transcript result,
SessionEnd, or Claude Code gone), Saqta observes the file. Unchanged bytes and
mode record nothing. The same inode is a modify, anything else a delete and a
create. A path with no copy is "not protected". Until it closes, the command is
"pending" and undo refuses it.

Only an event right after the write reports it: PostToolUse, or a batch whose
text for the call is a recorded success text. A transcript result only closes
it. Saqta reads it, and the file, at the next prompt, so your changes since the
write would count as Claude's. Without a report the end state is unknown
([0050](0050-saqtas-own-failures-after-a-command.md)): plain undo refuses,
`--force` keeps both versions.

If `originalFile` differs from the kept copy, the file changed while the prompt
waited. Claude Code's text goes to `replaced-<seq>` with a warning.

## Alternatives considered

- Deciding by events: a rejection sends none, so a lost copy is possible.
- A pre-image built from `originalFile`: fabricated metadata breaks undo.
- Hard links instead of copies: they need alias freezing.

## Consequences

Undo of a stale edit also removes the person's change. A batch that closes a
call whose PostToolUse was lost leaves a short gap between the write and the
batch: a change in it counts as Claude's. New wording in Claude Code makes undo
refuse. A crashed call stays pending until the next session, gc or undo.
