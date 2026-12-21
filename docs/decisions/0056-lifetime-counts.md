# Stats count a command when gc deletes it

## Context

`saqta stats` gives lifetime counts, but gc deletes old commands. An interruption must never count an event twice or lose it, and a supervised command must not get slower.

## Decision

- A command's folder is the record. Nothing is counted while it runs; only its version is new, in `meta`.
- Before gc deletes commands, it writes their counts to `stats.json` under `leaving`, in one durable atomic write. When the folders are gone, one more write adds them to `gone`.
- So after a crash a command is in its folder, in `leaving`, or in both. Joined by its id it counts once. Its facts only grow and a deletion only removes, so the larger value is right.
- `stats` never locks or writes. If the ledger changed during its scan, it scans again.
- A command that can't be counted isn't deleted, and gc reports why.
- `undo-how.json` in the command's folder says whether an undo used `--force` or was resumed. It counts once `undone` exists. A refused undo leaves no trace in the folder, so it adds one to the ledger. If that write fails, it isn't counted.
- A store without a ledger was made by an older Saqta: stats says that its counts start late. A damaged ledger is renamed, never overwritten.

## Alternatives considered

- A counter per event: a write per command, and a crash between the event and its counter counts wrong.
- An append-only event log: grows forever.
- SQLite: `journal.db` is an index that can be rebuilt. These counts can't.

## Consequences

The ledger grows by one date per day of use. An older Saqta's gc on the same store deletes without counting.
