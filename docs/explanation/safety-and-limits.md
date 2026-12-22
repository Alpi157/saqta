# Safety and limits

This page says plainly what Saqta protects you from and what it doesn't.

## What Saqta is for

Saqta is built for a careless agent: one that runs a command that does more
than it meant to. An `rm -rf` with the wrong path, a `git checkout -- .` that
throws away your edits, an environment variable that didn't carry over from an
earlier command. It also covers your own `!` commands in Claude Code.

For these, Saqta keeps every version for 7 days, puts back the worst damage on
its own, and tells the agent why.

## What Saqta is not

**Not a sandbox.** Commands run as you, with your permissions, on your real
files. Saqta doesn't stop network access, reading your files or using your
secrets, and it doesn't isolate anything. It makes file changes undoable. If
you need isolation, use a sandbox for that.

**Not a defense against a hostile program.** A program that sets out to get
around Saqta can, for example by getting a process outside the command's tree
to do the work. Saqta assumes the agent's commands aren't trying to evade it.

**Not a backup.** Kept versions last 7 days, and the oldest go first once the
store passes 5 GB. Keep your usual backups, and push your work.

## What Saqta can't undo

- **Effects that leave your machine:** a `git push`, a deploy, an API call, a
  message sent, a change to a remote database.
- **Changes made by processes outside the command:** the Docker daemon
  deleting files in a volume, a system service, your editor, another terminal.
  Saqta sees only the command and the processes it starts.
- **Memory-backed filesystems** such as `/dev/shm`, or `/tmp` when it is one.
  Saqta doesn't record them.
- **In-place changes to files larger than 256 MiB.** Saqta doesn't copy them.
  `saqta show ID` lists them as `not protected`, with the reason, and
  `saqta log` counts them under `GAPS`. Deletes and replacements have no size
  limit, because they use hard links.
- **Changes to permissions, ownership or timestamps alone.**
- **Files with several names (hard links) changed in place.** Undo may bring
  them back as separate files.
- **Projects on another filesystem than the store,** such as the Windows drive
  under `/mnt/c` in WSL. `saqta init` refuses them, because undo across
  filesystems isn't safe yet.

## What Saqta doesn't promise

- **Power loss.** A crash of Saqta or the command is handled: the journal is
  written before each change, and an interrupted undo resumes. Saqta doesn't
  promise to keep every version through a sudden power loss.
- **Every machine.** Saqta runs on Linux and WSL2 on x86_64, with kernel 5.6 or
  newer. It doesn't run on macOS or on Windows itself.
- **Finished software.** Saqta is in alpha.

## What doesn't work under Saqta

Supervised commands can't gain privileges. sudo, and programs that need
special permissions such as ping on some systems, fail inside them. Run them
yourself, in your own terminal.

## When Saqta can't protect a command

Saqta fails open: if it can't supervise a command, it prints
`[saqta] not protected: REASON` and runs the command anyway, so your work
isn't blocked and you know what wasn't covered. `SAQTA_STRICT=1` makes it
refuse such commands instead. A version Saqta couldn't keep is never silent:
`saqta show` and `saqta log` report it, and when it's one you may miss, the line
after the command says so too.

## How Saqta protects itself

An agent that could edit Saqta's settings could turn it off, so:

- Saqta refuses every supervised command that changes its store, its settings
  or your agent settings ([R0](../reference/rules.md#r0-saqtas-own-files)).
  Git may update the settings a team commits, such as `.claude/settings.json`,
  because Saqta's setup isn't in them. That file can still turn Saqta off, as
  the next section says, and an agent can use git to change it.
- Deny rules and a hook stop Claude's file tools from editing the same files.
- A project's `.saqta.toml` can only make the rules stricter, because an agent
  or a repository you clone can write it
  ([configuration](../reference/configuration.md#what-a-projects-file-can-do)).
- `saqta release` and `saqta dismiss` work only for a person in a terminal,
  outside any agent's command, so an agent can't approve its own command.
- `undo`, `gc` and `release` refuse to run inside an agent's command. `log`,
  `show` and `status` work there, but only read.
- `saqta init` keeps Claude Code's hooks on in the project, whatever the shared
  file or your own `~/.claude/settings.json` says. Without hooks, Saqta takes
  Claude's commands for yours, and never holds them.

## What can still turn Saqta off

- **`env` in Claude Code's settings.** `SAQTA_OFF=1` there turns Saqta off, and
  `SAQTA_RULES=off` turns the rules off. That holds for the project's two
  settings files and your own. Saqta doesn't block it, and `saqta doctor` shows
  it. Setting them inside a command changes nothing for the agent's other
  commands.
- **Settings that win over the project's own file.** `claude --settings` and
  managed settings can set `disableAllHooks`. Claude's commands then count as
  yours: kept for undo, but never held. `saqta doctor` doesn't see this.

## Privacy

Everything Saqta keeps stays on your machine, in a folder only you can read.
Saqta sends nothing anywhere. The store holds copies of your files, secrets
included, and like the rest of your files, your agent's commands can read it.
`saqta stats` prints counts only, without paths, names or command text, so
you can share it.

## Background

[Decision 0002](../decisions/0002-fail-open.md) explains failing open, and
[0050](../decisions/0050-saqtas-own-failures-after-a-command.md) what happens
when Saqta's own step fails after a command.
