# Saqta's own failures after a command fail open

## Context

One stat error in the end snapshot made a command exit 125 and blocked undo for good, even with `--force`. A hold whose restore then failed left a plan that dismiss, release and undo each pointed at another route that failed too.

## Decision

- A post-state Saqta can't read is recorded as unknown, with its reason, and the snapshot goes on. Unknown is never read as absent. Undo treats it as a conflict: plain undo refuses and names `--force`, which moves what is there to the recovery folder. The rules don't hold an unknown change; the kept notice counts it and show gives the reason.
- `cmd/N/error` now means the effect log may be incomplete: an effect or outcome write failed. Plain undo refuses and names `--force`; `--force` restores what was recorded and lists the kept copies no effect names. Saqta's other failures (snapshot, child, end, rules) go to `cmd/N/warnings`. Show displays them, and undo does not refuse over them.

## Alternatives considered

- Keep refusing undo on any journal failure: it turns one unreadable path into a command nobody can undo.
- Read an unreadable path as absent: undo would then put a file back over work it never saw.

## Consequences

A command whose post-state is partly unknown needs `--force` to undo. Nothing is lost: the version at an unknown path goes to the recovery folder. An old store reads as before, but an old `error` file about a snapshot still asks for `--force`.
