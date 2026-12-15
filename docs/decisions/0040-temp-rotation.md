# Expire temp copies of agent-created files early

## Context

pytest's basetemp keeps three runs under the temp root and deletes the oldest
on every run. Saqta kept every deleted file, 1.2 GB in one dogfood day.
Decision 0027 keeps temp pre-images because an agent can move a project file
into the temp root and delete it later.

## Decision

A kept copy under the temp root may expire early only when an earlier finished
agent command, not a person's command, journaled a create at the same path,
its post-state is the same file (device, inode, birth time) and the file was
born while that command ran. Capture marks a command that creates or keeps
anything under the temp root, and marks the store. The collector of decision
0039 then expires such copies in every marked command except the newest. It
skips running, held and undone commands and waits for unfinished restores. It syncs the names to `expired-early.json` and `expired.json`
before unlinking. `saqta show` and undo report each one as
`expired early (temp rotation)`, an expired record, not a gap.

Everything else under the temp root keeps the one-day pass: files moved or
linked in, files a person's command created, and files whose creation Saqta
never saw.

## Alternatives considered

Keeping no copy loses undo of the latest run. A time limit lets back-to-back
runs pile up. Tracking moves into the temp root misses files a person made by
hand.

## Consequences

Undoing an older pytest run can't restore its deletions. With 30,000 files
per run (debug build), copies stayed at 123 to 246 MB after 20 runs, against
2.1 GB on main. A run took 6.0 s, as on main, against 3.4 s without Saqta. Journals still grow about 36 MB
per run until the age limit.
