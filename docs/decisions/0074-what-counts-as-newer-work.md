# What counts as newer work

## Context

Plain undo took newer work away. It trusted folders another undo had looked at, never compared what had moved with a folder, and after a kill took too much.

## Decision

- When a command ends, Saqta follows each touched thing and emptied name through its renames (`src/finals.rs`). `post.log` gets the state there too.
- `undo-folders.log` says which new folder stands for which old one when an undo or a hold made it again or left it standing (0069).
- What an undo saw of a folder (0015) counts only for the recorded folder or one that stands for it.
- A release copies folders. Each copy stands for the folder that was read, not for a name, unless it holds something newer than an earlier command (`src/restore/copies.rs`).
- A folder the command made, no longer exactly as left, may hold only the command's names, at any depth.
- All below a folder that a release put in place is compared with its recorded states, or by time without any (`src/restore/below.rs`). A folder's time alone is nothing newer.
- Without a recorded state, a change over 20 ms after the end is newer. A command that never ended ends with its last effect.
- A folder that undo needs and won't bring back itself counts too when it is gone. An undo that has begun makes it.
- Undo refuses first and names each path. Git objects have their own rules (0075).
- Other commands' failed calls and held changes count for nothing.
- Undo skips what a command made in a folder that its hold took away. If things moved across that folder's border, undo makes it again meanwhile.

## Alternatives considered

- Follow folders by name: later renames break it.
- List every touched folder: files added to a renamed one stay anyway.

## Consequences

Plain undo refuses for a folder that an older Saqta made again or copied (no line), and for a killed command that went on writing. Known limit: an older file or an empty folder that a person put into a folder that the command only moved isn't seen after a hold or a release. It stays in the folder and moves back with it.
