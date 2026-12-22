# --force undo keeps a kept copy that changed

## Context

A kept copy of a deleted or replaced file is a hard link to it. Another name of the file can change it later: a person editing through a second link, or an undo repairing the file in place (decision 0022). The holds property found the second case. A command deleted a file whose other name an earlier command had truncated; undoing the earlier command wrote the original bytes back into the shared file. Undo of the later command then refused with "pre-image changed", even with `--force`, so it could never be undone.

## Decision

- Plain undo still refuses when a kept copy no longer matches its recorded state. A kept file with no other name left goes back as it is (decision 0066). It changes nothing on disk first. Its message names the path, says both versions are kept, and says what `--force` will do.
- `--force` copies the changed kept file into the undo's recovery folder, logged in recovery.log like a displaced version, and leaves that path as it is. It says so, and the summary does not count it as restored. The rest of the command is undone.
- The undo records these effects in its recovery state, so a resumed undo skips the same ones.

## Alternatives considered

- Restoring the changed copy anyway would put back bytes the command never saw.
- Moving the kept file out of the store would break other commands that hold the same file.

## Consequences

A command whose kept copy changed can be undone. The changed bytes are safe in the recovery folder even after the store's copy is collected.
