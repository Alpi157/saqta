# Saqta's own failures after a command fail open

## Context

One unreadable path made a command exit 125 and blocked undo. A failed hold restore had no exit.

## Decision

- Exit status: the command's own, or 77 if Saqta stopped it or began restoring. Never 125 once it started.
- A post-state Saqta can't read is recorded as unknown, never read as absent. Undo treats it as a conflict; `--force` keeps both versions. The rules never hold it.
- `cmd/N/error` means the effect log may be incomplete (a failed effect or outcome write). Undo then needs `--force`, which restores what was recorded. Other failures go to `cmd/N/warnings`; undo ignores them.
- A restore that fails before its first step leaves no hold. Its message names the files and `saqta undo N`; status lists it until undone.
- One that fails later stays pending and may have put back some files. `saqta undo N --resume` finishes it, refusing first if a path no later effect touches differs from what the command left. Other paths are not compared: a newer version there goes to `holds/N/restore` unrefused, and the end message names it. Dismiss, release and undo name `--resume` and `--resume --force`, which moves all newer work there.
- Any resume refuses if the move it stopped at lost its source to a newer entry. `--force` moves that entry aside and says it left the destination as it is.
- After a background job, the next session command gets a one-time notice.

## Alternatives considered

- Refuse undo on any journal failure: one unreadable path blocks undo.
- Read an unreadable path as absent: undo could overwrite unseen work.

## Consequences

A partly unknown command needs `--force`; nothing is lost. A dead supervisor still means exit 125: the status is unknown.
