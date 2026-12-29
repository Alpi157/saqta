# What counts as newer work

## Context

Plain undo took newer work away. It trusted folders another undo had looked at. It never compared what had moved with a folder. After a kill it took everything until Saqta's next look.

## Decision

- When a command ends, Saqta follows each touched thing and each emptied name through the command's renames (`src/finals.rs`). `post.log` gets the state there too.
- `undo-folders.log` in the store says which new folder stands for which old one, by identity, when an undo or a hold made it again or left it standing (0069).
- What an undo saw of a folder (0015) counts only for the recorded folder or one that stands for it.
- A folder the command made, no longer exactly as left, may hold only the command's names, at any depth.
- A release puts whole folders in place. All below them is compared with the release's recorded states, or by time without any (`src/restore/below.rs`). A folder's time alone is nothing newer.
- Without a recorded state, a change over 20 ms after the end is newer. A command that never ended ends with its last effect.
- Undo refuses first and names each path. Git objects have their own rules (0075).
- Other commands' failed calls, and what their holds took back, count for nothing.
- What a command made in a folder that its hold took away is gone: undo skips it. If things moved across that folder's border, undo makes it again meanwhile.

## Alternatives considered

- Follow folders by name: later renames break it.
- List every folder a command touched: files added to a renamed folder stay anyway.

## Consequences

A folder that an older Saqta made again has no line, so plain undo of its maker refuses. So does undo of a killed command that went on writing.
