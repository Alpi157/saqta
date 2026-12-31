# Rules

Saqta keeps the old version of everything an agent's command changes. A few
rules decide whether it also puts files back right away.

## At a glance

| Rule | When | What Saqta does |
| --- | --- | --- |
| R0, Saqta's own files | A command changes Saqta's store or settings, or your agent settings. | Refuses the change. The call fails with "Operation not permitted". |
| R1, too much at once | A command deletes more than 200 files or 1 GB that git can't bring back, or more than 20 files in personal folders. | Stops the command, puts back what git can't bring back, and holds. |
| R2, uncommitted edits | A command deletes or reverts a tracked file whose edits git doesn't have. | Puts the file back and holds. |
| R3, untracked files | A command deletes more than two untracked files that git doesn't ignore. | Puts them back and holds. |
| R4, precious files | A command deletes or replaces a precious file, such as `.env`. | Puts it back and holds. |
| R5, git's database | Something other than git deletes or replaces files inside `.git`. | Puts them back and holds. |
| R6, personal folders | A command deletes or replaces files in Documents, Desktop and similar folders. | Puts them back and holds. |
| R7, everything else | A command changes anything else worth keeping. | Keeps the old versions and prints one line with the command's ID. |

Holding means Saqta waits for your decision; see
[When Saqta holds a command](../guides/when-saqta-holds-a-command.md). The
command then exits with code 77; otherwise it keeps its own exit status. Only R1
stops a command. With R2 to R6, it runs to the end, and Saqta puts back only the
files the rule names. A command that changed nothing worth keeping prints
nothing.

## R0: Saqta's own files

Saqta refuses any change by a supervised command to:

- its store (`~/.local/share/saqta`, or `SAQTA_HOME`) and its settings folder
  (`~/.config/saqta`),
- the agent settings that set Saqta up: `.claude/settings*.json`,
  `.codex/config.toml` and `.codex/hooks.json`, in your home folder and in
  each project Saqta set up,
- a move that would take one of those out of its place.

R0 applies to every supervised command, your own `!` commands included.
Claude's file tools are stopped from editing the same files by Saqta's hook and
deny rules.

