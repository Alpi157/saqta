# A SQLite database is one set of files

## Context

A SQLite database is NAME plus NAME-wal, NAME-shm and NAME-journal. The rules judged each alone. A hold put back `dev.db` without the `-wal` that had its rows, or under a `-wal` the agent's server left. It also wrote old content into files a running app had open. The default patterns missed `dev.db-wal`. This refines 0023 and 0048. `saqta undo` is unchanged.

## Decision

- A pattern that matches NAME covers its three companions.
- A hold returns every file of a database to its state before the command, or none. Files the command made there are taken away and kept for release. Without a kept version of each file it needs, Saqta puts back nothing of that database and says so.
- A change to the `-shm` alone, or deleting an empty companion, is no loss.
- Right before its first write, a hold looks for another program with a file of the database open: in `/proc/PID/fd`, and in `/proc/locks` for processes it may not inspect. Then that database stays as the command left it, and the message says so. Files that were only deleted are linked back.
- A file is a database by its name, its first bytes, or a companion beside it.

## Alternatives considered

- Fix only the patterns. The files still come apart.
- Never hold a database. A wiped one would get only a notice.
- Store the set in the hold's plan. The names follow from NAME.

## Consequences

- An agent's insert beside a writing app is no longer reverted.
- A wipe of a database that another program has open gives only the notice.
- Not seen: another user's idle rollback-mode connection, and a program that opens the file after the look.
