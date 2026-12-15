# A per-session list of commands

## Context

Deciding who owns a version reads the session's earlier commands. `History::load` and `hold::session_commands` found them by reading the meta of every folder under `cmd/`. Their cost grew with the store, not the session. With 5,000 commands, 50 of them in the session, ownership took 42 ms of a 113 ms command (debug build).

## Decision

Each session gets an append-only list of command ids in `$SAQTA_HOME/sessions/`. The file is named after the session id when that is short and plain, and after its FNV-1a hash otherwise.
- `Journal::start` appends the id before it writes the command's meta. A list may name a command with no meta, never the other way round.
- Readers drop duplicates, skip missing folders and check that each meta names the session. A hash collision or a stale id costs a read, not a wrong answer.
- A store from before the lists has no `sessions/.complete`. The first reader takes `sessions.lock`, scans `cmd/` once, appends, syncs, then writes the marker. Appends only, so a command starting meanwhile loses nothing.
- A failed append removes the marker, so the next reader rebuilds.
- gc removes a list idle for 30 days whose commands are all gone.

## Alternatives considered

- A table in `journal.db`. That database is a rebuildable index that only the CLI's `refresh` opens; starting a command doesn't touch it, and an append is enough.
- Scanning only recent ids. A long session can reach back past any fixed window.

## Consequences

Ownership took 3.2 ms with 5,000 commands and with 500 (debug build). The whole command went from 113 ms to 36 ms. The one-time rebuild added 60 ms at 5,000 commands. The Codex PostToolUse lookup still scans `cmd/`; it runs once per patch.
