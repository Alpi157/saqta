# Automatic protection

Saqta checks captured changes after an agent command. Nothing prints when there
is no valuable change. A change kept for manual undo prints one line with its
command ID. An automatic restore prints a reason, up to three example paths, and
a suggested action on stderr. The foreground command exits with code 77 after
restoration, and otherwise keeps its own exit status. On a mixed hold, the advice follows the highest-priority rule.
Except for R1, which stops the command, the message says the command ran to the
end and that Saqta put back only the listed files.

| Rule | When it applies | Example |
| --- | --- | --- |
| R0 | Refuse operations on the Saqta store, Saqta config directory, and agent settings protected by the deny floor. | A script tries to replace `~/.config/saqta/config.toml`. |
| R1 | Stop the tree after it destroys more than 200 non-regenerable files, 1,000,000,000 bytes, or 20 files in irreplaceable folders. Count deletions of data Git cannot recover and overwrites or truncations of precious files or files outside the project. Exclude clean tracked versions. | A recursive delete starts removing a home directory. A large checkout that discards mostly dirty files also suggests `git stash -u`. |
| R2 | Restore a dirty tracked file if it is deleted or reverted to its index or HEAD version, Git has no copy of the prior content, and that content isn't the agent's own (see Whose change it is). | `git checkout -- .` discards unstaged work. Use `git stash -u` to set changes aside. |
| R3 | Restore deleted untracked, non-ignored user files when the command deletes more than two. Overwrites follow R7 unless another rule applies. | `git clean -fd` removes three local drafts. |
| R4 | Restore a discarded precious file unless its version is the agent's own (see Whose change it is). A copy kept by a stash remains available through Git. | An installer replaces `.env`, or `git clean -fdx` removes a local database. |
| R5 | Restore repository database files discarded by a process other than Git. | A script unlinks `.git/description`. |
| R6 | Restore discarded files in irreplaceable folders outside the project. | A script deletes a draft under `$HOME/Documents`. |
| R7 | Keep other valuable changes and print their undo ID. Versions that are the agent's own aren't counted. | A script updates an existing untracked project file. |

Formatters, `sed -i`, and other dirty-file rewrites that produce new content
remain edits. A move within the project also preserves the file. A clean
branch switch, pull, or merge can replace many files without tripping R1.
If R1 interrupts Git, Saqta moves surviving locks it observed that command
create into recovery storage. This lets the next Git command acquire its
own lock.

Git is the system's git, or the first acceptable `git` on your own PATH, for
example from Homebrew, asdf or mise (decision 0054). `saqta doctor` names it, or
says why Saqta trusts none. One inside the project, or one that the agent's
command picks, doesn't count.

The supervisor loads a repository's initial index when it first needs it.
Matching size and mtime prove a clean indexed version. During the command,
uncertain deletions are checked in batches against Git as they approach a
breaker threshold. At command end, Saqta compares relevant prior and current
blobs with the index, HEAD, and stash snapshots. It hashes raw bytes and
eligible CRLF-normalized text without invoking executable filters. An
unavailable comparison can leave manual undo as the recovery path.

Plain `git stash` preserves tracked changes. `git stash -u` also preserves
untracked changes.

Regenerable paths include `node_modules`, `target`, `dist`, `build`, `.venv`,
`venv`, `__pycache__`, `.cache`, `.pytest_cache` below the project root (or
below the home folder outside the project), directories marked by a valid
`CACHEDIR.TAG`, `$XDG_CACHE_HOME`, and paths under the resolved system `/tmp`
directory. Tool state under the home folder is regenerable too, matched by
whole path components from the home folder down:

| Path under `~` | Why |
| --- | --- |
| `.npm` | npm's cache, debug logs (`_logs`), `_npx` and update-notifier stamp |
| `.pnpm-store`, `.local/share/pnpm/store` | pnpm's content-addressable store |
| `.yarn/berry/cache` | Yarn Berry's global cache |
| `.cargo/registry`, `.cargo/git` | crates and git checkouts Cargo downloads |
| `.rustup/toolchains`, `downloads`, `tmp`, `update-hashes` | toolchains rustup reinstalls |
| `.local/share/uv/python` | Pythons uv installs on demand |
| `.bun/install/cache` | Bun's package cache |
| `go/pkg/mod` | Go's module cache |
| `.gradle/caches`, `.gradle/wrapper/dists`, `.gradle/daemon`, `.m2/repository` | Gradle and Maven downloads and daemon logs |
| `.node-gyp` | Node headers node-gyp downloads |

