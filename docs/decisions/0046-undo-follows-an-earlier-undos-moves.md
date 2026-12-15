# Undo follows the moves of an earlier command's undo

## Context

The nightly holds property found it: command 1 exchanged folders `d1` and `d2`. Command 2 grew `d1/f0`, which keeps no copy (decision 0043). Undo of command 1 moved the folders back. Undo of command 2 found another file at `d1/f0` and refused; `--force` left the file grown.

## Decision

- Before its checks, undo of N finds commands that ended before N started and were undone after N ended. It replays their renames and exchanges backwards (`src/restore/relocate.rs`), except those a hold had already reversed.
- A move counts only if the object at its restored name now has the identity the earlier command recorded, or that of what N left at the move's source (`--force` moves what is there). No command between them may have renamed or removed that name.
- A path where N left a file moves only if that file is there unchanged: same identity and post-state. A path N removed moves only if nothing is at the new name. Otherwise undo uses the old name, as before: it refuses, and `--force` leaves a changed grown file.
- A rename or exchange whose names would nest keeps its old names.
- The map is kept in the recovery state, so resuming uses the same names.

## Alternatives considered

Journaling each undo's moves needs a format change; the earlier command's journal already has them.

## Consequences

Undo of N now works where its files only changed in place. Where N created, deleted or renamed something in the folder, plain undo of the earlier command refuses (the folder changed), and `--force` puts a copy in its place. The copy has a new identity, so undo of N restores at the old name and keeps every version.
