# An undo syncs in groups

## Context

An undo waited for the disk twice for each file: for its line in `recovery.log` and for its bytes. At 3 ms a wait, 1,000 files took 14 seconds.

## Decision

- The first line of `recovery.log` is synced before its file moves aside. Later lines are synced when the oldest one has waited 100 ms, and all before the command is marked undone.
- Staged prefixes are synced together, before the undo changes the project. Each gets its name only after that.
- Files written in place are synced before the command is marked undone, or the hold or release counts as done. Up to 8 are synced one by one. For more, each filesystem is synced once.
- A failed sync stops the undo before that mark. The system can forget bytes that it failed to write, so the undo first writes them again for the next sync.
- A resume can't know what a power cut took. It compares each file that the stopped run wrote in place with the kept bytes. A file with the undo's time but other bytes is copied to the recovery folder and written again. A file with another time is newer work and stays.

## Alternatives considered

- Sync each filesystem always: a small undo would wait for other programs.
- Skip the syncs: a finished undo could lose bytes.

## Consequences

A kill changes nothing: the system still has every write. A power cut can lose the names of the last 100 ms in `recovery.log`. The files are still in the recovery folder, so a resume never reuses their numbers. A resume reads again what the stopped run wrote. This amends the syncs of 0006 and 0009.
