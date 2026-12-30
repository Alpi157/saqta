# Changelog

Notable changes to Saqta. Versions follow [Semantic Versioning](https://semver.org);
alpha releases may change behavior between versions.

## Unreleased

- **`saqta undo` could break a git repository.** It took away the git objects
  that the command had added, also when a newer commit, branch, tag or merge of
  yours needed them. It exited with 0 and said nothing. Now undo leaves these
  objects where they are, with `--force` too, and says how many:
  `left 3 new git objects in place: a commit may need them`. Everything else in
  `.git` is undone as before. A repository that the command made still goes away
  as a whole.

  If you undid commands that ran `git add`, `git commit` or `git fetch` with an
  earlier version, run `git fsck` in the project. When it says `missing blob`,
  `bad object` or `invalid sha1 pointer`, the missing objects are in undo's
  recovery folders (`q/main/undo-...` in Saqta's store) until cleanup removes
  them. `recovery.log` there says which path each one came from: copy them back.
- **`saqta undo` could leave a branch, tag, stash or index that points at
  nothing.** It happened when the command had dropped a stash, deleted a branch
  or tag, or taken a file out of the index, and `git prune` or `git gc` then
  deleted what only that named. Undo exited with 0, and `git gc` or
  `git stash list` failed afterwards. Now plain undo refuses, changes nothing
  and names the files. `--force` leaves these files as they are and undoes the
  rest. After `git stash pop`, look at your files first: the change from the
  stash may exist only there.
- `saqta undo` no longer refuses with nobody else at work because git set the
  time of an object that it needed again. That happened after `git stash pop`,
  a second revert, `git gc` or two files with the same content.
- `saqta undo` no longer refuses because something that the command made is
  gone. After `echo junk > junk.txt; echo x >> a.py`, it refused over
  `junk.txt` once you had removed it. The same happened inside a new folder, and
  when git's own background work removed its lock. A file from before that the
  command moved, and that is gone from its new place, still makes undo refuse.
- A file that the command made and deleted again never stops an undo any more,
  whatever became of its kept copy or its folder.
- **Plain `saqta undo` could take away work that was newer than the command.**
  It exited with 0 and said nothing. The work was still in undo's recovery
  folder (`q/main/undo-...` in Saqta's store), but gone from the project. It
  happened in three cases:
  - An earlier undo or an automatic restore had touched a folder that the
    command had made or renamed. Undo then trusted everything in that folder.
  - The command had renamed a folder after it changed something in it. Undo
    never looked at what was in the renamed folder.
  - Saqta had been killed during the command. Undo took everything that
    happened before Saqta's next look for the command's work.

  Now undo refuses in all of them, changes nothing and names the newer paths.
  `--force` still moves them aside and says where. If you ran plain undos with
  an earlier version, look in those recovery folders for anything you miss.
- Plain undo of a `saqta release` could take away your newer work inside a
  folder that the release had put in place. Only a new entry directly in that
  folder made it refuse. Now it compares everything below the folder. Such work
  is in undo's recovery folder too.
- Plain undo of a Claude Code file edit could take away your own change. It
  happened when Claude Code never reported the edit, because it died or you
  closed it while it asked for approval, and you then changed the file. Now undo
  refuses, says so and names the file. `--force` puts the old version back and
  keeps the current one. Edits that an earlier version recorded this way are
  treated the same.
- An automatic restore could take away a file that the command had only moved.
  It happened when the command moved the file into a folder that it had made,
  and the restore then removed that folder. It also happened when the command
  linked the file there and deleted its old name. No message said so, and
  cleanup could delete the last copy. Now the file goes back to its old name,
  and the message names it.
- An automatic restore could take the only copy of a file away. It happened when
  the command copied a file into a place that the restore took back, and then
  deleted, replaced or changed the original. The content was gone from the
  project, no message said so, and only `saqta undo` brought it back. Now the
  restore puts the original back too, and the message names it. It leaves out
  files that tools rebuild and git's own files, and it doesn't find content that
  the command changed on the way, with `tar` or `sed` for example.
- An automatic restore changed a file at all of its names, but only told you
  about some. After `ln .env u; echo new > u; rm .env` it put the old content
  back in `u` too. The message said that everything else stays, plain
  `saqta undo` refused over `u` with nobody else at work, and `saqta release`
  left the old content in `u` and said nothing. Now the message and
  `saqta show` name every such path in the project, undo works, and a release
  gives what the command had left. Holds that an earlier version made keep the
  old behavior.
- `saqta undo` could stop halfway, with some paths back and some not, and then
  `--resume` and `--force` failed too. It happened when the command had renamed
  a folder after it deleted or moved something in it, and you removed the folder
  where that has to go back. Now undo refuses before it changes anything and
  names the missing folder. `--force` makes the folder, and `--resume` finishes
  an undo that an earlier version left stuck.
- After you undid a `saqta release` and the command that it belongs to, plain
  undo of an earlier command could refuse with nobody else at work. It happened
  when the earlier command had moved or made a folder that the release took
  away. For releases that an earlier version made it still refuses: look at the
  paths it names, then use `--force`.
- After an undo that was killed in its first moments, `saqta undo` said only
  `File exists (os error 17)`. Now it says that a previous undo stopped partway
  and to run it with `--resume`.
- Undo no longer says that it left a name as it is when nothing is missing.
  `left .git/index.lock as it is: ...` came after an undo of `git add` and
  `git commit` that had put everything back.
- After you upgrade, a plain undo can refuse where an older version had put a
  folder back: nothing says that it is the same folder. Look at the paths it
  names, then use `--force`.
- `saqta undo` no longer changes a file that it doesn't name. After an earlier
  undo had put an old version back at another name of a file, a later undo
  could write its own version there too, and say nothing. The replaced version
  was in undo's recovery folder.
- When an automatic restore took a new folder of the command away, plain
  `saqta undo` refused over the files that the command had made in it. Now it
  works, also for restores from earlier versions. A file of yours at such a
  name stays where it is.
- `saqta undo --force` no longer loses track of a file's first version because
  another command tried a rename that failed, or did one that a hold took back.
- `saqta release` asks again when you changed a file that the command had written
  into before deleting it. Before, it deleted your change.
- `saqta release` says which path changed when a link now stands in the way,
  instead of "Too many levels of symbolic links".
- The summary of an undo no longer counts files that it left as they are.
- When a command deletes a folder and makes it again, as
  `rm -rf data && mkdir data` does, Saqta puts your files into the new folder.
  What the command or another program wrote there stays. Before, Saqta put the
  old folder in its place, so the command's new files went away, and plain
  `saqta undo` refused. When another program had written into the new folder,
  nothing came back.
- The folder gets its old permissions back, also when the command made it
  read-only. That used to stop the restore partway.
- When Saqta has to undo more of a command than the files it puts back, the
  message says what. `saqta show` lists everything.
- Big commands and big undos are much faster. The time now grows in step with
  the number of files. Before, four times the files could take fifteen times as
  long, so an undo of a few thousand changed files took minutes.
- A command that changes nothing costs the same in a long session as in a new
  one.
- Undoing a small change takes no more room in the store because an earlier undo
  was big, and only a little more time.
- A file with a name such as `:(x` no longer turns the rules off for the other
  files that the same command changed. Your uncommitted edits come back there
  too.
- Saqta may notice a little later that a command deletes too much. It still
  stops the command for the same losses and puts the same files back.
- An undo that was killed just as it began can now be finished with
  `saqta undo ID --resume`, without an error at the end.
- When you resume an undo after a power cut, Saqta checks the files that it had
  written in place. It writes a file again if its bytes had not reached the disk,
  and says so.
- Finish an interrupted undo before you go back to an older version. Older
  versions refuse to resume an undo that this one started, and change nothing.

## 0.1.0-alpha.3 (2026-12-23)

- Git can update the agent settings a team commits, such as
  `.claude/settings.json`, so `git pull` and `git checkout` work on them. Saqta
  still refuses every other program, and any change to its own setup in
  `.claude/settings.local.json`.
- `saqta init` keeps Claude Code's hooks on in the project. Where a settings
  file turned them off, Saqta took Claude's commands for yours and never held
  them. If you upgrade, run `saqta init` again in each project set up for Claude
  Code: `saqta doctor` fails there until you do.
- `saqta doctor` warns when the `env` in Claude Code's settings turns Saqta or
  its rules off.
- A project's `.saqta.toml` can only make the rules stricter: lower a limit or
  add precious files. Settings that would loosen a rule have no effect, and
  `saqta doctor` names them.
- A file that git tracks in a folder such as `build` or `dist` is treated like
  any other file. The rules put back your uncommitted edits there, and its old
  versions stay for 7 days, not one.
- Files that git doesn't track in those folders, such as `node_modules` and
  build output, are still never held.
- A file that a command moves is judged by the name it had when the command
  started. Moving your files into `build` or `/tmp` and deleting them there is
  held like deleting them. Moving `node_modules` or a committed folder aside
  and deleting it is no longer stopped.
- When a command moves a file aside, writes a new one in its place and deletes
  the old one, that counts as an overwrite. Saqta no longer puts an old build
  back over the agent's new one.
- `saqta log`, `saqta show` and `saqta status` work inside an agent's command,
  where they only read the store. `undo`, `gc`, `release` and `dismiss` still
  refuse there.
- A SQLite database and the `-wal`, `-shm` and `-journal` files beside it are
  one database to the rules. A precious pattern or exclusion for `dev.db`
  covers them, so `dev.db-wal` is precious by default.
- A hold puts back every file of a database, or none of it. Before, it could
  put back `dev.db` without its `-wal`, or under a `-wal` that the agent's
  server left, and the database was empty or malformed.
- A changed or deleted `-shm` alone is never held. Before, Saqta put a
  `dev.sqlite3-shm` back under a running app, and rows were lost.
- Saqta never writes into, cuts, replaces or removes a database file that
  another program has open. A database that a command deleted or replaced
  under a running app is linked back, and the app goes on with the same file.
  When a command wrote into such a database in place, Saqta changes nothing of
  it: the line after the command names the database and says that
  `saqta undo ID` brings the old version back once that program is closed.
  Other files of the command are still held.
- A running program no longer stops a restore. A file that it has open, such
  as a dev server's log, comes back with everything the program wrote since,
  from a hold and from `saqta undo`. A path where a program made a new file
  after the command is left as it is, the other files are put back, and the
  message names it. Before, one such file meant that nothing was restored.
- One kept version that is gone from the store, or is not the file that the
  command removed, no longer makes its command unreadable. `saqta show` and
  `saqta log` name the entry, a hold leaves that path out, and
  `saqta undo ID --force` brings back everything else. Before, a server that
  renamed a file at the wrong moment could leave a command that no `undo`
  could read, with every other kept file stuck in the store.

## 0.1.0-alpha.2 (2026-12-22)

- Rewrote the README and the documentation: a quick start, guides, reference
  pages, explanations, an FAQ, and an index of the design decisions.
- Undoing a held command closes its hold. Release and dismiss then refuse, and
  they also refuse while an undo of the command is unfinished.
- The line after a command now says that Saqta kept the old versions, not that
  it kept edited files.
- When Saqta couldn't keep the old version of a file you may miss, the line
  after the command says so.
- When Saqta stops a command that deletes too much, the message names the limit
  and says that the command stopped partway.
- The message about Documents and similar folders calls them personal folders.
- Making a `config.toml` after `saqta init` no longer makes `saqta doctor` fail,
  and a repair by `saqta init` says what was out of date.
- `saqta doctor` shows which settings files are in effect, and warns about files
  it ignores and settings it doesn't know.
- `--help` describes every command, argument and option.
- With `SAQTA_STRICT=1`, a read-only store refuses the command too.
- `saqta show` says undone for an undone command, as `saqta log` does.

## 0.1.0-alpha.1 (2026-12-21)

The first alpha release.

- Every shell command Claude Code runs goes through Saqta, which keeps the old
  version of each file the command deletes, replaces or changes, and records
  what it creates. Claude's file edits are recorded through its hooks.
- `saqta undo` reverses a command. It checks every path first, refuses rather
  than overwrite newer work, and keeps whatever it moves aside. An interrupted
  undo resumes.
- Rules put back high-confidence damage right after a command: uncommitted
  edits, untracked files, precious files such as `.env`, git's database and
  personal folders. A command that deletes too much is stopped. The command
  exits with code 77, and a person decides with `saqta release` or
  `saqta dismiss`.
- Saqta refuses changes to its own store and settings and to agent settings.
- `saqta init` and `saqta uninstall` set up and remove Claude Code and Codex
  protection per project. Running `saqta init` again repairs a moved or
  re-cloned Claude Code project.
- `saqta doctor` checks the machine and the project. `saqta stats` prints
  counts for feedback.
- Kept versions last 7 days. Cleanup runs by itself, and removes the oldest
  commands once the store passes 5 GB.
- A glibc build for x86_64 Linux and WSL2 (Ubuntu 22.04 or newer), installed
  with a checksum-verified script and attested by GitHub.
