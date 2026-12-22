# A SQLite database is one set of files

## Context

A SQLite database is NAME plus NAME-wal, NAME-shm and NAME-journal. The rules judged each alone. A hold put back `dev.db` without the `-wal` that had its rows, or under a `-wal` the agent's server left. It also wrote old content into files a running app had open. The default patterns missed `dev.db-wal`. This refines 0023 and 0048. `saqta undo` is unchanged.

## Decision

- A pattern that matches NAME covers its three companions.
- A hold returns every file of a database to its state before the command, or none. Files the command made there are taken away and kept for release. Without a kept version of each file it needs, Saqta puts back nothing of that database and says so.
- A change to the `-shm` alone, or deleting an empty companion, is no loss.
- A restore never writes into, cuts, replaces or removes a file that another program has open. Right before its first write, a hold looks in `/proc/PID/fd`, and in `/proc/locks` for processes it may not inspect. If it would, that database stays as the command left it, with a notice.
- Linking a deleted or replaced file back writes into none, so that is done.
- A file is a database by its name, its first bytes, or a companion beside it.

## Alternatives considered

- Fix only the patterns. The files still come apart.
- Never hold a database. A wiped one would get only a notice.
- Store the set in the hold's plan. The names follow from NAME.

## Consequences

- An agent's insert beside a writing app gives only the notice.
- A database deleted under a running app comes back with the app's later rows (0066).
- Not seen: another user's idle rollback-mode connection, and a program that opens the file after the look.
