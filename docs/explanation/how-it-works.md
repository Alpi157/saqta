# How Saqta works

Saqta sits between an agent and the Linux kernel. Before a command can
destroy a file, Saqta keeps the old version and writes down what is about to
happen. Undo plays that record backwards.

```mermaid
flowchart LR
    agent["Claude Code"] -->|"Bash call"| prefix["Saqta's shell prefix"]
    prefix --> supervisor["Saqta supervisor"]
    supervisor -->|starts| command["the command"]
    command -->|"delete, rename, open for writing"| kernel["Linux kernel"]
    kernel -->|"pauses the call, asks"| supervisor
    supervisor -->|"keeps the old version, writes the journal"| store[("store")]
    supervisor -->|"lets the call go on"| kernel
    agent -.->|"hooks: which command is Claude's, file edits"| store
```

## Running a command

After `saqta init`, Claude Code starts each shell command through Saqta's
shell prefix. Saqta starts three processes: a wrapper that Claude Code waits
for, a supervisor, and the command itself. Before the command starts, Saqta
installs a seccomp filter on it, Linux's way to have chosen system calls
reported to another process. Every process the command starts inherits it.

The filter pauses each call that could destroy data or change what a path
means: deleting, renaming, linking, truncating, creating, opening a file for
writing, changing folders, and mounting. For each one, the kernel stops the
thread and asks the supervisor. The supervisor reads the call's arguments,
works out which file the kernel would act on, and before the call goes on:

- **a delete, or a rename over a file:** makes a hard link to the file in the
  store. Nothing is copied, and the old content stays on disk.
- **opening an existing file for writing:** copies it first, up to 256 MiB.
- **opening a file only to add to its end:** records its old size.
- **creating something new:** records it, so undo can remove it.

It writes each of these to the command's journal before it lets the call go
on, so the record never lags behind the disk. Calls that can't destroy
anything, such as reads and writes to a file that is already open, are never
paused. Two newer kernel interfaces that would hide file operations from the
filter, `openat2` and io_uring, are refused as unsupported, and programs fall
back to the ordinary calls.

Claude's own file edits don't run in a shell, so Claude Code's hooks report
them instead: Saqta copies the file before the edit and records the change
after it.

## After the command

When the command ends, the supervisor compares what it destroyed with what
git still has, using a git it trusts. The [rules](../reference/rules.md)
decide what happens next: usually Saqta just prints one line with the
command's ID. When the damage is something you'd almost certainly want back,
it puts the files back with the same engine undo uses, holds the command's
version for your decision, and the command exits with code 77. One rule, R1,
acts while the command runs: it stops a command that destroys too much.

## Undo

`saqta undo ID` plays the command's journal backwards. It plans every step
first and checks every path against the state the command left, at the name each
thing had when the command ended. A folder that the command made may hold only
what the command put there. If anything is newer than the command, undo refuses
before touching a file and names it. With `--force` it moves each newer version
aside first. What undo removes or replaces goes to an undo
folder in the store, never to nowhere. Each step is written to a recovery log
before it runs, so an interrupted undo can finish later with `--resume`.

Work of yours in a folder that the command only renamed goes back with the
folder. When Saqta was killed during a command, everything that changed after
the last thing Saqta recorded counts as newer
([0074](../decisions/0074-what-counts-as-newer-work.md)).

In a git repository, undo puts back branches, `HEAD`, the index, logs and
settings. It leaves the objects that the command added, as git does when you
drop a commit: a newer commit may need them
([0075](../decisions/0075-undo-leaves-git-objects.md)).

## When Saqta can't supervise

If Saqta can't supervise a command, for example because the command already
runs under another seccomp supervisor or the store can't be written, it says
so in one line, `[saqta] not protected: REASON`, and runs the command anyway.
Your agent keeps working, and you know which commands Saqta didn't cover.
`SAQTA_STRICT=1` makes Saqta refuse such commands instead. Saqta's own trouble
after a command never turns the command's success into failure; it reports it
instead.

## Speed

Most calls a command makes, reads and writes to open files, pass straight
through. Each paused call costs the time to keep its old version. Measured on a
Ryzen 9 9900X under WSL2, a rename over a file took about 25 µs more than
without Saqta, and about 89 µs when the command and the supervisor had to share
two hardware threads of one core. These are medians of three runs of 20,000
operations with the release build and kernel 6.6's synchronous wake-up.
Without that wake-up, on older kernels, paused calls take longer.
`scripts/overhead.sh` measures it on your machine.

The work for one file doesn't depend on how many other files the command
changed. So a command or an undo with four times the files takes about four
times as long. `scripts/size.py` measures that for many kinds of changes.

Two costs still grow, but each is paid once and not for every file. When Saqta
has to find out whose files a command changed, it reads the earlier commands of
the session. And an undo reads the list of files that earlier undos moved aside.

## How it's tested

- About 980 tests run on every pull request, on a real kernel, including
  tests that stop Saqta at chosen points to check it recovers.
- A model-based harness plays thousands of random sequences of file changes,
  commands, undos, holds and releases, and checks that no version is lost and
  undo returns exactly the earlier state. Another random test puts a person's
  work between the commands and checks that a plain undo never takes it away.
  A fresh random seed runs every night.
- Two TLA+ models check how Saqta follows Claude Code's hooks.

See [CONTRIBUTING.md](../../CONTRIBUTING.md) to run them.

## Design records

Each decision is written down in [docs/decisions](../decisions/README.md).
Start with these:

- [0001](../decisions/0001-process-model.md): the wrapper, supervisor and
  command processes
- [0002](../decisions/0002-fail-open.md): running unprotected rather than
  blocking, unless strict
- [0004](../decisions/0004-capture.md): keeping the old version before a call
  continues
- [0005](../decisions/0005-journal.md): the journal and its index
- [0006](../decisions/0006-undo-safety.md): checking every conflict before
  restoring
- [0023](../decisions/0023-rules-and-auto-restore.md): the rules and automatic
  restore
- [0028](../decisions/0028-claude-code-integration.md): Claude Code's shell
  prefix and hooks
