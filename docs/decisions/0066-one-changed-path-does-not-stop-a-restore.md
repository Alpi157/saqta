# One changed path does not stop a restore

## Context

An automatic restore gave up when one path changed after the command (0050). With a dev server's log, `rm -rf data` cost 201 files. Plain undo refused, and `--force` left the log's name empty (0047).

## Decision

- A kept hard link with no name left outside the store can only have been changed by a program that has the file open. So it is what would stand at the name without the command. The automatic restore and plain undo put it back as it is now, told by its inode, not size or time.
- 0047 stays for a kept file with another name, and when the command took away a rollback journal with content that stood there before it: that could take back later commits. A journal that the command made doesn't count.
- The automatic restore leaves out a path that changed after the command, whose kept version changed through another name, or whose state is unknown, and what is tied to it: its database's files (0065), its file's other names (0048), paths tied by the command's renames, and everything below a folder that can't be restored. The rest goes back, and the message names what was left.
- If a path changes under the plan, the restore plans again without it, at most three times, then ends as "could not put back" (0050).
- Release accepts a file that went back by its own link and changed since, once no program has it open.

## Alternatives considered

- Copy every deleted file: too costly.
- Let plain undo skip changed paths: a partial undo looks complete.

## Consequences

Plain undo still refuses over a changed path. Other failures: 0050, 0067, 0068.
