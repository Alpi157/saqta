# A path that changes during a restore is left out

## Context

A hold checks every path, then puts the files back one by one (0066). A server that writes a temporary file and renames it makes that file again and again. In about 1 of 100 runs the file was gone at the check and there again when its turn came. The restore then stopped partway (0050): some files were back, the rest waited for `saqta undo N --resume`. Also, a path that one plan left out was still checked by the next, so a file that comes and goes used up all three plans.

## Decision

- When the restore finds a path changed before it did anything for that path's effect, the hold takes the effect out of its plan, with what is tied to it (0066), and goes on, three times at most. The message names the path as changed after the command.
- It stops partway, as before, when something tied to the path already went back, when the path lies in a folder that the hold itself made (release would remove that folder), when a copy for the effect was begun, or when nothing would be left.
- A path that a plan leaves out stays out of the next plan's checks.

## Alternatives considered

- Let the restore engine skip the step itself: it doesn't know what is tied to a path.
- Finish with `--force` automatically: that moves the person's newer file away.

## Consequences

The kept version stays in the store. `saqta undo N --force` brings it back and keeps the newer file. Release never touches a path that was left out. A file that appears inside a folder the hold made still stops the restore partway.
