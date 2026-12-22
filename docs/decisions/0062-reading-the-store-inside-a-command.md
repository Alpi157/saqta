# Reading the store inside an agent's command

## Context

Saqta's messages point an agent to `saqta show ID`, but inside a supervised command `show`, `log` and `status` failed. They create folders, update the index, drop stale markers and recover records, and R0 refuses that. Each try was journaled as blocked.

## Decision

Inside a supervised command these three read the store and write nothing. This refines 0005 and 0012.

- The records decide. A summary from the index counts only for a finished command whose record hasn't changed since, by the same stamp that `log` uses outside.
- SQLite creates files beside a WAL database even to read it. So Saqta opens the index as immutable, and drops what it read if the file changed meanwhile or part of the index is in the WAL.
- An effect log that ends inside a line is listed up to there, with a note. Recovery waits for a person's terminal.
- A damaged record is listed with its reason, as outside (0051). `show` gives the same error.
- `undo`, `gc`, `release` and `dismiss` still refuse.

## Alternatives considered

- Let Saqta's own binary past R0. An agent can run it with any arguments and environment.
- Ask the supervisor to do the writes. That is a way to change the store from inside.
- Read every record and never the index. `status` goes through all of them, which is slow in a large store.

## Consequences

- `log` reads only the commands it lists, so it is quicker inside than outside.
- An index left with a WAL, after a crash, isn't used inside. `status` takes longer then.
- In a sandbox with its own PID namespace, the asking command can't see its supervisor and lists itself as `incomplete`.
