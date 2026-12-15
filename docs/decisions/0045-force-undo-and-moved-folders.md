# --force undo and folders moved since

## Context

The holds property found these:
- A command deleted `d0/f0`; a later one moved folder `d0` or put a file there. Undo of the first stopped partway.
- After `undo --force` moved a folder aside, undo of the command that moved it failed.
- A file the renaming command grew was then only in undo 1's recovery folder; undo found no prefix.

## Decision

- A path undo must make again whose parent is gone or a file, and no folder above it restored by this command, is a conflict. --force moves a blocking file aside and makes the missing folders, above both names of an exchange, with the nearest remaining folder's mode. It checks again before each step, as another undo may move a folder.
- Undoing a rename under --force, when the moved folder is no longer at its new name, leaves what is there and makes the old folder again, empty, with its recorded mode. A failed rename counts for nothing.
- A grown file's prefix may come from the same unchanged file at its new name, followed through later moves, or from an earlier undo's recovery folder: a handle with the same identity, or a copy whose recovery.log state is the grown file. Without a recorded post-state, its last change must fall in the command's run, with 20 ms of slack for the coarse clock.
- Only a file counts as another name of a file: --force can leave a folder where one was.

## Alternatives considered

Moving the folder out of another undo's recovery folder undoes that undo. Refusing leaves files only in the store.

## Consequences

Undo no longer stops partway. The folder's other files stay in the first undo's recovery folder.
