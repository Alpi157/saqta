# Undo leaves git objects

## Context

Undo removed git objects that newer commits, branches or tags needed. It also refused with nobody else at work: git sets the time of an object that it needs again.

Undo brought back refs and indexes whose objects `git prune` had deleted. `git gc` then failed.

## Decision

- Undo leaves the objects that its command added, their folders and a new folder of packs, also with `--force`, and says how many.
- A repository that the command made goes away whole. Newer things in it refuse.
- Objects that the command removed come back, unless one is there again. An object's time says nothing.
- A file that the command made and deleted is skipped.
- A file from before that became an object is copied back to its name.
- The record alone decides this (`src/restore/objects.rs`).
- Before undo brings back a ref, reflog, `packed-refs`, `HEAD` or index, it asks git once for the objects that only the old version names (`src/restore/needs.rs`). If one is missing and doesn't come back too, plain undo refuses: after `git stash pop`, a change may exist only in the project. `--force` leaves these files and undoes the rest.
- Without an answer from git, undo goes on.
- `state.json` keeps what was left out (`left_out`), for a resume.

## Alternatives considered

- Ask git what is reachable: slow, and soon wrong.
- Skip such files without `--force`: loses the stash silently.

## Consequences

An added secret stays in `.git/objects` until git clears it. An older Saqta that resumes such a `--force` undo ignores `left_out` and brings the files back.

Not checked: bare repositories, reftable, the shared part of a split index, the index of a partial clone, and what a found object needs.
