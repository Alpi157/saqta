# --force undo and folders moved since

## Context

The holds property found these.
- A command deleted `d0/f0`. A later command renamed folder `d0` away or put a file there. Undo of the first command stopped partway.
- After `undo --force` of one command moved a folder aside, undo of the command that had moved that folder failed under it.
- A file grown by the renaming command was then in undo 1's recovery folder, with no recorded post-state. Undo found no prefix.

## Decision

- A path undo must make again whose parent is gone or is now a file, with no folder above it restored by this command, is a conflict. --force moves a blocking file aside and makes the missing folders, with the nearest remaining folder's mode. It checks again before each step, since another undo may have moved a folder aside.
- Undoing a rename under --force, when the moved folder is no longer at its new name, leaves what is there now and makes the old folder again, empty, with its recorded mode. A failed rename counts for nothing.
- A grown file's prefix may come from the same unchanged file at its new name, followed through later renames and exchanges, or from an earlier undo's recovery folder: a handle with the same identity, or a copy whose recovery.log state is the grown file. Without a recorded post-state, its last change must fall inside the command's run, with 20 ms of slack for the coarse file clock.

## Alternatives considered

Moving the folder back from another undo's recovery folder would undo that undo. Refusing left files only in Saqta's store.

## Consequences

Undo no longer stops partway. The folder's other files stay in the first undo's recovery folder, listed in its recovery.log.
