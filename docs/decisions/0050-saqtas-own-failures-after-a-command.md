# Saqta's own failures after a command fail open

## Context

One unreadable path made a command exit 125 and blocked undo. A failed hold restore had no exit.

## Decision

- Exit status: the command's own, or 77 if Saqta stopped it or began restoring; never 125.
- An unreadable post-state is recorded as unknown, never as absent. Undo treats it as a conflict; `--force` keeps both versions. The rules never hold it.
- `cmd/N/error` means the effect log may be incomplete (a failed effect or outcome write). Undo then needs `--force`, which restores what was recorded. Other failures go to `cmd/N/warnings`; undo ignores them.
- A restore that fails before its first step leaves no hold. One changed path no longer causes that (decision 0066). Its message names the files and `saqta undo N`; status lists it until undone.
- One that fails later stays pending and may have put back some files. `saqta undo N --resume` finishes it, refusing first if a path no later effect touches differs from what the command left. Other paths cause no refusal: a newer version there moves with its folder when a step moves that, or goes to `holds/N/restore` when a step replaces it. Dismiss, release and undo name it and `--resume --force`, which skips that check.
- Any resume refuses over a person's change to a path the rest of its plan names. `--force` plans that effect again if its next unit never ran (decision 0052).
- After a background job, the next session command gets a one-time notice.

## Alternatives considered

- Refuse undo on any journal failure: one unreadable path blocks undo.
- Read an unreadable path as absent: undo could overwrite unseen work.

## Consequences

A partly unknown command needs `--force`; nothing is lost. A dead supervisor still means exit 125: the status is unknown.
