# Undo leaves git objects

## Context

Undo removed the git objects that its command had added. Something newer can need them: the person's commit, branch or tag. Undo then broke the repository and exited with 0. Undo also refused with nobody else at work. Git sets the time of an object that it needs again, through any hard link, so kept copies and objects looked changed.

## Decision

- Undo leaves the objects that its command added, their two-digit folders, and a new folder of packs. It doesn't compare them, also with `--force`, and says how many.
- A repository that the command made goes away as a whole. Newer things in it refuse, except what the undo of a later command left there.
- Objects that the command removed come back, unless one is there again.
- The time of an object says nothing.
- A file that the command made and deleted needs no kept copy: undo skips its effects. A link can be another name of an older file, so its kept versions count unless its inode is a new file's.
- A file from before that became an object is copied back to its name.
- All this comes from the record alone (`src/restore/objects.rs`), so a resume decides the same.
- Everything else in `.git` is undone. Bare repositories are treated as other folders.

## Alternatives considered

- Ask git what is reachable: slow, and wrong a moment later.
- Refuse when an object is needed: most undos after a commit would refuse.

## Consequences

After undo of `git add` the content stays in `.git/objects` until git clears it, normally after two weeks. It is in no commit, so it is not pushed. A secret that was added is still on the disk.
