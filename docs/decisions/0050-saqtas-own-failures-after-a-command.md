# Saqta's own failures after a command fail open

## Context

One unreadable path in the end snapshot made a command exit 125 and blocked undo for good. A failed hold restore left a plan with no working exit.

## Decision

- Exit status: the command's own, unless Saqta stopped it (R1) or changed files after it, then 77. Never 125 once the command started.
- A post-state Saqta can't read is recorded as unknown, and the snapshot goes on. Unknown is never read as absent. Undo treats it as a conflict that `--force` passes, keeping both versions. The rules never hold it; the kept notice counts it.
- `cmd/N/error` means the effect log may be incomplete (an effect or outcome write failed). Undo then needs `--force`, which restores what was recorded and lists kept copies no effect names. Other failures (snapshot, child, end, rules) go to `cmd/N/warnings`, which show displays and undo ignores.
- A restore that fails before changing any file leaves no hold. Its message names the files and `saqta undo N`.
- A restore that fails after changing files stays pending. `saqta undo N --resume` finishes it. If it refuses over newer work, `--resume --force` moves that work to `holds/N/restore`, then finishes. Dismiss, release and undo name both exits.
- After a background job, the session's next command gets a one-time notice of such a failure, and status lists it.

## Alternatives considered

- Refuse undo on any journal failure: one unreadable path makes a command nobody can undo.
- Read an unreadable path as absent: undo would put a file back over work it never saw.

## Consequences

A partly unknown command needs `--force` to undo, and nothing is lost. A supervisor that dies still makes the wrapper exit 125, since the status is unknown.
