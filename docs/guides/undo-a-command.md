# Undo a command

Every command an agent runs under Saqta gets an ID. `saqta undo ID` puts back
every file the command changed, created or deleted, as it was before the
command ran.

Run the commands on this page in your own terminal. An agent can look a command
up with `saqta log` and `saqta show`, but inside its commands `saqta undo`
refuses with `saqta: run undo in your own terminal`. The examples come from a
test project in `/home/you/shop`.

## 1. Find the command

The ID is in the line Saqta prints after a command it kept versions for:

```text
[saqta 2] kept the old version of 1 file (undo: saqta undo 2)
```

`saqta log` lists recent commands, newest first:

```console
$ saqta log
    ID  STARTED              DURATION  EXIT  STATUS        DEL   MOD   NEW BLOCK  GAPS  COMMAND
     3  2026-12-22 06:30:16     0.0 s    77  held            1     0     0     0     0  /bin/sh -c rm .env
     2  2026-12-22 06:30:16     0.0 s     0  undone          1     0     0     0     0  /bin/sh -c rm notes.txt
     1  2026-12-22 06:30:16     0.0 s     0  undone          1     1     1     0     0  /bin/sh -c sed -i 's/Hello/Go...
```

- `STATUS` is `finished`, `running`, `held` (Saqta put files back and waits
  for your decision), `undone`, `dismissed`, `pending` (a Claude file edit
  waiting for your approval) or `incomplete` (the record ends early, for
  example after a crash).
- `DEL`, `MOD` and `NEW` count the paths the command deleted, modified
  (renames included) and created.
- `BLOCK` counts changes Saqta refused, such as a write to its own store.
- `GAPS` counts changes Saqta saw but couldn't keep a version of.

Claude's commands show as Claude wrote them, its file edits as, for example,
`Edit README.md`, and your own `!` commands with a leading `!`. Commands
started with `saqta exec`, like these examples, show the shell that ran them.

## 2. See what it changed

This is command 1 before it was undone. Afterwards the first line says
`(undone)`, as the log does.

```console
$ saqta show 1
1: /bin/sh -c sed -i 's/Hello/Goodbye/' README.md (finished) | 3 effects, 1 kept, 0 blocked, 0 not protected
ran under saqta 0.1.0-alpha.2
   SEQ  OPERATION      PATH                                                  KEPT      VERSION                NOTE
     1  create         /home/you/shop/sedS32ygE                              -         -
     2  delete         /home/you/shop/README.md                              hard link  2-1797921016238049777
     3  rename         /home/you/shop/sedS32ygE -> /home/you/shop/README.md  -         -
```

`sed -i` doesn't edit a file in place. It writes a new file and renames it over
the old one. Saqta kept the old `README.md` as a hard link before the rename
replaced it, so keeping it copied nothing. `KEPT` says how each old version was
kept: `hard link`, `copy`, `size` (the command only made the file longer, so
its old length is enough), or `-` when there was nothing to keep.

## 3. Check, then undo

`--dry-run` shows what undo would do and changes nothing:

```console
$ saqta undo 1 --dry-run
would undo command 1 (dry run)
would restore deleted files: 1
would remove created paths: 1
would reverse renames: 1
elapsed: 0.000 s
example path: /home/you/shop/sedS32ygE
example path: /home/you/shop/README.md
would keep displaced versions in /home/you/.local/share/saqta/q/main/undo-1-1797921016235075353 (see recovery.log after undo)
$ saqta undo 1
undoing command 1
restored deleted files: 1
removed created paths: 1
reversed renames: 1
elapsed: 0.002 s
example path: /home/you/shop/sedS32ygE
example path: /home/you/shop/README.md
displaced versions kept in /home/you/.local/share/saqta/q/main/undo-1-1797921016235075353 (see recovery.log)
```

Undo doesn't delete anything either. What it removes or replaces goes to the
folder on the last line, and `recovery.log` there says which path each entry
came from. `--verbose` lists every change instead of a few examples.

Running it again does nothing: `saqta: command 1 already undone`.

## 4. When a file changed after the command

```console
$ saqta undo 2
saqta: paths changed after command 2; refusing to overwrite newer work:
/home/you/shop/notes.txt
Run `saqta undo 2 --force` to restore anyway. Every newer version is moved to /home/you/.local/share/saqta/q/main/undo-2-1797921016273824390 first, so nothing is lost.
```

Command 2 deleted `notes.txt`, and then someone wrote a new one. Undo refuses
rather than overwrite it. To get the old version back anyway:

```console
$ saqta undo 2 --force
undoing command 2
restored deleted files: 1
elapsed: 0.003 s
example path: /home/you/shop/notes.txt
displaced versions kept in /home/you/.local/share/saqta/q/main/undo-2-1797921016273824390 (see recovery.log)
$ cat ~/.local/share/saqta/q/main/undo-2-1797921016273824390/recovery.log
1	/home/you/shop/notes.txt	{"mode":33204,"dev":65024,"ino":1287642,"size":39,...}
```

