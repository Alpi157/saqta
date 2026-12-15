# --force undo leaves a replaced grown file and goes on

## Context

When a command only grows a file, Saqta keeps no copy: the original is its prefix (decision 0009). The holds property found two problems once the file changed later.
- Undo took the prefix from any large enough file at the name. With --force, the first bytes of whatever replaced it came back as the "original".
- If the new file was shorter, undo failed with "missing original prefix for grown file", even with --force.

It also found undo --force stopping when a later command made a recorded path's parent a file.

## Decision

- The live file serves as the prefix only if it passed the conflict check, and no undo of an earlier command, run since, rewrote it in place. The same inode proves nothing.
- Otherwise the file is followed from where the command left it; the first later command, not undone, that recorded it decides. An undone one only lends a kept copy still unchanged. If it kept a copy of the file as this command left it, that copy serves. Growth never below the prefix keeps it: a later post-state, or a copy kept at its next change, serves too. If it changed the file otherwise, undo refuses: undo that first.
- If no later command recorded it, it was replaced outside Saqta. --force leaves it, says so and undoes the rest. Without --force the conflict refusal comes first.
- A path undo must make again whose parent is gone or is now a file, where this command doesn't bring the folder back, is a conflict (see 0045).

## Alternatives considered

A copy before growth costs one per append.

## Consequences

With no copy left, undo says so.
