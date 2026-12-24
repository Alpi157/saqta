# The undo log holds only what changed

## Context

An undo writes down each step before it takes it (0017). Every line of `state.log` was the whole state. The state names every file handled so far, so undoing 4,000 rewritten files took minutes.

## Decision

- A line holds what changed since the line before. The collections note their own changes, and one function names every field, so none can be forgotten. A debug build replays each line and compares.
- `state.json` holds a whole state. Saqta writes it again only when the log is larger than it, and at least 64 KB.
- Lines are numbered, and `state.json` says which number it contains. Loading skips older lines, so a kill between the new whole state and the emptied log replays nothing twice.
- A line starts with `+`, which alpha.3 refuses. It takes any JSON object for a whole state, and would say an undo is done when it isn't.
- A log of whole states, as alpha.3 wrote it, still loads. Such a line must have the fields that alpha.3 always wrote.
- Any other complete line refuses the resume and changes nothing: damaged, missing, repeated, or of an unknown form. An unfinished last line is kept aside, as before.
- gc reads both forms (0051).

## Alternatives considered

- Write the whole state less often: a kill would lose steps.
- A SQLite file: one append is enough, and the log stays readable by hand.

## Consequences

A line costs what its step changed. An undo that this version leaves partway can't be finished by alpha.3 while its log has lines. This replaces the frames and the 128-line and 250 ms limits of 0017; the order of plan, step and record stays.
