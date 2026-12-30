# What counts as newer work

## Context

Plain undo took newer work away: it trusted folders another undo had looked at, never compared what had moved with a folder, and took too much after a kill.

## Decision

- At the end of a command, Saqta follows each touched thing and emptied name through its renames (`src/finals.rs`) and records the state there.
- What an undo saw of a folder (0015) counts only for the recorded folder or one that stands for it (`undo-folders.log`, 0069).
- A folder that a release copied stands for the one that was read, unless it holds something newer.
- A changed folder that the command made may hold only the command's names, at any depth.
- All below a folder that a release put in place is compared.
- Without a recorded state, a change over 20 ms after the end is newer. A killed command ends with its last effect.
- Something the command made at a free name, and that is gone, is no conflict, also inside a folder it made. If the name or the thing is older, it is. In a release it is too.
- A missing folder that undo needs and won't bring back counts.
- Undo refuses first and names each path. Git: 0075.
- Other commands' failed calls and held changes don't count.
- Undo skips what a command made in a folder that its hold took away.

## Alternatives considered

- Follow folders by name: later renames break it.
- List every touched folder: files added to a renamed one stay anyway.

## Consequences

Plain undo refuses for a folder that an older Saqta made again or copied, for a killed command that went on writing, and for a new entry missing from an older folder that the command moved. Known limit: after a hold or release, an older file that a person put into a folder that the command only moved isn't seen. It moves back with it.
