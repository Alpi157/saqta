# Proof that a lookup failed survives folders going away

## Context

When a component of a call's path is missing, Saqta watches the folders above
it with inotify. If the name never appears, the call failed: a failed attempt,
not a gap. Any delete or move of a
watched folder defeated the proof. Two processes removing one tree by path
therefore left gaps in every run, though undo restored every file.

Dogfood session 2, command 230, had a different cause. Two vite threads ran
`mkdir dist/assets` before `dist` existed, then made `dist`. The name appeared,
which rightly defeats the proof, but mkdir can't lose data at all.

## Decision

Each ancestor folder is watched for one name: the next component on the path.
Only that name being created or moved in, a queue overflow or an unmount
defeats the proof. A folder deleted or moved away leaves the path missing. A
deleted folder can't gain entries, and putting a folder back on the path shows
up as a create or move in a watched ancestor.

The same proof covers a delete or rmdir whose entry vanished between Saqta's
stat and its copy, while the pinned folder is still at that path.

A mkdir, mknod or symlink whose folder is missing can't lose data, since those
calls never replace an entry. Its attempt is journaled only once proven
failed; if the folder appeared meanwhile, nothing is journaled.

## Alternatives considered

Ignore all removal events: a folder moved back into place would go unseen.
Watch only the nearest folder: a renamed ancestor could bring the name back.

## Consequences

Busy ancestor folders send more events. Past 256 reads Saqta keeps the gap. A mount appearing on the path during
the call is not seen, as before.