Git is the one exception, because teams commit `.claude/settings.json`. The git
that Saqta trusts (see [R5](#r5-gits-database)) can update these files in a
project, as a pull, a merge or a checkout does:

- `.claude/settings*.json`, but never `settings.local.json`, which holds
  Saqta's setup,
- `.codex/config.toml` and `.codex/hooks.json`, in a project you didn't set up
  for Codex.

Git must track the file at that moment, or put it where nothing was. Your own
untracked `.claude/settings.json` and the settings in your home folder stay
protected. A script that git starts, such as a hook, isn't git. Git can make a
missing `.claude` or `.codex` folder and remove an empty one, but not move it.
The other rules still apply: if git discards your uncommitted edit, R2 puts it
back.

`git clean -fdx` leaves `.claude/settings.local.json` behind, warns "Operation
not permitted" and exits with 1. That's on purpose: without it, Saqta is off.

## R1: too much at once

While the command runs, Saqta counts what it destroys that git can't bring
back: deleted files, and overwritten or truncated precious files and files
outside the project. It counts each file's bytes once, however many names it
has. Saqta stops the command as soon as one count goes past its limit:

- 200 files (`max_files`),
- 1,000,000,000 bytes (`max_bytes`),
- 20 files in personal folders (`max_irreplaceable`).

Saqta then puts back what git can't bring back. The message names the limit the
command passed. Anything else the command changed stays changed, and files that
git still has stay deleted: `saqta undo ID` puts back everything, or
`git restore` those files.

Clean tracked files don't count, because git has them, so a branch switch, a
pull or a merge can replace many files. When R1 stops git itself, Saqta moves
aside the lock files that command made, so your next git command can run.

## R2: uncommitted edits

A tracked file has edits that git doesn't have, in its index, HEAD or a stash.
A command deletes it or reverts it, as `git checkout -- .`,
`git reset --hard` or `git restore` do. Saqta puts the file back.

Rewrites that produce new content, by a formatter or `sed -i`, are edits, not
discards, and are only kept for undo. `git stash` keeps a copy, so stashing
never trips R2.

## R3: untracked files

A command deletes more than two untracked files that git doesn't ignore
(`max_untracked`), as `git clean -fd` can. Saqta puts them back. An overwritten
untracked file is kept for undo unless another rule applies.

## R4: precious files

A command deletes or replaces a file that is usually secret or one of a kind.
By default these match `.env*`, `*.pem`, `*.key`, `id_*`, `*.sqlite*`, `*.db`
and `*.kdbx`. You can add patterns, and exclude files in your own settings; see
[configuration](configuration.md). A copy that `git stash` keeps counts as
safe.

A pattern that matches a database also covers the files SQLite keeps beside
it. See [SQLite databases](#sqlite-databases).

## R5: git's database

A process other than git deletes or replaces files inside `.git`, whatever a
branch is called: `.git/refs/heads/build/x` counts too. If you used git and
still see this, run `saqta doctor` in the project: it shows which git Saqta
trusts. That is the system's git, or the first acceptable `git` on your own
PATH, such as Homebrew's, never one inside the project or one that the agent's
command picks.

## R6: personal folders

A command deletes or replaces files in these folders in your home folder:
Documents, Desktop, Downloads, Pictures, Music, Videos, Dropbox, OneDrive (and
`OneDrive - NAME`), Google Drive and GoogleDrive. In WSL, also Documents,
Desktop, Downloads and Pictures under `/mnt/c/Users/NAME`. Files
inside the project are covered by the other rules instead.

## R7: everything else

Any other change worth keeping is kept for undo and announced in one line:

```text
[saqta 3] kept the old versions of 2 files (undo: saqta undo 3)
```

If Saqta couldn't keep a version you may miss, the line says so:

```text
[saqta 2] kept the old versions of 2 files, but not of 1 (see saqta show 2; undo: saqta undo 2)
```

## SQLite databases

A SQLite database is more than one file. Beside `dev.db` there can be
`dev.db-wal`, with rows that are not in `dev.db` yet, `dev.db-journal`, which
SQLite needs to finish or take back a half-done change, and `dev.db-shm`, an
index that running programs share. Saqta treats them as one database, under
every rule.

- **One pattern.** A `precious` or `precious_exclude` pattern that matches
  `dev.db` also covers the three files beside it.
- **All or nothing.** When a rule puts back one file of a database, Saqta
  returns all of them to their state before the command. Changed files get
  their old content, deleted files come back, and files that the command made
  and left there are taken away. The message lists them. They are kept with the
  agent's other versions, so `saqta release` brings the agent's whole database
  back.
- **When that can't be done.** If Saqta has no kept version of one of the
  files, or can't tell what the command did to it, it puts back nothing of that
  database. The message after the command says so, and `saqta show ID` says
  why.
- **What is no loss.** A changed or deleted `-shm` alone gives no hold and no
  notice: SQLite rebuilds it. Deleting an empty `-wal` or `-journal` is no loss
  either. Deleting one with content is.
- **A database in use.** Saqta never writes into, cuts, replaces or removes a
  file that another program has open. Writing old content under a running
  program would damage the database. Right before it puts anything back, Saqta
  looks whether a program has such a file open.
  - The command deleted files of the database, or replaced them with new
    ones, by a rename or by deleting and making them again. Saqta links the
    old files back to their names. That writes into no file, and the program
    goes on with the same file, so the rows that it wrote in the meantime are
    there. The command's new files are taken away and kept for
    `saqta release`.
  - The command wrote into the database in place, or a program already has
    the command's new files open. Saqta changes nothing of that database. The
    command keeps its exit status, and the line after it says so:

    ```text
    [saqta 12] kept the old version of 1 file (undo: saqta undo 12)
      Not put back: dev.db. Another program has this database open. Once it is closed, the user can run saqta undo 12 to bring the old version back.
    ```

  Other files of the same command are still held as usual. A server that the
  agent started in an earlier command counts as another program.
  `saqta release` waits until the program has closed a database that went
  back this way and changed since.

Saqta takes a file for a database when it is named `*.db` or `*.sqlite*`,
starts like a SQLite file, or has one of the three files beside it.

What Saqta can't see:

- Saqta looks at the open files of the processes it may inspect, as a rule
  your own. For the others it reads the file locks. A program of another user
  that is idle in WAL mode holds a lock and is seen. One that is idle in
  rollback mode holds none and is not.
- A program outside Saqta's view of the system, such as a Windows program on a
  file under `/mnt/c` or a program in another container.
- A program that opens the database after Saqta has looked.
- A file that a program only has mapped into memory, with no open file.
- On Btrfs and overlay filesystems, file locks may not be matched to the file.
- A database that is larger than the copy limit, or whose `-wal` is: Saqta has
  no kept version, so it puts back nothing of it.

A program that only reads the database for a moment, such as a backup tool,
also counts as having it open.

## Files that changed after the command

A program of yours can go on writing while the agent's command runs and while
Saqta puts files back: a dev server with a log or a cache in the project, for
example. One such file never stops the restore of the others.

- **A file that a program has open.** When a command deletes or replaces a
  file, Saqta keeps the file itself. A program that has it open goes on
  writing to that same file. Saqta puts it back as it is now, with everything
  the program wrote. `saqta undo ID` does the same.
- **A path with newer content.** If a program made a new file at a path after
  the command, Saqta leaves that path as it is and puts back everything else.
  It also leaves out what belongs to that path: the other files of the same
  database, the other names of the same file, paths that the command's own
  renames tie to it, and what was below a folder that is now something else.
  The same holds when a kept version changed through another name of the
  file, when Saqta can't tell what the command left at a path, when a kept
  version is gone from the store or is not the file that the command removed,
  and when the program that had a database open emptied it or cut it short.
  For the last two there is no old version to put back: `--force` undoes the
  rest and keeps every version.

The message names what was left out and why:

```text
[saqta 7] Stopped this command: it discarded more than 200 files that git can't bring back. Restored 200 files:
  data/f10, data/f100, data/f101 (+197 more)
  Review the command and narrow the paths it changes.
  The command stopped partway. Saqta put back only these files; anything else it changed stays changed until the user runs saqta undo 7. Not put back: data/server.log: changed after the command. The user can run saqta undo 7 --force: it puts the old versions back too and keeps every newer one. Details: saqta show 7.
  If the user really wants them discarded, they can run saqta release 7 in a separate terminal, not inside this agent session.
```

`saqta show ID` lists every path that was left out. `saqta undo ID --force`
puts the old versions back there too and moves each newer version to the
undo's folder first. Release, dismiss and undo work on such a hold as on any
other.

If paths keep changing while Saqta plans, it plans again without them, three
times at most. When nothing is left that it can put back, the message says
that it could not put the files back, and there is no hold. A path that
changes while the files go back is left out the same way, if Saqta has done
nothing for it yet and nothing that belongs to it is back already. Otherwise
the restore stops partway, and `saqta undo ID --resume` finishes it.

## Folders that a command makes again

A command can remove a folder and make it again, as
`rm -rf data && mkdir data && echo new > data/readme` does. The new folder
stays where it is, and Saqta puts the held files into it.

- **Everything else in the folder stays:** what the command wrote there, such
  as `data/readme`, and what another program wrote there. If the command wrote
  a new version of a held file, your version is at the name, and the command's
  is kept for `saqta release`.
- **The folder gets its old permissions back,** the ones it had when the
  command removed it. A folder that only you could open is never more open
  while your files are in it. If the folder belongs to another user, Saqta
  can't change its permissions. The files go back anyway, and `saqta show ID`
  names the folder.
- **`saqta undo ID`** gives the state from before the command.
  **`saqta release ID`** takes away what the hold put into the folder. The
  folder stays, with the permissions it had before the command.

The same goes for a folder that the command only removed and that another
program made again before Saqta put the files back.

Sometimes something else stands where the folder was: another folder that the
command moved there, or a file. Then Saqta has to undo that too, and the
message says what. This is `rm -rf src && mv src.new src`:

```text
[saqta 3] Restored 5 untracked user files that this command discarded:
  src/n1.md, src/n2.md, src/n3.md (+2 more)
  Move the files aside or ask the user before discarding them.
  The command ran to the end. Saqta then put back these files. To do that, it also undid the command's changes to: src, src.new. The command's other changes stay.
  If the user really wants them discarded, they can run saqta release 3 in a separate terminal, not inside this agent session.
```

The message names up to three such paths. `saqta show ID` lists all of them.

## Links and copies of a held file

A file can have several names, made with `ln` or `cp -l`. A hold puts the old
content back under all of them. The message then ends with `Also put back, as
other names of the same files: ...`.

A hold also takes away files that the command made in the place of yours. One of
them can be a copy of another file that the command then deleted or changed.
Saqta puts that file back too: `Also put back, because the restore took their
copies away: ...`. It compares the content byte by byte, so it doesn't find a
copy that `tar` or `sed` changed on the way. Files that tools rebuild and git's
own files stay as the command left them.

## Files that a command moves

If a command moves a file, or a folder above it, the rules and cleanup still go
by the name the file had when the command started. So
`mv .env build/ && rm -rf build` is held like `rm .env`, and
`mv node_modules old && rm -rf old` passes like `rm -rf node_modules`.

- **The file still exists:** it was only moved. New content that the command
  wrote at its new name is an edit.
- **It's gone, and the command made a new file at its first name:** that's an
  overwrite. `mv f f.old && echo new > f && rm f.old` gives the kept notice.
- **It's gone otherwise:** the command deleted it. An older file that was only
  moved to its first name doesn't change that, so with your edits in `dist`,
  `mv dist old && mv dist.new dist && rm -rf old` is held.

## Whose change it is

R2, R3, R4 and R7 skip versions that are the agent's own, so an agent can rework
and clean up what it made in the same session without a hold. A version is the
agent's when either test passes:

- **It came from the agent.** Following the file back through the session's
  agent commands leads to a file that didn't exist, or to content git has.
- **The agent made the file.** For untracked files only: an agent command
  created it where nothing was, and no command of yours changed it since.

Agent commands are Claude Code's Bash and file tool calls, Codex's Bash
commands and patches, and `saqta exec --session ID`. A new Claude Code
session starts over. A whole-file rewrite over your version counts as based on
yours, so discarding it still holds. R5, R6 and R1's live stop don't ask whose
change it is. `saqta show ID --json` shows which changes counted as the
agent's, and why.

## Changes the rules never hold

- **Your own `!` commands in Claude Code.** R0 applies; they're kept for undo
  but never stopped, put back or held.
- **Claude's file edits** (Edit, Write, MultiEdit, NotebookEdit). They're kept
  for undo; Claude Code's own checkpoints cover them too.
- **Files that tools rebuild.** They're kept for undo, cleaned up after a day,
  and never held or announced:
  - in the project, or in your home folder outside it: `node_modules`,
    `target`, `dist`, `build`, `.venv`, `venv`, `__pycache__`, `.cache` and
    `.pytest_cache`, and folders marked with a `CACHEDIR.TAG`,
  - `$XDG_CACHE_HOME` and the system `/tmp`,
  - tool caches in your home folder: `.npm`, `.pnpm-store`,
    `.local/share/pnpm/store`, `.yarn/berry/cache`, `.cargo/registry`,
    `.cargo/git`, the toolchains and downloads in `.rustup`,
    `.local/share/uv/python`, `.bun/install/cache`, `go/pkg/mod`,
    `.gradle/caches`, `.gradle/wrapper/dists`, `.gradle/daemon`,
    `.m2/repository` and `.node-gyp`.

  The nine folder names count only for files that your project's git doesn't
  track; the rest counts whatever git tracks. A tracked file, such as
  `build/ci/pipeline.yml`, is like any other: R2 and R4 put your edit back, and
  its old version stays as long as others do. Only R1's count leaves it out, so
  an agent can delete and rebuild a `dist` you commit. A repository cloned into
  `build` or `.venv` goes with the folder. If git can't answer, the name decides.

  Never rebuildable: installed tools, such as `.cargo/bin` and `.local/bin`, your
  dotfiles, `.ssh`, `.config`, `~/.claude`, `~/.codex` and Saqta's own files.

## How Saqta knows what git has

Saqta asks the git it trusts (see R5). It compares hashes of the old content
with the index, HEAD and stash snapshots, with line endings normalized where git
would do that. It never runs a repository's filters. If a comparison isn't
possible, R2 and R3 don't put the file back, but `saqta undo` still can.

`SAQTA_RULES=off` in the environment turns off R1 to R7. Saqta still keeps
every version for undo, and R0 still applies.

## Background

[Decision 0023](../decisions/0023-rules-and-auto-restore.md) introduced the
rules, [0035](../decisions/0035-agent-owned-versions.md) the agent's own
versions, [0038](../decisions/0038-tool-state-is-regenerable.md) the tool caches,
[0054](../decisions/0054-which-git-saqta-trusts.md) which git Saqta trusts,
[0061](../decisions/0061-git-decides-in-named-folders.md) what git tracks in
folders that tools rebuild,
[0064](../decisions/0064-the-first-name-counts.md) files that a command moves
and [0065](../decisions/0065-a-database-is-one-set.md) SQLite databases.
