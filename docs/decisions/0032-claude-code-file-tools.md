# Claude Code's file tools

## Context

Claude Code's Edit, Write, MultiEdit and NotebookEdit write from its own
process, so no supervisor sees them. PreToolUse fires before the permission
prompt. A rejected, refused or failed call can send no further event.

## Decision

PreToolUse opens a journal and keeps a copy of the target, as supervised capture
does. When a closing event proves the call is over (PostToolUse, a batch, Stop,
SubagentStop, a transcript result, SessionEnd, or Claude Code gone), Saqta
observes the file. Unchanged bytes and mode record nothing. The same inode with
new content is a modify. Anything else is a delete of the kept version, then a
create. A path that existed with no copy can only be "not protected". A copy is
never dropped while the call could still write. Until it closes, the command is
"pending" and undo refuses it.

Claude Code's `originalFile` shows what it replaced. If it differs from the kept
copy, the file changed while the prompt waited. Saqta keeps both: the effects
use the kept version, and Claude Code's text goes to `replaced-<seq>` with a
warning.

## Alternatives considered

- A staging area: a second copy store beside journals and gc.
- Deciding by events: a rejection sends no event, so a lost copy is possible.
- A pre-image built from `originalFile`: fabricated metadata breaks undo's
  identity checks and gc's pre-image checks.
- Hard links instead of copies: exact for in-place concurrent changes, but they
  need alias freezing, which no hook can do.

## Consequences

Every changing call is one undoable command. Undo of a stale edit also removes
the person's change. A call stays pending if Claude Code
crashes, until the next session starts, gc runs, or undo finds it gone.
