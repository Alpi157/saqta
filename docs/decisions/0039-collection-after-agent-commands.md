# Start collection after agent commands

## Context

Collection ran only after `saqta log`, `show`, `status` or `undo`. A person
who never runs Saqta's CLI never got collection, and their store grew without
bound while their agent worked.

## Decision

After a supervised command ends, the wrapper checks two things: the daily
reservation in `gc-attempt` and the store's temp rotation mark (decision
0040). When either is due it starts `saqta gc --auto` and returns at once.
The collector runs in its own process group with all standard streams on
`/dev/null`, so Claude Code's Esc (SIGTERM to the command's group) doesn't
reach it and the agent waits on no pipe of it. It clears the signal mask it
inherits from the wrapper. It waits for the collector lock, runs the daily
collection when it was reserved, then any pending rotation. Killing it is
safe: expiry is synced before any unlink. A nested `saqta exec` inside a
supervised command never starts one, and `gc --auto` exits at once under
supervision.

When nothing is due the check costs one stat and one small read. The day is
reserved under the collector lock before the spawn, as before.

## Alternatives considered

An agent hook would miss Codex Bash commands and person commands. Running the
collection in the supervisor before it reports would add its time to the
command.

## Consequences

Collection now starts during normal agent use. A store that only sees CLI
use behaves as before.
