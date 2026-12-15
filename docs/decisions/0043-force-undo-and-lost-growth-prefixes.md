# --force undo leaves a replaced grown file and goes on

## Context

When a command only grows a file, Saqta keeps no copy: the original is the live file's prefix (decision 0009). The holds property found two problems once that file changed later.
- Undo took the prefix from any large enough file at the name. With --force, the first bytes of whatever replaced or rewrote it came back as the "original".
- If the new file was shorter, undo failed with "missing original prefix for grown file", even with --force. Nothing else was undone.

It also found undo --force stopping partway when a later command had turned a parent of a recorded path into a file.

## Decision

- The live file serves as the prefix only if it passed the conflict check. The same inode proves nothing: a later write can rewrite it in place.
- Otherwise the first later command, not undone, that recorded the same file decides. If it kept a copy of the file as this command left it, that copy serves. If it changed the file otherwise, undo refuses: undo that command first.
- If no later command recorded it, someone replaced it outside Saqta. --force leaves it as it is and says so. The rest is undone. Without --force the conflict refusal comes first.
- A path undo must make again whose parent is gone or is now a file, where this command doesn't bring the folder back, is a conflict (see 0045).

## Alternatives considered

Copying before growth costs a copy per append. Moving a blocking file aside touches a path the command never named.

## Consequences

With no copy left, undo says the bytes are gone instead of restoring wrong ones. Later commands are undone first.
