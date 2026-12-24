# A folder made again stays where it is

## Context

After `rm -rf data && mkdir data && echo new > data/readme`, a hold reversed the `mkdir` too. It swapped the new folder for the old one (0023). The agent's `readme` was gone, although the message said that other changes stay, and plain undo refused. When another program had saved a file in the folder, nothing below it went back (0066).

## Decision

- A folder that the command removed and made again, and did nothing else to, stays where it is, with everything in it. So does one that another program made again. The hold puts its files into it.
- The plan lists such folders in an optional `folders` field. Their own effects are not part of the hold, and undo of the command leaves them too. A plan without the field works as before.
- The folder gets the permissions that it had when the command first removed it. While files move it also has its owner's bits; the exact bits go on last. Both steps can run again, so a resume needs no checkpoint.
- A release leaves the folder's permissions as they were before the command.
- Where a hold still reverses more than its files, the message and `saqta show` name it. This extends 0048.

## Alternatives considered

- Swapping the folder, as before: it takes away files that nobody asked about.
- Moving the agent's files into the old folder: it touches files of other programs, and each move can fail.

## Consequences

Plain undo after such a hold gives the exact earlier state. If the folder belongs to another user, its permissions stay, and `saqta show` says so. A folder that the command moved, or replaced with something else, is still swapped.
