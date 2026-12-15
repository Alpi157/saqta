# A hold puts back the held file, not only the held name

## Context

A hold restores the paths a rule named, and the changes that overlap them by name (decision 0023). The holds property found a gap. Command 1 linked `d1/f1`, a person's edited file, to `d4/f1`. Command 2 truncated the file through `d4/f1` and deleted `d1/f1`, and was held. The hold re-linked `d1/f1`, but the file was still truncated: the truncate went through a name the rule never named.

## Decision

- When a command is held, every change it made to a held file, through any of its names, is held with it. "Same file" is the identity the held path had before the command (inode and incarnation), from the first state the command recorded there, following the command's own renames. Folders keep the existing rule.
- The content goes back in place, the way undo's alias repair does, so both names stay one file.
- Release brings back the agent's result for the whole file. Dismiss keeps what the hold left.
- The hold's message and `saqta show` name every path the hold put back beyond the rule's names. The plan keeps them in an optional `also` field, which older plans read as empty.

## Alternatives considered

- Restoring `d1/f1` as its own copy leaves the other name truncated and gives the file a new identity for later undos.
- Relaxing the check that held paths get their content back would hide the gap.

## Consequences

A hold can change a path the rule didn't name, but only to put back a file the rule protects, and it says so. Changes to other files stay as the command left them.
