# A hold puts the original of a copy back

## Context

`mkdir w; mv .env w/; rm -rf w; mkdir w; cp notes w/n; rm notes` was held for `.env`. The hold took the new `w` away, with the only copy of `notes` in it, and left `notes` deleted. The person's untracked file was gone from the project, and no message named it.

## Decision

- A hold takes the content of a file away when it reverses the creation of the file or a change to it. When a file from before had the same bytes and the command deleted, replaced or changed it, that file goes back too, with all its names (decision 0048). If several had these bytes, all go back. Another copy elsewhere changes nothing.
- This can make the hold take more away, so it goes on until nothing new turns up.
- An empty file doesn't count. Neither does one that tools rebuild, nor one inside `.git`: the rules leave both alone, and an old branch file would roll the branch back.
- The message names what went back for this reason, on its own.
- Kept versions are grouped by size, then by hash, then compared byte by byte (`src/hold/copies.rs`). So the time stays linear.

## Alternatives considered

- Leave the copy where it is: then its folder has to stay, and the held files can't go back.
- Follow the reads and writes of the command: Saqta doesn't see what a program writes.

## Consequences

Content that the command packed or changed on the way isn't found, with `tar` or `sed` for example. Plain undo still brings the original back. A file can also go back because a new file happens to have its bytes. The message says so, and a release gives the command's own result.
