# A hold puts back the held file, not only the held name

## Context

A hold restores the paths a rule named, and the changes that overlap them by name (decision 0023). Command 1 linked a person's file `d1/f1` to `d4/f1`. Command 2 truncated it through `d4/f1`, deleted `d1/f1`, and was held. The hold re-linked `d1/f1`, but the file stayed truncated.

## Decision

- When a command is held, every change it made to a held file, through any of its names, is held with it. "Same file" is the identity (inode and incarnation) that the held path had before the command. Folders keep the existing rule.
- The content goes back in place, the way undo's alias repair does, so both names stay one file.
- A recorded name is a name of the held file only while it holds that file (inode and incarnation). A name the command didn't change that now holds another file, or nothing, is left alone, isn't listed, and never stops the hold. Release follows the same rule.
- When a hold takes back the creation of a folder that wasn't there before the command, it takes back all that the command did below it, and the deletion of a file that has its last name there. Otherwise a person's file that moved in would go away too.
- Release brings back the agent's result for the whole file. Dismiss keeps what the hold left.
- The hold's message and `saqta show` name every path the hold put back beyond the rule's names. The plan keeps them in an optional `also` field.

## Alternatives considered

- Restoring `d1/f1` as its own copy leaves the other name truncated and gives the file a new identity.
- Relaxing the check on held paths would hide the gap.

## Consequences

A hold can change a path the rule didn't name, but only to put back a file the rule protects, and it says so. Changes to other files stay as the command left them.
