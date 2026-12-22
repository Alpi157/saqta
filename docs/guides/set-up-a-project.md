# Set up a project

Saqta protects only the projects you set up. This page covers Claude Code. For
Codex, see [Use Saqta with Codex](use-with-codex.md).

Run these commands in your own terminal, not through the agent.

## Protect a project

Run `saqta init` anywhere inside the project's git repository, or pass its
path, as in `saqta init ~/shop`:

```console
$ cd ~/shop
$ saqta init
Wrote /home/you/.local/share/saqta/bin/claude-shell
Backed up /home/you/shop/.git/info/exclude.saqta-backup
Updated /home/you/shop/.claude/settings.local.json
Updated /home/you/shop/.git/info/exclude
Recorded project /home/you/shop
Restart Claude Code in this project, then ask Claude to run `saqta doctor`.
Saqta protects no other project until you run saqta init there.
```

What that did:

- Wrote a small script that Claude Code starts each shell command through.
- Added four things to `.claude/settings.local.json`: the setting that points
  Claude Code at that script, hooks that tell Saqta which commands are
  Claude's, the setting that keeps hooks on, and rules that stop Claude's file
  tools from editing Saqta's files and your agent settings. Your other settings
  stay.
- Kept that file out of git with `.git/info/exclude`, and backed up each file
  before changing it.
- Recorded the project, so `saqta uninstall --all` can find it later.

The details are in [Claude Code reference](../reference/claude-code.md).

Then restart Claude Code in the project and ask Claude to run `saqta doctor`.
Look for this line:

```text
ok: Claude Code shell: this command runs under the shell prefix and a supervisor
```

If you or your team turned Claude Code's hooks off, init prints one more line.
Saqta needs hooks, so in this project they all run again:

```text
/home/you/.claude/settings.json turns hooks off (disableAllHooks), but Saqta needs them: all hooks run in this project now, your own included.
```

## What init refuses

In each of these cases init changes nothing and says what to do.

The folder isn't in a git repository:

```text
saqta: /home/you/notgit isn't in a git repository. Run git init there first, then saqta init again.
```

The project is on another filesystem than Saqta's store. In WSL, that includes
everything under `/mnt/c`:

```text
saqta: /dev/shm/proj-you is on another filesystem than Saqta's store, /home/you/.local/share/saqta. Undo across filesystems isn't safe yet: a file with two names can end up only in the store (planned for a later version). Keep projects under ~ (in WSL, not under /mnt/c).
```

Another tool already set Claude Code's shell prefix:

```text
saqta: /home/you/prefixed/.claude/settings.json already sets CLAUDE_CODE_SHELL_PREFIX to "/usr/local/bin/other-prefix". Saqta never chains shell prefixes. Remove that setting, then run saqta init again
```

The project's own settings file turns hooks off:

```text
saqta: /home/you/hooksoff/.claude/settings.local.json already sets disableAllHooks to true. Saqta needs hooks to tell Claude's commands from yours. Remove that setting, then run saqta init again
```

Init also refuses Saqta's own repository: its tests start supervisors of their
own, and a process tree can have only one.

## See your projects

`saqta status` starts with one line per project:

```text
/home/you/shop: Claude Code shell prefix set; script current; hooks 10/10 point at current binary; deny rules 8/8
```

## Run init again

Running `saqta init` again is always safe. If nothing needs to change, it says
`Already configured`. Run it again after any of these:

- You moved the `saqta` program or installed it somewhere else.
- You upgraded Saqta and `saqta doctor` asks for it.
- You deleted `.claude/settings.local.json`. Init makes it again with Saqta's
  entries only; anything else that was in it doesn't come back.
- You deleted the project and cloned it again in the same place.
- You moved or copied the project. Its settings came along, but Saqta knew
  only the old path. Init records the new one.

When something is out of date, init repairs it: it takes its old entries out
and puts current ones in, and says what was out of date.

## Stop protecting a project

```console
$ saqta uninstall
Removed Saqta changes from /home/you/shop/.claude/settings.local.json
Removed Saqta changes from /home/you/shop/.git/info/exclude
Removed project /home/you/shop (Claude Code)
Removed /home/you/.local/share/saqta/bin/claude-shell
```

Then restart Claude Code in the project.

- If you haven't touched a file since init, it goes back to its exact bytes
  from before. If you have, uninstall takes out only Saqta's entries. A file
  init created is removed.
- The script goes when no project needs it anymore.
- Kept versions stay in the store, so you can still undo the project's
  commands until they expire.
- A project you deleted is no problem: uninstall forgets it and writes nothing.

If you moved or copied a project after setting it up, run `saqta uninstall`
inside the moved copy too. Saqta knew only the old path.

To stop protecting every project at once, use `saqta uninstall --all`. See
[Upgrade or remove Saqta](upgrade-and-uninstall.md).

## Background

[Decision 0028](../decisions/0028-claude-code-integration.md) explains the
shell prefix and hooks, [0063](../decisions/0063-init-keeps-hooks-on.md) the
setting that keeps hooks on, and [0057](../decisions/0057-entries-without-a-receipt.md)
how init and uninstall handle moved and re-cloned projects.