Dogfooding found `~/.npm/_logs` and the npm notifier stamp printing "kept N
edited files" after most npm commands. Folders of installed tools stay the
person's, even with a `node_modules` inside: `.cargo/bin`, `.local/bin`,
PNPM_HOME (`.local/share/pnpm` outside `store`), uv tools, `.npm-global`,
`.bun/bin` and `go/bin`. So do `~/.npmrc`, `.cargo/config.toml`, dotfiles
such as `.bashrc` and `.gitconfig`, `.ssh` and `.config/<app>`. `~/.claude`,
`~/.codex` and Saqta's own store and config are never regenerable. See
[0038](decisions/0038-tool-state-is-regenerable.md).

Saqta keeps regenerable pre-images for manual undo and collects them in the
first GC pass. These paths are exempt from R1 through R7 and the kept notice.
When `/tmp` is on tmpfs, capture skips it like any other tmpfs, so it holds no
pre-images. Under a disk-backed `/tmp`, copies of files that an earlier agent
command created there expire early, after a later command touches the temp
root, so a pytest-style rotation keeps about two runs. `saqta show` and undo
list them as `expired early (temp rotation)`. Files moved into `/tmp`, files a
person's own command made, and files whose creation Saqta never saw keep the
one-day pass. See [0040](decisions/0040-temp-rotation.md).
`/var/tmp` and `$TMPDIR` follow the ordinary path rules. Irreplaceable home folders include
Documents, Desktop, Downloads, Pictures,
Music, Videos, Dropbox, OneDrive, and Google Drive. On WSL they also include
Documents, Desktop, Downloads, and Pictures under `/mnt/c/Users/<user>`. Other
home configuration files can be reported by R7.

The deny floor covers `SAQTA_HOME`, the Saqta config directory, and
`.codex/config.toml`, `.codex/hooks.json` and `.claude/settings*.json` directly
under the user's home or a project recorded by `saqta init`. It also protects
the settings directories and refuses moves that would move an installation
out of its registered location. A build that copies the project into a cache
can write its own copies of the settings.

A path through `/proc` means what it means to the command: `/proc/self`,
`/proc/thread-self`, `/dev/fd/N`, `/dev/stdout` and a process's `root`, `cwd`
and `fd/N` links reach the file the kernel reaches. Those calls are kept and
checked against the deny floor like any path. A thread's write to its own
`/proc/self/task/<tid>/comm` lands in procfs and records nothing, and so does
a link to a pipe, socket, terminal or unnamed file. In another mount or PID
namespace Saqta can't follow these links: the call is `not protected`, and it
is refused if any reading Saqta can compute falls under the deny floor. See
[0036](decisions/0036-proc-links-and-the-deny-floor.md).

`saqta show` and the GAPS column in `saqta log` report `not protected` when
existing data could have been lost without a retained copy. Failed path
lookups keep the requested path in the journal. When observation establishes
that a required component stayed
missing through the call, the journal records a failed outcome and skips
the attempt in the gap count. A watched folder that is deleted or moved away
keeps that proof; only the missing name appearing, an inotify overflow or an
unmount defeats it. So two processes removing one tree leave no gaps: each
file is kept by whichever removes it, and the other's attempt is proven
failed. A create (mkdir, mknod, symlink) whose folder is missing can't lose
data and is journaled only once proven failed. Without that proof it isn't
journaled, so undo may leave behind a folder or link it made. See
[0037](decisions/0037-missing-path-proof.md). An uncertain outcome stays
visible. An empty
directory can be restored from its recorded mode and timestamps. A symlink
can be restored from a quarantined link with the original target bytes.

Use `saqta exec --session ID -c 'command'` to associate commands with one
session. The Codex Bash hook supplies the tool payload's session ID. Without a
session ID each command has its own scope. A background job can outlive the
wrapper. A rule that fires after the wrapper returns is reported by the next
`saqta exec` in the same session after the job has been restored.

## Whose change it is