The newer `notes.txt` is entry `1` in that folder. Copy it out with `cp` if
you want it.

A file that a running program still has open is different. If command 2
deleted `server.log` while your server was appending to it, the server goes on
writing to the same file, and Saqta has kept that file. Undo puts it back as it
is now, with every line written since, and says so:

```text
/home/you/shop/server.log: goes back as it is now: a program that has it open wrote to it since
```

This holds only while the file has no other name. If the kept version changed
through a second name of the file, undo refuses with `pre-image changed`, and
`--force` keeps both versions.

## Undo several commands

Undo the newest first. If a later command changed the same files, undo of the
earlier one refuses until you undo the later one, or use `--force`.

## Undo in a git repository

Undo of `git add`, `git commit` or `git fetch` puts the branch, the index and
your files back. What git stored in `.git/objects` stays, because a commit you
made since may need it: `left 3 new git objects in place: a commit may need
them`. No branch has these objects, so `git push` doesn't send them, and git
clears them by itself, normally after two weeks. If the command added a secret,
it is on your disk until then. `git gc --prune=now` clears it at once, together
with everything else that no branch, tag or log needs. A repository that the
command made, for example with `git clone`, goes away as a whole.

Git deletes objects that nothing names any more, with `git prune` or `git gc`.
If the command dropped a stash or deleted a branch and git then deleted its
commits, undo can't bring it back. It refuses, changes nothing and names the
files:

```text
saqta: git has deleted objects (git prune or git gc) that these files need, so undo can't bring them back; nothing changed:
/home/you/shop/.git/logs/refs/stash, /home/you/shop/.git/refs/stash
Run `saqta undo 1 --force` to undo the rest. It leaves these files as they are now, and moves every newer version that it replaces to /home/you/.local/share/saqta/q/main/undo-1-1797921016235075353 first.
```

After `git stash pop`, look at your files before you use `--force`: the change
from the stash may exist only there.

## Claude's own file edits

Claude's Edit and Write calls are commands too: `saqta log` shows them as, for
example, `Edit README.md`, and `saqta undo ID` reverses them. While Claude Code
waits for you to approve an edit, the call is `pending`, and undo refuses it.

## What undo can't bring back

- **Changes Saqta couldn't keep.** When one is to a file you may miss, the line
  after the command says so:
  ```text
  [saqta 1] could not keep the old version of 1 file (see saqta show 1)
  ```
  If Saqta kept some versions but not all, the line gives both numbers. `GAPS`
  counts every such change, and `saqta show ID` says why. Undo puts back
  everything else and names what it couldn't:
  ```text
  could not restore /home/you/p2/big.txt: not protected: too large
  ```
  That file was larger than the copy limit, which is 256 MiB unless you
  [change it](../reference/configuration.md). For this example it was lowered
  to 100 bytes.
- **A kept version that is gone or is another file.** If a file in the store
  was removed or replaced, undo refuses and names the path:
  ```text
  pre-image missing for /home/you/shop/state.json: its kept version is gone from the store; nothing restored. Run `saqta undo 4 --force` to undo the rest
  ```
  `--force` undoes everything else. A file that it finds in the store in that
  place goes to the undo folder. `saqta show ID` and `saqta log` name the entry.
- **A database that its own program emptied.** If a command deleted or replaced
  a SQLite database that an app had open, the app can empty its old file
  afterwards or cut it short. Saqta then doesn't put that file back as if it
  were whole: the message says that the program that had it open emptied it,
  and `--force` undoes the rest.
- **Commands Saqta has cleaned up**, after 7 days, or sooner once the store
  passes 5 GB. They're gone from `saqta log` too. Copies of files that tools
  rebuild go after a day and show as `expired (collected by gc)`.
- **Anything that left your machine:** a push, a deploy, an API call, a change
  to a remote database.
- **Files on memory-backed filesystems** such as `/dev/shm`, and changes to
  permissions or timestamps alone. Saqta doesn't record them.

## If undo stops partway

If an undo is interrupted, for example by Ctrl-C or a crash, finish it with
`saqta undo ID --resume`. It continues from its recovery log and doesn't repeat
finished steps. If a file changed in the meantime, it refuses the same way, and
`saqta undo ID --resume --force` finishes anyway, keeping every displaced
version.

After a power cut, a file that the undo had written in place may have lost its
new bytes. The resume checks those files and writes them again where needed:
`PATH: written again: its bytes had not reached the disk`. It keeps the damaged
copy in the undo folder.

Undo also refuses while the command is still running, for example a server it
started in the background: `saqta: command 12's tree is still running`. Stop
it first.

## Background

How undo checks for conflicts: [decision 0006](../decisions/0006-undo-safety.md).
How it resumes: [decision 0009](../decisions/0009-resumable-undo.md).
Why git objects stay: [decision 0075](../decisions/0075-undo-leaves-git-objects.md).
