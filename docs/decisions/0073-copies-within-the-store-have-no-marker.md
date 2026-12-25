# Copies within the store have no marker

## Context

Every copy that an undo makes had a marker file (0009): written before the copy, and again when the copy was whole. A resume reads it to learn whether the copy began, ended or was published. Undoing one appended file with two names makes five copies, so ten markers, each written to a new file and renamed. That was half of the undo's time.

## Decision

- A copy from the store to the store has no marker. It is made under a temporary name and gets its own name in one rename, when it is whole. Only this step makes that name, so the name says that the step is done.
- A resume compares the kind, the permissions, the time and the size with the source. If they differ, as after a power cut, it keeps that file aside as `partial-...` and copies again. The source stays until later steps.
- A copy into the project keeps its marker: another program can make a file there at any time. So does a move between filesystems, which must know that the copy is whole before it deletes the source.
- A marker that an earlier run left is still followed.

## Alternatives considered

- Put the copy's progress in the undo log: another field in its state, for something that the name already says.
- Hard links in place of copies: the next step writes into the source.

## Consequences

Undoing 4,000 files that were appended through links takes about half the time. A killed copy stays in the recovery folder as `.saqta-restore-...` and goes with the folder. The steps, their order and the kept versions are the same.
