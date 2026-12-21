# Stats count a command when gc deletes it

## Context

`saqta stats` gives lifetime counts, but gc deletes old commands. An interruption must not count an event twice or lose it, and supervised commands must not get slower.

## Decision

- A command's folder is the record. Only its version is new, in `meta`.
- Before gc deletes commands, it writes their counts to `stats.json` under `leaving`, in one durable atomic write. When the folders are gone, another write adds them to `gone`.
- So after a crash a command is in its folder, in `leaving`, or in both. Joined by its id it counts once: its facts only grow, so the larger value is right.
- **gc comes first.** Counting never decides what it deletes. Counts that can't be read or saved are lost. gc reports that once per run, and stats says how many commands it knows are missing.
- `stats` only reads. If the ledger changed during its scan, it scans again.
- Refused means that Saqta declined an undo it could otherwise do. Undoing an undone command is a repeat, not counted. A refusal adds one to the ledger; `undo-how.json` in the folder describes a finished undo.
- Without a ledger, or with a damaged one, counts start from what the store still keeps, and stats says so.

## Alternatives considered

- A counter per event: a write per command, and a crash can miscount.
- An event log: grows forever.
- Keep what can't be counted: the store grows without bound.

## Consequences

The ledger grows by one date per day of use. Known gaps: when `stats.json` can't be written even after gc deleted, only gc's error tells. An older Saqta's gc deletes without counting. A refusal that can't be written isn't counted.
