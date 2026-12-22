# Git decides what is rebuilt in folders like dist

## Context

A folder name such as `build` or `dist` made everything in it rebuildable. So R2 and R4 let an agent discard a person's edit in a committed `build/ci/pipeline.yml`, and its copy went after a day. The branch file `.git/refs/heads/build/x` escaped R5. This refines 0038.

## Decision

- A file that git tracked before the command changed git's index is an ordinary file, whatever its folder is called. A new name the command gave it doesn't change that (0064).
- Only a repository that contains the outermost named folder counts. Names below `.git` never count.
- R1's live count still leaves named folders out, so a committed `dist` can be deleted and rebuilt.
- Capture records the answer as `ordinary` in the effect's note, only when true. Cleanup follows it. File tools, patches and a person's own commands record it too.
- One `git ls-files`, limited to the nine names, answers for a whole repository. A command that already loaded the index asks nothing.

## Alternatives considered

- Count the names only when git ignores the folder. A new project without a `.gitignore` would have `rm -rf node_modules` stopped by R1.
- Ask git at cleanup. By then the index has changed.

## Consequences

- Untracked files in these folders stay rebuildable, and the name decides when git can't answer.
- Folders that count only because of a `CACHEDIR.TAG`, the temp folder and tool caches stay rebuildable, even where git tracks files. That is a limit.
- Older records and `SAQTA_RULES=off` commands are cleaned up by name.
- An agent that overwrites a person's edited build output now sees the kept notice.
