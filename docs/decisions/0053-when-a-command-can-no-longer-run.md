# When a command can no longer run

## Context

A command whose supervisor died has no `end`. gc kept it forever. A reused pid made it look alive and blocked its undo.

## Decision

- Saqta records the boot id, the PID namespace, and the start times of the supervisor, the child and each process that records an effect.
- A process is gone if its stat is missing, it is a zombie, or its start time differs. Any other read error means it may run. Clocks never decide.
- Without `end`, a command is over in another boot, or once every recorded process is gone. Older records go by pid alone.
- From another PID namespace, undo refuses while /proc shows that namespace alive. gc and rotation wait for the next boot.
- gc keeps an open Codex patch until the next boot: Codex may still apply it.
- No `end` is made up; the status stays "incomplete". Rotation takes the last effect's time.
- A finished command whose supervisor still watches its background job counts as running, as before.

## Alternatives considered

- Expire by age: WSL's clock can jump by hours after sleep.
- Write an `end`: it would claim an exit status nobody saw.

## Consequences

- An incomplete command's post-states are read from disk when Saqta first finds it over. A person's edits between the crash and that moment count as the command's: undo moves them aside, kept, and doesn't refuse.
- A surviving process that recorded no effect isn't noticed.
- Another PID namespace whose PID 1 is hidden looks gone to undo.
- `wsl --terminate` keeps the boot id while other distributions run, so gc can wait until the VM restarts.
