# Commands

`saqta --help` and `saqta COMMAND --help` print the same options.
`saqta --version` prints the version.

Run `undo`, `gc`, `release` and `dismiss` in your own terminal: Saqta refuses
them inside an agent's command. `init` and `uninstall` belong there too.

`log`, `show`, `status`, `doctor` and `stats` work in both places, so an agent
can look up what a command did. There, `log`, `show` and `status` only read the
store. They list the command they run in as `running`. A command whose record
was cut short shows as far as it goes, and Saqta settles the record the next
time you look at it in your own terminal.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success. |
| 77 | Saqta stopped an agent's command, or put files back after it. See [the rules](rules.md). |
| 125 | Saqta refused or failed: for example, undo found newer work, or init found no git repository. |
| other | A supervised command exits with its own status. `saqta doctor` exits with 1 when a check fails. |

## saqta doctor

```
saqta doctor [--json]
```

Checks whether this machine and the current project can be protected, and
prints one line per check. Run it in the project folder. Inside Claude Code it
also checks that the command itself runs under Saqta. Every line is explained
in [Troubleshooting](../guides/troubleshooting.md). `--json` prints the checks
as JSON.

## saqta exec

```
saqta exec [--session ID] [--shell PATH] -c STRING
saqta exec [--session ID] PROGRAM [ARGS...]
```

Runs a command under Saqta. Claude Code and Codex use it through their setup,
so you rarely need it yourself. Use it to protect a script or another tool.

| Option | Meaning |
| --- | --- |
| `-c STRING` | Run STRING with the shell. |
| `--shell PATH` | The shell for `-c`. Default: `/bin/sh`. |
| `--session ID` | Group commands into one agent session. Within a session, the agent can change again what an earlier command of the session made, without a hold. |
| `PROGRAM ARGS` | Run a program directly, found through PATH. |

## saqta log

```
saqta log [-n N] [--json]
```

Lists recent commands, newest first: 20 unless `-n` says otherwise. `--json`
gives raw times in nanoseconds. Columns:

| Column | Meaning |
| --- | --- |
| `ID` | The command's ID. |
| `STARTED`, `DURATION` | Local start time and how long it ran. |
| `EXIT` | The command's exit status. |
| `STATUS` | `finished`, `running`, `held`, `undone`, `dismissed`, `pending` (a Claude file edit waiting for approval), `incomplete` (the record ends early) or `damaged` (the record can't be read). A line below a command names an entry whose kept version is gone or is another file. |
| `DEL`, `MOD`, `NEW` | Paths deleted, modified (renames included) and created. |
| `BLOCK` | Changes Saqta refused. |
| `GAPS` | Changes Saqta couldn't keep a version of. |
| `COMMAND` | What ran. Claude's file edits show as the tool and path, such as `Edit src/app.ts`, and your own `!` commands start with `!`. |

## saqta show

```
saqta show [--json] ID
```

Lists everything a command did, in order, with how each old version was kept.
The first line sums it up, and `ran under` names the Saqta version. A held
command also names its rule and your options, what else the hold undid to put
the files back, and any folder whose permissions it could not set back.

The `KEPT` column says how Saqta kept each old version: `hard link`, `copy`,
`size` (the command only made the file longer, so its old length is enough),
`copied (cross-mount)` (inside Codex's sandbox), or `-` when there was nothing
to keep. `NOTE` gives the reason for anything `not protected`, and says
`expired (collected by gc)` once cleanup removed a version.

A `warning:` line names an entry whose kept version is gone from the store, or
is not the file that the command removed. Nothing is put back from that entry.
`saqta undo ID` refuses and names it, and `saqta undo ID --force` undoes the
rest.

`--json` adds detail, such as which changes counted as the agent's own.

## saqta undo

```
saqta undo [--dry-run] [--force] [--resume] [--verbose] ID
```

Puts back what command ID changed, created or deleted. It checks every path
first and refuses, changing nothing, if any changed since the command. Whatever
undo removes or replaces goes to an undo folder in the store, listed in its
`recovery.log`. See [Undo a command](../guides/undo-a-command.md).

It also refuses when git has deleted objects that an old branch, stash, tag or
index needs. `--force` leaves these files of git as they are and undoes the
rest.

| Option | Meaning |
| --- | --- |
| `--dry-run` | Show the conflicts and what undo would do. Change nothing. |
| `--force` | Undo despite newer versions. Each newer version is moved to the undo folder first. |
| `--resume` | Finish an undo, or an automatic restore, that stopped partway. |
| `--verbose` | List every change, not up to ten examples. |

Undoing a held command also closes its hold.

Undo refuses a command that is still running, one already undone, and a Claude
file edit still waiting for approval.

## saqta release

```
saqta release ID
```

Applies the versions Saqta held back from command ID, as a new command that you
can undo. It prints that command's ID. Refuses when a file it would replace
changed again since, keeping both versions. Rerun it to finish a release that
stopped partway.

## saqta dismiss

```
saqta dismiss ID
```

Closes the hold on command ID and leaves every file as it is now. It changes no
files, so there is nothing to undo.

Release and dismiss refuse when the hold is already closed, for example because
you undid the command, and while an undo of the command is unfinished.

Release and dismiss check that a person runs them, in a terminal and outside
any agent's command. See [When Saqta holds a command](../guides/when-saqta-holds-a-command.md).

## saqta status

```
saqta status
```

Shows each protected project's setup, open holds, unfinished restores, the
store's size, when cleanup last ran, and recent commands.

## saqta stats

```
saqta stats [--json]
```

Prints counts for alpha feedback: how many commands, holds by rule and outcome,
undos, gaps, store size. It has no paths, file names or command text, so you
can paste it into an issue or a form.

## saqta gc

```
saqta gc [--dry-run] [--older-than DURATION] [--max-size SIZE] [--json]
```

Cleans up kept versions. In order, it removes:

1. copies of files that tools rebuild, after one day,
2. commands older than `--older-than` (default `7d`),
3. the oldest commands, until the store is under `--max-size` (default `5GB`).

It always keeps the newest three commands, commands that may still be running,
open holds and unfinished undos. Durations take `s`, `m`, `h`, `d` and `w`;
sizes take `KB`, `MB` and `GB`, or `KiB`, `MiB` and `GiB`. `--dry-run` lists
what it would remove, and `--json` prints the plan and byte totals.

You rarely need it: Saqta starts cleanup by itself at most once a day, after
agent commands and when you use `log`, `show`, `status` or `undo`.

## saqta init

```
saqta init [--claude | --codex] [PROJECT]
```

Sets up protection for the project that contains PROJECT, or the current
folder: Claude Code by default, or Codex with `--codex`. Running it again
repairs an out-of-date Claude Code setup. See
[Set up a project](../guides/set-up-a-project.md).

## saqta uninstall

```
saqta uninstall [--claude | --codex] [PROJECT]
saqta uninstall --all
```

Removes Saqta from the project: both setups, or only the one you name.
`--all` does it for every project Saqta set up. Kept versions stay in the
store until they expire.
