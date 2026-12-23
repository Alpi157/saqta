# When Saqta holds a command

When an agent's command destroys something you would almost certainly want
back, Saqta puts it back as soon as the command ends and holds the command's
version until you decide. The command exits with code 77, and the agent gets a
message that tells it to ask you.

Your files are already back when you read the message. The hold only asks:
did you mean it?

The examples come from a test project in `/home/you/shop`.

## What the agent sees

```text
[saqta 3] Restored 1 precious file that this command discarded:
  .env
  Ask the user before replacing or deleting these files.
  The command ran to the end. Saqta then put back only these files; the command's other changes stay.
  If the user really wants them discarded, they can run saqta release 3 in a separate terminal, not inside this agent session.
```

The first line says why, the second which files. Then comes advice for the
agent, what happened to the rest of the command, and how you can let the
change through. A good agent stops and asks you.

## See your open holds

```console
$ saqta status
/home/you/shop: Claude Code shell prefix set; script current; hooks 10/10 point at current binary; deny rules 8/8
open hold: 3 (saqta show 3)
store size: 10573 bytes; last gc: never
...
$ saqta show 3
3: /bin/sh -c rm .env (held) | 1 effects, 1 kept, 0 blocked, 0 not protected
ran under saqta 0.1.0-alpha.2
automatic restore rule R4
open hold: run saqta release 3 to apply the held versions, or saqta dismiss 3 to keep your files and close it, in your own terminal
   SEQ  OPERATION      PATH                 KEPT      VERSION                NOTE
     1  delete         /home/you/shop/.env  hard link  1-1797921016320850326
```

## Decide

| You want | Run | What happens |
| --- | --- | --- |
| Your files as they are now (the usual answer) | `saqta dismiss 3` | The hold closes. No file changes. |
| What the command did, after all | `saqta release 3` | Saqta applies the command's version as a new command, which you can undo. |
| None of the command's changes | `saqta undo 3` | Saqta reverses the rest of the command too, and the hold closes. |

Dismiss:

```console
$ saqta dismiss 6
dismissed hold on command 6: your files stay as they are
```

Release, and undo of the release:

```console
$ saqta release 3
released command 3 (undo: saqta undo 5)
$ saqta undo 5
undoing command 5
restored deleted files: 1
elapsed: 0.003 s
example path: /home/you/shop/.env
```

Release refuses if a file it would replace changed again since Saqta put it
back. Saqta keeps both versions, and you can sort it out by hand, then dismiss.

## Only from your own terminal

Release and dismiss check that a person runs them, so an agent can't approve
its own command:

```console
$ saqta release 3
saqta: release must be run by a person in their own terminal
```

Saqta refuses when the command runs inside an agent's command, or without a
terminal. In Claude Code, a command you type with `!` runs inside the agent
session, so open a separate terminal. In a devcontainer with no terminal, see
`release_without_terminal` in [configuration](../reference/configuration.md).

## What each message means

| First line of the message | What the command did |
| --- | --- |
| Stopped this command: it discarded more than LIMIT. Restored N files | Went past the limit the message names: 200 files or 1 GB that git can't bring back, or 20 files in personal folders. Saqta stopped it partway. |
| Restored N files with uncommitted edits that this command discarded | Threw away edits git doesn't have, as `git checkout -- .` or `git reset --hard` can. |
| Restored N untracked user files that this command discarded | Deleted more than two untracked files that git doesn't ignore, as `git clean -fd` can. |
| Restored N precious files that this command discarded | Deleted or replaced `.env*`, `*.pem`, `*.key`, `id_*`, `*.db`, `*.sqlite*` or `*.kdbx`. |
| Restored N repository database files that a non-git process discarded | Deleted or replaced files inside `.git` without using git. |
| Restored N files in personal folders that this command discarded | Deleted or replaced files in your personal folders, such as Documents. |
| Restored N files that this command discarded | More than one of the above. |

The thresholds and file patterns are configurable. See [the rules](../reference/rules.md).

## When Saqta stops a command

The first message in the table is different: the command didn't finish. Saqta
stopped it as soon as it went past a limit, then put back what git can't bring
back. Anything else the command changed stays changed. Tracked files that git
still has may stay deleted, for example. `saqta undo ID` puts those back too.

Look at what the agent was trying to do. If the job was right but the command
was too broad, run a narrower one yourself. `saqta release ID` would delete
only the files Saqta put back; it doesn't run the rest of the command.

## Commands Saqta never holds

- **The agent's own work.** If the agent made a file earlier in the same
  session, it can delete it again without a hold, except inside `.git` or a
  personal folder.
- **Your own `!` commands in Claude Code.** They're kept for undo, never held.
- **Claude's file edits** (Edit, Write and the like). They're kept for undo;
  Claude Code's own checkpoints cover them too.
- **Files that tools rebuild**, such as caches, and `node_modules` and build
  output that git doesn't track.

## When the command made the folder again

A command may delete a folder and make a new one with the same name. Saqta puts
your files into the new folder and gives it its old permissions. What the
command wrote there stays.

Sometimes the command put something else in the folder's place. After
`rm -rf src && mv src.new src`, Saqta has to move the new folder back to
`src.new` before the old `src` can return. The message then says what else
Saqta undid:

```text
[saqta 3] Restored 5 untracked user files that this command discarded:
  src/n1.md, src/n2.md, src/n3.md (+2 more)
  Move the files aside or ask the user before discarding them.
  The command ran to the end. Saqta then put back these files. To do that, it also undid the command's changes to: src, src.new. The command's other changes stay.
  If the user really wants them discarded, they can run saqta release 3 in a separate terminal, not inside this agent session.
```

See [the rules](../reference/rules.md#folders-that-a-command-makes-again).

## When one file changed in the meantime

A program of yours may have written a new file where the command deleted one,
before Saqta could put the old one back. Saqta then leaves that path as it is
and puts back everything else. The message has one more sentence:

```text
Not put back: data/server.log: changed after the command. The user can run saqta undo 3 --force: it puts the old versions back too and keeps every newer one. Details: saqta show 3.
```

Nothing is lost: the old version is still kept. `saqta undo 3 --force` puts it
back and moves the newer one to the undo's folder. A file that a running
program still has open is not left out: it goes back with what the program
wrote. See [the rules](../reference/rules.md#files-that-changed-after-the-command).

## If the automatic restore fails

This is rare. The message then says that Saqta's automatic restore stopped
partway and may have put back only some of the files. Finish it in your own
terminal with `saqta undo ID --resume`. Release and dismiss refuse until it's
finished. If the message says that Saqta could not put the files back and
nothing was restored, there is no hold: run `saqta undo ID`. One file that
changed after the command doesn't cause this any more. It still happens when
every file changed, when files keep changing while Saqta plans, or when the
store can't be written.

## Holds and cleanup

An open hold keeps its command and versions until you close it. After you
dismiss it or undo the command, the command ages out like any other, after
7 days.

## Background

Why holds work this way: [decision 0031](../decisions/0031-closing-a-hold.md),
[decision 0048](../decisions/0048-a-hold-puts-back-the-held-file.md) and
[decision 0069](../decisions/0069-a-folder-made-again-stays.md).
