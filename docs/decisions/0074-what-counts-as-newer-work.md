# What counts as newer work

## Context

Plain undo took newer work away. It trusted a folder that another undo had looked at. It never compared what a command had renamed with a folder. After a kill it took everything until Saqta's next look for the command's.

## Decision

- When a command ends, Saqta follows each touched thing and each emptied name through the command's renames (`src/finals.rs`). `post.log` gets the state at the last name too.
- `undo-folders.log` in the store says which new folder stands for which old one, by identity: an undo or a hold made it again, or a hold left it standing (0069). gc drops lines no command needs.
- What an undo saw of a folder (0015) counts only for the recorded folder or one that stands for it.
- A folder the command made, no longer exactly as left, may hold only the command's names, at any depth.
- Without a recorded state, a change more than 20 ms after the end is newer. A command that never ended ends with its last effect.
- Undo refuses first and names each path. `--force` works as before. At a last name, git setting an object file's time is nothing newer.
- Other commands' failed calls count for nothing. What their holds took back decides nothing.

## Alternatives considered

- Follow folders by name: later renames break it.
- List every folder a command touched: files added to a renamed folder stay in the project anyway.
- Read the log again at the end: slow.

## Consequences

A folder that an older Saqta made again has no line, so plain undo of its maker refuses. So does undo of a killed command that went on writing. Losing a line only causes a refusal.
