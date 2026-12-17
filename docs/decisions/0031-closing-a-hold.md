# Closing a hold

## Context

Release refuses when a restored path changed again, so it never overwrites
newer work. Nothing else closed a hold, so a hold the person had dealt with
stayed open forever. gc also kept every command with a hold plan, open or
released, and never deleted a hold folder, so held data never aged out (F8).

## Decision

`saqta dismiss ID` closes an open hold and changes no files. It writes
`holds/ID/dismissed` under the command's undo lock and starts no journal entry.
It has release's person checks. It refuses a pending automatic restore or an
unfinished release.

`hold::keeps_command` decides retention. A pending restore, an open hold or a
release in progress keeps the command. A released hold keeps it while the
release command exists, because undoing the release checks `released`. A
dismissed hold doesn't. When gc collects a command it renames `holds/ID` to
`holds/.collect-ID`, then deletes it. A non-dry gc first removes leftover
tombstones.

## Alternatives considered

- A flag on release. A destructive action and a safe one would be one
  forgotten flag apart.
- Letting release overwrite newer changes. Never.
- Expiring open holds automatically. It drops versions the person never saw
  and hides the signal.
- Keeping released holds forever. The store grows without bound, and a hold
  can keep unrelated scratch data (hold 58 from dogfooding does).
- Deleting hold folders in place. A crash could leave one half deleted, with
  `ready` but no `plan`, and the command's record would fail to load.

## Consequences

Dismissal is final. Dismiss and release on a pending restore name its exits,
`saqta undo ID --resume` and `--resume --force` (decision 0050). The held versions stay until gc collects the command,
which for an old command is the next gc. The log and show report `dismissed`.
The index summary version goes to 3, so cached rows rebuild once.
