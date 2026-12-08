# Calls that never ran

## Context

A call that never runs leaves its marker pending, and the person's identical `!`
command then claimed it and was held. PostToolBatch clears it only when the turn
goes on. In a live run (2.1.339), rejecting a permission prompt ended the turn,
so no batch fired. The session transcript, named in the PreToolUse payload, gets
a `tool_result` for a rejected or auto mode denied call at once. An approved
call gets one only after its command finishes.

## Decision

A marker records the transcript path, its length when the hook ran, and whether
the call is background. Before claiming, the prefix reads what was written
since. A call with a `tool_result` can't be the command starting now, so its
marker is removed and the next one tried. A background call's first result only
says it started, so for it only `is_error: true` counts. Anything unreadable is
no result, and the claim goes ahead. An unparsable line is skipped.

## Alternatives considered

PostToolBatch alone is not sent when a rejection ends the turn. The
PermissionDenied hook covers auto mode only. The interrupted-turn event the
binary describes has an unverified name and payload. Expiry by age fails a slow
approval. Claude Code's denial fields are undocumented.

## Consequences

PostToolBatch clearing stays. The check rests on Claude Code's transcript
records, and on a foreground call having no result before its command starts. A
subagent's rejected call may be recorded elsewhere. A command can't forge its
own result in advance, because that needs the id of a call not yet made. A
process already running could. Saqta guards against accidents, not that
([0004](0004-capture.md)).