R2, R3, R4, the R1 restore set at assessment and the R7 notice skip versions
that are the agent's own. The live R1 breaker doesn't ask. An agent command is
one of the same session that a person didn't type: Claude Code Bash and file
calls, Codex Bash with `--session`, and Codex patches. A version is the
agent's when either test passes.

- Version chain. Walking back from the discarded version through the
  session's finished agent commands, each step finds the command that left
  that version and continues from the one it started with. In-place edits,
  creations and moves are followed. A Codex patch's `Move to` counts as a
  move from its `Update File` path, paired the way Codex's parser pairs them:
  only before the update's first chunk. A move Saqta can't pair still counts
  as a file the patch created, so file lineage accepts it as the agent's. The chain must end at an absent file or
  at content Git has. A gap record, an open file call, a missing kept copy or a
  loop fails it.
- File lineage, for untracked files only. An agent command created the file
  at a path that didn't exist before, and no person command changed it since.
  A background job that creates a log after its command's foreground ended
  counts through its create call, when the file was born within a second of
  it.

Tracked files use the version chain only. Untracked files pass with either. A
command that discards both kinds holds, restores and lists only the person's
files. `saqta show ID --json` lists each agent change under `agent_changes`,
with the test and the commands it read.

Limits: reads Saqta can't see, and copies, count as the agent's. A person's
editor edit to an agent-created untracked file still passes file lineage. A
same-size edit in the same clock tick looks unchanged. A whole-file rewrite
over the person's version, including a Claude Write, counts as derived from
it, so it holds. A new Claude Code session is a new scope. See
[0035](decisions/0035-agent-owned-versions.md).

## Your own commands in Claude Code

A command a person types with `!` in Claude Code fires no hook, so it has no
agent marker. Saqta captures and journals it as `! <command>` and keeps R0, so
it can't change protected settings. R1 through R7 never stop, restore or hold
it, and its new files don't count as agent-created for R4. Use `saqta undo ID`
from your own terminal to reverse it. See [Claude Code](claude-code.md).
Edits by Claude's file tools (Edit, Write, MultiEdit, NotebookEdit) are
journaled for undo, and R1 through R7 don't apply to them.

## Configuration

User defaults live in `~/.config/saqta/config.toml`. A `.saqta.toml` at the
project root can override thresholds and add or remove precious patterns.

```toml
max_files = 200
max_bytes = 1000000000
max_irreplaceable = 20
max_untracked = 2
precious = ["*.vault", "secrets/*.json"]
precious_exclude = [".env.example"]
```

Thresholds are exceeded only when the count is strictly greater. The byte
threshold counts the retained sizes of distinct inodes. Precious patterns
support `*` and `?`. A pattern containing a slash matches the relative path.
Other patterns match the filename. Defaults are `.env*`, `*.pem`, `*.key`,
`id_*`, `*.sqlite*`, `*.db`, and `*.kdbx`. Project patterns are evaluated
after user patterns, and exclusions after additions in each file.

Use `SAQTA_RULES=off` in a caller-controlled environment to run capture and
manual undo without R1 through R7. The M4 property harness uses this mode. R0
still applies.

## Holds and release

Use `saqta status` to list open holds and `saqta log` or `saqta show ID` to
inspect them. The held versions are in `$SAQTA_HOME/holds/ID/`. A later
`saqta undo ID` reverses the original command's remaining effects.

When Saqta's own step fails, the command keeps its exit status: 77 only when
Saqta stopped the command (R1) or began restoring files after it, never 125
once the command started (decision 0050).

- If the automatic restore fails before its first step begins, no file
  changed and there is no hold. The message names the files Saqta couldn't put
  back and says the person can restore them with `saqta undo ID` in their own
  terminal. `saqta show ID` gives the reason, and `saqta status` lists it until
  the command is undone.
- If it fails once a step began, the command exits 77 and the restore is
  pending. The failed step may have done part of its work, so the messages say
  the restore may have put back some files. Dismiss and release refuse and
  name `saqta undo ID --resume` and `saqta undo ID --resume --force`.
- After a background job, the session's next command prints a one-time notice
  naming the exit. A foreground agent already got the message, so it gets no
  notice. `saqta status` lists a pending restore as unfinished, with its exit.
- A change whose state Saqta can't read after the command is not held. The
  kept notice counts it and `saqta show ID` gives the reason.

