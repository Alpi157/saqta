# One bad kept version costs one entry

## Context

Twice a kept hard link was not the version its entry describes.

- A server renamed a new file over a name between capture's look and its link. Reading the record failed: `show`, `undo` and `undo --force` refused, and twenty kept files were stuck.
- An app with a rollback-mode database open rolled the agent's new journal back into its old file. The link held an empty file, which the restore put back whole.

## Decision

- After the link, capture looks at what it holds, and the record describes that file: the one the call is about to remove. A link that fails over such a rename is made again.
- A kept version that is gone, or is not the file its entry describes, marks that entry alone. `show` and `log` name it. A hold leaves its path out with what is tied to it (0066). Plain undo refuses and names `--force`, which undoes the rest and puts the store's file in the recovery folder (0047).
- Such an entry never proves that a file is the agent's. gc treats its command like one whose kept version changed (0041).
- A database's kept file that is smaller than at the delete was emptied or cut short by the program that has it open: handled alike.
- The journal format stays: the mark is worked out on reading.

## Alternatives considered

- Link the file the look found, by descriptor: the call then removes another file, unkept.
- Rewrite old records: the log is append-only.

## Consequences

Such records from alpha.2 are readable. A cut log or unreadable meta file still damages a record. A database wrecked at its old size goes unnoticed until Saqta keeps real copies.
