# Retain alias repair paths and record their parent changes

## Context

A command can link a pre-existing inode under a new name, remove its original
name, write through the new link, then remove it too. Another pre-existing
link can survive outside the effects. Capture has the old bytes, but undo
needs a name that still reaches the inode. Across commands, undo can also
repair an alias discovered in prior observations. Moving that alias out and
back changes a directory that the current effect log may never mention.
Repair can also leave that alias's saved lineage out of date for older undo.

## Decision

Keep a pre-image for a removed command-created name if the inode still has
multiple links. Use the existing hard-link capture and freeze rules. Reverse
deletion first, repair through that name, then reverse its creation. Keep the
single-link shortcut for names created by the command.

When planning repair of a discovered alias outside the private undo folder,
record the alias lineage and the parent's identity in the recovery frame.
Carry those names
through subsequent reverse renames and exchanges. Drop them when undo removes
their created subtree. At the end, publish the final directory
state and alias lineage only if their recorded identities still match.
Conflict and lineage checks still compare the current state with the
observation.

Repair another name only while it holds a version (mode, size and time) that
the command or its hold recorded for the file. Anything else stays, even with
`--force`.

## Alternatives considered

Scanning the tree is slow and misses links outside it. Ignoring directory
timestamps could accept newer user work.

## Consequences

Deleting a newly created shared link can retain its inode in quarantine.
Unshared creates still record metadata only. Recovery fields default to empty
in old checkpoints. Resume reuses the saved identities.