Before it starts, `saqta undo ID --resume` of a pending automatic restore
compares the paths of each effect it has not reached yet with the state the
command left there. It compares only paths that no later effect of the
command touches, at, above or below them. If one differs, it refuses, lists
the paths and names `saqta undo ID --resume --force`.

Any resume, automatic or manual, also checks the rest of the plan for the
effect it stopped in (decision 0052). Each checkpoint records what that plan
expects at every path it names in the project: the state when the plan was
made, or after the last step that changed the path. A file must be the same
file with the same mode, size and modification time, so a save in place
counts as a change; a folder only has to be the same folder. If a person
changed one of those paths since, for example saved over a file, edited it in
place, removed it, or made a new entry where a version goes back, the resume
refuses before changing anything, lists the paths, keeps both versions and
names `saqta undo ID --resume --force`. A restore that is still running
checks the same before each step that takes an entry from the project, and
stops there the same way, before that step.

With `--force`, when the step a restore stopped at provably never ran, the
resume plans the rest of the effect again from the disk as it is now, as a
fresh `saqta undo ID --force` would. A newer version goes to the recovery folder,
logged in `recovery.log`, and the original comes back. For a rename, a copy
of the newer version also goes to the old name. Names the effect already put
back stay as they are. If what a rename or exchange moved is gone, nothing
can go back to the old name: it is left as it is, the output says so, and
the summary doesn't count the effect as reversed. A pending automatic restore
prints nothing, so `saqta undo ID --resume` prints those notes when it
finishes. When the step may have run, for example after a crash, the resume
replays it instead of planning again. A step that puts a version back where
something new is now moves the new entry to the recovery folder first, and
without `--force` refuses the same way.

A path a later effect touches, such as one the command changed more than
once, is not compared before the resume reaches that effect, and a newer
version there causes no refusal then. It moves along with its folder when a
step moves that folder, and stays in the project. Or a step replaces it: then
it is moved to `$SAQTA_HOME/holds/ID/restore/`, and the end message names
that folder. `--resume --force` skips the comparison of effects not reached
yet and moves every newer version a step would replace to that folder.
The resume of a manual undo doesn't compare the effects it hasn't reached
before it starts: it moves newer versions there to its recovery folder in
`$SAQTA_HOME/q/main/` when a step would replace them. It refuses up front only
over the effect it stopped in.

A person can run `saqta release ID` from their own terminal to apply the held
versions. That means a separate terminal, not one inside an agent session: in
Claude Code, a `!` command runs inside the session and release refuses it. The
hold message names that place, because the agent passes it on. Release refuses when a restored path changed again and retains both
versions. It prints a new command ID that can be undone. Rerun the same release
command to resume an interrupted release.

Release checks the caller's ancestors in `/proc`. A Saqta supervisor anywhere
in the chain blocks release, including after a background job detaches. Saqta
also refuses if it cannot verify the chain or if `SAQTA_SUPERVISED` is set.
An unrelated seccomp filter does not affect release.

In a devcontainer, set `release_without_terminal = true` in the protected user
config to allow non-terminal stdin. The supervisor ancestry and environment
marker checks still apply.

A person can also run `saqta dismiss ID` to close an open hold and leave every
file exactly as it is now. Use it after dealing with the file yourself, or when
release refuses because a restored path changed again. Dismiss changes no
files, starts no journal entry, and can't be undone or reversed: the hold stays
closed. It has the same person checks as release, so an agent can't close a
hold the person hasn't seen. It refuses while an automatic restore or a release
is unfinished.

A hold decides how long gc keeps its command. An open hold, or a release in
progress, keeps its command and held versions. A released hold keeps them
while the release command is still in the store, because undoing a release
needs the hold. A dismissed hold ages out with its command under the normal
retention rules, so an old one goes at the next gc. gc removes the held
versions in `$SAQTA_HOME/holds/ID/` together with the command.

An unfinished automatic restore or release keeps the commands it can still
read; gc collects the others and says what it kept. `saqta status` lists each
unfinished restore with the command that finishes it, any damaged record that
gc and log skipped and kept, and the last real collection (decision 0051).

For a false hold, report the command, the rule message, and a redacted
`saqta show ID --json`. Include the relevant pattern or threshold and whether
the discarded bytes were available in Git. The store can contain secrets and
other private data. Share a redacted journal and a decoy reproduction.
