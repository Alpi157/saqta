# Saqta

[![CI](https://github.com/Alpi157/saqta/actions/workflows/ci.yml/badge.svg)](https://github.com/Alpi157/saqta/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Alpi157/saqta?include_prereleases)](https://github.com/Alpi157/saqta/releases)

**Your agent ran `rm -rf`. Saqta kept a copy.**

Undo any shell command your AI coding agent runs, on Linux and WSL2.

Claude Code can rewind the edits Claude makes with its file tools, but
[a file that only a shell command changed isn't tracked](https://code.claude.com/docs/en/checkpointing).
After `rm -rf`, `git checkout -- .` or `git clean -fd`, your old files are gone
unless git has them.

People have lost real work this way. In one report, an agent pointed `HOME` at
a temporary folder, the setting was gone by its next command, and
`rm -rf "$HOME"`
[deleted the user's Documents, Downloads and Pictures](https://github.com/anthropics/claude-code/issues/75859).
Another `rm -rf "$HOME"`
[deleted 57,235 files](https://github.com/anthropics/claude-code/issues/93099),
and a `git checkout -- .`
[threw away a day of uncommitted work](https://github.com/anthropics/claude-code/issues/16098).

Saqta keeps the old version of each file an agent's command changes or
deletes, so you can undo any command. When a command destroys something git
can't bring back, like your `.env` or your uncommitted edits, Saqta puts it
back right away and tells the agent why.

Saqta means "keep, preserve" in Kazakh.

> [!NOTE]
> Saqta is in alpha. It is tested hard, but it is new. Keep your usual backups
> and push your work.

## What it looks like

Here's the `rm -rf "$HOME"` from the first report, run under Saqta in a test
home folder. Once the command has deleted more than 20 files from Documents,
Saqta stops it, puts those files back, and tells Claude which limit it passed:

```text
[saqta 2] Stopped this command: it discarded more than 20 files in personal folders. Restored 21 files:
  /home/you/Documents/journal/2026-11-01.md, /home/you/Documents/journal/2026-11-03.md, /home/you/Documents/journal/2026-11-05.md (+18 more)
  Review the command and narrow the paths it changes.
  The command stopped partway. Saqta put back only these files; anything else it changed stays changed until the user runs saqta undo 2.
  If the user really wants them discarded, they can run saqta release 2 in a separate terminal, not inside this agent session.
```

In this run that was everything: every file in the home folder is back, byte
for byte. The command exits with code 77, so Claude knows something went wrong,
and the message tells it to ask you. When you've looked, close the hold in your
own terminal:

```console
$ saqta dismiss 2
dismissed hold on command 2: your files stay as they are
```

Most commands never get that far. Saqta keeps the old versions quietly and
prints one line with the command's ID:

```text
[saqta 3] kept the old versions of 2 files (undo: saqta undo 3)
```

If you don't like what the command did, undo it:

```console
$ saqta undo 3
undoing command 3
restored deleted files: 2
recreated directories: 1
elapsed: 0.003 s
example path: /home/you/projects/app/notes
example path: /home/you/projects/app/notes/ideas.md
example path: /home/you/projects/app/notes/todo.md
```

## Install

You need:

- Linux on x86_64 with glibc 2.35 or newer (Ubuntu 22.04 or newer) and kernel
  5.6 or newer. Kernel 6.6 or newer is faster. On Windows, use WSL2 with
  Ubuntu 22.04 or newer.
- git, and Claude Code installed in the same system as your projects. On
  Windows, that means inside WSL.
- Projects on the same filesystem as your home folder. In WSL, keep them under
  `~`, not under `/mnt/c`.

```sh
curl -fsSL https://github.com/Alpi157/saqta/releases/download/v0.1.0-alpha.3/install.sh | sh
```

The script installs `~/.local/bin/saqta` without sudo, checks the download
against its checksum, and runs `saqta doctor` to check your machine. If it
says `~/.local/bin` isn't on your PATH, open a new terminal. To build from
source instead, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Protect a project

```sh
cd ~/my-project
saqta init
```

Restart Claude Code in that folder, and ask Claude to run `saqta doctor`. It
should say `this command runs under the shell prefix and a supervisor`.

Saqta protects only the projects you set up this way. `saqta init` adds
Saqta's settings to `.claude/settings.local.json` and keeps that file out of
git. `saqta uninstall` takes them out again. The
[quick start](docs/quick-start.md) walks you through a safe first try.

## When Saqta steps in

Most commands just run. Saqta steps in only when a command destroys something
you would almost certainly want back:

| What the command did | What Saqta does |
| --- | --- |
| Deleted more than 200 files or 1 GB that git can't bring back, or more than 20 files in personal folders like Documents | Stops the command and puts back what git can't |
| Threw away uncommitted edits that git doesn't have | Puts them back |
| Deleted more than two untracked files that git doesn't ignore | Puts them back |
| Deleted or replaced a precious file: `.env*`, `*.pem`, `*.key`, `id_*`, `*.db`, `*.sqlite*`, `*.kdbx` | Puts it back |
| Deleted or replaced files inside `.git` without using git | Puts them back |
| Deleted or replaced files in your Documents, Desktop, Downloads, Pictures or similar folders | Puts them back |
| Anything else | Keeps the old versions for `saqta undo` and prints the ID |

When Saqta puts files back, the command exits with code 77. Outside
`.git` and personal folders, the agent's own work from the same session isn't
held: Saqta doesn't stop an agent from cleaning up what it made itself. Commands
you type yourself with `!` in Claude Code are kept for undo but never held.

`saqta dismiss` and `saqta release` work only from your own terminal, so an
agent can't approve its own command. The limits and file patterns are
configurable: see [the rules](docs/reference/rules.md).

## What Saqta is not

- **Not a sandbox.** Commands run with your permissions. Saqta doesn't stop
  network access, reading your files or using your secrets. It keeps versions
  of files and puts them back.
- **Built for a careless agent, not a hostile one.** A program that sets out
  to get around Saqta can.
- **It can't undo what leaves your machine:** a `git push`, a deploy, an API
  call, a change to a remote database.
- **It doesn't keep everything.** Saqta doesn't record memory-backed
  filesystems such as `/dev/shm`, or changes made by processes outside the
  command, such as the Docker daemon. An in-place change to a file larger than
  256 MiB isn't copied. The line after the command says so, and
  `saqta show ID` lists it as "not protected".
- **It isn't a backup.** Kept versions last 7 days, and the oldest go first
  once the store passes 5 GB. Copies of files that tools rebuild, such as
  `node_modules` and build output that git doesn't track, go after a day.
- **sudo doesn't work inside protected commands.** Run commands that need sudo
  yourself.

More in [Safety and limits](docs/explanation/safety-and-limits.md).

## How it works

After `saqta init`, Claude Code starts each shell command through Saqta.
Saqta runs the command under a small supervisor that uses Linux's seccomp to
pause each system call that could destroy data: deleting a file, renaming over
one, truncating it or opening it for writing. Before the call goes on, Saqta
keeps the old version, as a hard link when it can and a copy when it must,
and writes a line in the command's journal. Claude's own file edits are
recorded too, through Claude Code's hooks.

After the command, a few rules compare what was lost with what git still has.
`saqta undo` plays a command's journal backwards and refuses rather than
overwrite newer work. More in [How Saqta works](docs/explanation/how-it-works.md).

## Status

Alpha, version 0.1.0-alpha.3. Saqta has been tested with Claude Code on WSL2,
in scripted sessions of real work and of deliberate accidents. Codex works
through its project hooks ([guide](docs/guides/use-with-codex.md)). Support for
more agents, such as Hermes, is planned.

Every pull request runs about 660 tests on a real kernel. Among them is a
model-based harness that plays random sequences of file changes, commands and
undos, and checks that no version is ever lost. Each night it plays thousands
more, from a fresh seed.

## Documentation

| Page | What's in it |
| --- | --- |
| [Quick start](docs/quick-start.md) | Install, protect a project, and see Saqta work, step by step |
| [Guides](docs/guides/) | Undo a command, handle a hold, set up and remove projects, troubleshoot |
| [Reference](docs/reference/) | Every command, the rules, configuration, where files live |
| [How Saqta works](docs/explanation/how-it-works.md) | The supervisor, the journal and undo |
| [Safety and limits](docs/explanation/safety-and-limits.md) | What Saqta protects you from, and what it doesn't |
| [FAQ](docs/explanation/faq.md) | Saqta compared with git, Claude Code's checkpoints and sandboxes |

## Contributing

Bug reports and ideas are welcome in
[issues](https://github.com/Alpi157/saqta/issues). To build, test or change
Saqta, start with [CONTRIBUTING.md](CONTRIBUTING.md). Design decisions are
recorded in [docs/decisions](docs/decisions/).

## License

Apache-2.0. See [LICENSE](LICENSE).
