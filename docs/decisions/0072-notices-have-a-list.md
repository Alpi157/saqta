# A list of the notices still to give

## Context

A background job's restore is told by the session's next command. To find one, each command read three files of every earlier command: 34 ms after 3,000 commands, 5 ms in a new session.

## Decision

Each session has a folder in `$SAQTA_HOME/notices/`, named like its list in 0042. An empty file there is one notice still to give: `failed-N` or `held-N`.

- Whoever makes a notice adds its file first, so a crash between the two loses no notice.
- The next command looks only at these files. The command's own folder still says whether there is a notice and who gave it, so it is given once.
- The file goes when the notice is given, or can't come any more: the command was undone or collected.
- A folder without `.complete` is new, or the session is from before the lists. The next command reads the session's commands once and adds what it finds. For a command that still runs it adds `running-N`, because an older Saqta's supervisor adds nothing.
- When a file can't be added, `.complete` goes, and the next command reads all again.
- gc removes a folder unchanged for 30 days. A session still in use gets it again.

## Alternatives considered

- One file with ids: removing an id needs a lock, and a supervisor must not wait for one.
- One look at the whole store, as in 0042: a session pays only for its own commands this way.

## Consequences

A command opens as many files after 300 commands as in a new session. If an older Saqta runs in the store after this one, `saqta status` lists its holds, but their notices can be missed.
