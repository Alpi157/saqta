# Alias observations carry their time

## Context

After each restore Saqta records in `undo-aliases.json` which names alias a file it restored or repaired. Undoing an earlier command uses these to repair the other names of a file it puts back (decision 0009). Each restore maps every entry back through its command's renames and exchanges.

That is right for entries written after the command ran. Holds made it wrong. A hold restores right after its command, so the entries from an earlier hold already name paths as they were before this command. Mapping them again made stale aliases. In the case the holds property found, undoing a later edit of the person's file then refused, even with --force, over a folder it took for an alias.

## Decision

Each entry carries the time it was written: `[origin, actual, recorded_ns]`. A restore maps back only the entries written after its command started. Older entries keep their names; if a mapped entry lands on the same name, the mapped one wins. Entries without a time, from older stores, are mapped as before. The undo folder keeps the times next to its observations so a resumed undo uses the same ones. A stale entry stops blocking undo once a later command renamed, exchanged or removed its name. Under --force, an entry whose name holds another file is left, and undo says so.

## Alternatives considered

- Dropping alias entries at every hold. That loses repairs a later undo of an earlier command needs.
- A second file for the times. Writing two files leaves a window where they disagree.

## Consequences

An old store's entries keep the old behavior until a restore writes them again. Readers before this change can't parse timed entries; Saqta has no users on mixed versions yet.
