# Rules

Saqta keeps the old version of everything an agent's command changes. After
the command, a few rules decide whether that's all it does or whether it also
puts files back right away. This page says exactly when each rule applies.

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
[When Saqta holds a command](../guides/when-saqta-holds-a-command.md). When a
rule puts files back, the command exits with code 77; otherwise it keeps its
own exit status. Only R1 stops a command. With R2 to R6, the command runs to
the end, and Saqta puts back only the files the rule names: the command's other
changes stay. A command that changed nothing worth keeping prints nothing.

## R0: Saqta's own files

Saqta refuses any change by a supervised command to:

- its store (`~/.local/share/saqta`, or `SAQTA_HOME`) and its settings folder
  (`~/.config/saqta`),
- the agent settings that set Saqta up: `.claude/settings*.json`,
  `.codex/config.toml` and `.codex/hooks.json`, in your home folder and in
  each project Saqta set up,
- a move that would take one of those out of its place.

R0 applies to every supervised command, your own `!` commands included, so an
agent can't switch Saqta off by editing them. Claude's file tools are stopped
from editing the same files by Saqta's hook and deny rules.

Git is the one exception, because teams commit `.claude/settings.json`. The git
that Saqta trusts (see [R5](#r5-gits-database)) can update these files in a
project, as a pull, a merge or a checkout does:

- `.claude/settings*.json`, but never `settings.local.json`, which holds
  Saqta's setup,
- `.codex/config.toml` and `.codex/hooks.json`, in a project you didn't set up
  for Codex.

Git must track the file at that moment, or put it where nothing was. Your own
untracked `.claude/settings.json` stays protected, and so do the settings in
your home folder. A script that git starts, such as a hook, isn't git. Git can
make a missing `.claude` or `.codex` folder and remove an empty one, but not
move it. The change is kept for undo and the other rules apply to it: if git
discards your uncommitted edit, R2 puts it back.

`git clean -fdx` leaves `.claude/settings.local.json` behind and exits with 1.
That's on purpose, because without that file Saqta is off:

```text
warning: failed to remove .claude/settings.local.json: Operation not permitted
```

## R1: too much at once

While the command runs, Saqta counts what it destroys that git can't bring
back: deleted files, and overwritten or truncated precious files and files
outside the project. It counts each file's bytes once, however many names it
has. Saqta stops the command as soon as one count goes past its limit:

- 200 files (`max_files`),
- 1,000,000,000 bytes (`max_bytes`),
- 20 files in personal folders (`max_irreplaceable`).

Saqta then puts back what git can't bring back. The message names the limit the
command passed. It also says that the command stopped partway and that anything
else it changed stays changed. Files that git still has stay deleted:
`saqta undo ID` puts back everything the command deleted, or `git restore` those
files.

Clean tracked files don't count, because git has them, so a branch switch, a
pull or a merge can replace many files without tripping R1. If most of what
R1 caught were uncommitted edits, the message suggests `git stash -u`. When R1
stops git itself, Saqta moves aside the lock files that command made, so your
next git command can run.

## R2: uncommitted edits

A tracked file has edits that git doesn't have, in its index, HEAD or a stash.
A command deletes it or reverts it, as `git checkout -- .`,
`git reset --hard` or `git restore` do. Saqta puts the file back.

Rewrites that produce new content, by a formatter or `sed -i`, are edits, not
discards, and are only kept for undo. `git stash` keeps a copy, so stashing
never trips R2. To set changes aside, use `git stash -u`.

## R3: untracked files

A command deletes more than two untracked files that git doesn't ignore
(`max_untracked`), as `git clean -fd` can. Saqta puts them back. Moving files
within the project keeps them, so it doesn't count. An overwritten untracked
file is kept for undo unless another rule applies.

## R4: precious files

A command deletes or replaces a file that is usually secret or one of a kind.
By default these match `.env*`, `*.pem`, `*.key`, `id_*`, `*.sqlite*`, `*.db`
and `*.kdbx`. You can add patterns, and exclude files in your own settings; see
[configuration](configuration.md). A copy that `git stash` keeps counts as
safe.

## R5: git's database

A process other than git deletes or replaces files inside `.git`, whatever a
branch is called: `.git/refs/heads/build/x` counts too. If you used git and
still see this, run `saqta doctor` in the project: it shows which git Saqta
trusts. That is the system's git, or the first acceptable `git` on your own
PATH, such as one from Homebrew, asdf or mise. A git inside the project, or
one the agent's command picks, doesn't count.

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

  A folder's name counts only for files that git doesn't track. A tracked
  file in `dist` or `build`, such as `build/ci/pipeline.yml`, is like any other
  file: R2 and R4 put your edit back, and its old version stays as long as
  others do. Only R1's count while the command runs leaves these files out, so
  an agent can delete and rebuild a `dist` you commit.

  Git has to be your project's own: a repository cloned into `build` or `.venv`
  goes with the folder. Folders that count only because of a `CACHEDIR.TAG`,
  `/tmp`, `$XDG_CACHE_HOME` and the tool caches count whatever git tracks. If
  git can't answer, the name decides.

  Installed tools, such as `.cargo/bin` and `.local/bin`, your dotfiles,
  `.ssh`, `.config`, `~/.claude`, `~/.codex` and Saqta's own files are never
  treated as rebuildable.

## How Saqta knows what git has

Saqta asks the git it trusts (see R5). It compares the old content with the
index, HEAD and stash snapshots, by hashing the raw bytes, and line-ending
normalized text where git would normalize it. It never runs a repository's
filters to do so. If a comparison isn't possible, R2 and R3 don't put the file
back, but the version is still kept for `saqta undo`.

`SAQTA_RULES=off` in the environment turns off R1 to R7. Saqta still keeps
every version for undo, and R0 still applies.

## Background

[Decision 0023](../decisions/0023-rules-and-auto-restore.md) introduced the
rules, [0035](../decisions/0035-agent-owned-versions.md) the agent's own
versions, [0038](../decisions/0038-tool-state-is-regenerable.md) the tool caches,
[0054](../decisions/0054-which-git-saqta-trusts.md) which git Saqta trusts and
[0061](../decisions/0061-git-decides-in-named-folders.md) what git tracks in
folders that tools rebuild.
