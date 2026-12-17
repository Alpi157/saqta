# Store-wide passes go on, and deferral is visible

## Context

One damaged record stopped log, status, gc and temp rotation. One unfinished restore stopped all collection, and gc recorded that as a collection.

## Decision

- A record Saqta can't read is damaged. Log lists it as `damaged`, with a reason naming the file. Status lists it. gc and rotation skip it, keep it, and go on. Each record imports inside its own SQLite savepoint. show and undo of that record still fail, naming the file.
- gc reports each command whose collection fails as an error and collects the others.
- An unfinished restore (an undo, a pending automatic restore, a half-done release) keeps only what it can read (`src/restore/dependencies.rs`):
  - its own command, and the release command for a release;
  - every command whose kept copies or recovery folder its checkpoints, every complete `state.log` frame, its alias observations, or the store's alias and data-handle records name;
  - while a grown file's prefix isn't staged yet, every later command and every command with a recovery folder.
- When a dependency file can't be read, gc defers the whole store, as before, and says why.
- Status lists unfinished restores with their exits, damaged records, and the last real collection. A whole-store deferral goes to `last-gc-deferred` and leaves `last-gc` alone. Errors go to `last-gc-failure`. `last-gc-error` keeps its old meaning.

## Alternatives considered

- Keep the whole store while any restore is unfinished: one forgotten undo stops collection forever.
- Delete damaged records: Saqta would lose data it can't read yet.
- Track dependencies in a new journal file: another format change, and old stores would lack it.

## Consequences

A store with an unfinished restore still shrinks. Old stores need no migration.
