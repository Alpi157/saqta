# Saqta's own failures after a command fail open

## Context

One unreadable path in the end snapshot made a command exit 125 and blocked undo. A failed hold restore had no working exit.

## Decision

- Exit status: the command's own, or 77 if Saqta stopped it or began restoring. Never 125 once it started.
- A post-state Saqta can't read is recorded as unknown, never read as absent. Undo treats it as a conflict that `--force` passes, keeping both versions. The rules never hold it; the kept notice counts it.
- `cmd/N/error` means the effect log may be incomplete (a failed effect or outcome write). Undo then needs `--force`, which restores what was recorded and lists unnamed kept copies. Other failures go to `cmd/N/warnings`, which show displays and undo ignores.
- A restore that fails before its first step leaves no hold. Its message names the files and `saqta undo N`; status lists it until the undo.
- One that fails later stays pending; it may have put back some files. `saqta undo N --resume` finishes it. It first refuses if a path no later effect touches differs from what the command left. Other paths are not compared: a newer version there goes to `holds/N/restore` without a refusal, and the end message names that folder. `--resume --force` moves all newer work there. Dismiss, release and undo name both exits.
- After a background job, the session's next command gets a one-time notice.

## Alternatives considered

- Refuse undo on any journal failure: one unreadable path blocks undo.
- Read an unreadable path as absent: undo could overwrite work it never saw.

## Consequences

A partly unknown command needs `--force` to undo; nothing is lost. A supervisor that dies still makes the wrapper exit 125: the status is unknown.
