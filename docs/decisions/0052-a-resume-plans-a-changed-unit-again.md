# A resume plans a changed unit again

## Context

A resume replayed a plan made before a person's edit. Some restores could never finish.

## Decision

- A plan splits into units, each starting at the plan's first step or at a move or exchange of a project path. Other steps read only the store and publish to the project.
- Each checkpoint keeps what the plan expects at every project path it names: the state when planned, or after the last step that changed it.
- Before a resume changes anything, and at each unit start, Saqta compares those paths with the disk by identity, mode, size and mtime (a folder by identity only). On a difference it refuses and names `saqta undo N --resume --force`.
- If the unit's first step provably never ran, that plans the rest of the effect again from the disk: from the bookkeeping before the unit was planned, with the changed paths as conflicts, skipping names already put back. A unit that may have run replays, also from a finished cross-device copy.
- A resume raises its serial to the largest in `recovery.log`.
- A rename or exchange whose input is gone says so and isn't counted as reversed; a hold keeps the note in `notes.log`.
- A folder step moves a file in its way aside.

## Alternatives considered

- Skip the step (bb33229): later steps can't finish.
- Skip the file: a held path loses its original.
- Always plan again: wrong once the first step ran.

## Consequences

Effects a resume hasn't reached keep the older checks. Known gaps: a parent folder replaced by a file or symlink, a deleted staging temp, and a restore an older build left pending, which has no units to plan again.
