# A changed pre-image keeps only its group

## Context

Decision 0010 kept the whole store when any retained pre-image's metadata had
changed. The dogfood store collected nothing from December 8 on. Command 202
kept hard links of Git's `.git/objects/*/tmp_obj_*` names, whose inodes still
had the final object name. Later Git commands touched those objects' mtime
("freshening"), so the check failed every day.

## Decision

gc builds a group: each command with a missing or changed pre-image, plus
every command that keeps a copy of the same inode, by the kept copy's inode or
by the recorded identity of the file it came from. The group gets no early
content collection and no size collection. It goes as a whole when every
member reaches the whole-command age and none is protected. Everything else
is collected as usual. Until the group goes, `last-gc-error` and
`saqta status` name its commands and reasons, and gc's report has a `kept`
field.

## Alternatives considered

Ignoring mtime-only changes would hide a real write through a shared inode
that restored the old mtime. Keeping the group forever would bring back the
unbounded store.

## Consequences

A group can hold older versions past the size limit for up to the
whole-command age. After that its pre-images are gone, like any old command's.
