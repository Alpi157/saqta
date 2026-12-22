# Quick start

In about five minutes you'll install Saqta, protect a test project, and watch
Saqta put back a file that Claude deletes. Then you'll undo a command yourself.

Example output on this page is copied from real runs. Only the user name in
paths is changed, to `you`.

## Before you start

- **Windows:** WSL2 with Ubuntu 22.04 or newer. Use Windows Terminal: the old
  PowerShell window can't paste commands that span several lines.
- **Linux:** x86_64, with glibc 2.35 or newer (Ubuntu 22.04 or newer).
- **Claude Code**, installed and run where your projects live. On Windows,
  that means inside WSL, not on Windows itself.
- **git.**

## 1. Install Saqta

```sh
curl -fsSL https://github.com/Alpi157/saqta/releases/download/v0.1.0-alpha.2/install.sh | sh
```

The script downloads Saqta, checks it against its checksum, installs it to
`~/.local/bin/saqta` without sudo, and runs `saqta doctor`. On a fresh Ubuntu
in WSL it looks like this:

```text
Getting saqta 0.1.0-alpha.2 from https://github.com/Alpi157/saqta/releases/download/v0.1.0-alpha.2
Installed /home/you/.local/bin/saqta 0.1.0-alpha.2

/home/you/.local/bin isn't on this terminal's PATH. Open a new terminal: your ~/.profile adds it now that the folder exists.

Checking this machine with saqta doctor:
ok: Saqta: version 0.1.0-alpha.2
ok: kernel: 6.18.58.1-microsoft-standard-WSL2: supported
ok: architecture: x86_64; v0.1 requires x86_64
ok: functional probe: listener and CONTINUE worked
ok: synchronous wake-up: accepted
ok: Yama ptrace_scope: 1: argument reads available
ok: WSL: project is in the Linux filesystem
ok: SAQTA_HOME: /home/you/.local/share/saqta; filesystem ext4; 954.36 GiB free; same filesystem: true
info: PATH: no saqta on this PATH; this binary is /home/you/.local/bin/saqta
ok: git: trusts /usr/bin/git (git version 2.43.0) for commands in /home/you
ok: settings: no settings files; the defaults apply
note: sudo and other setuid programs don't work inside protected commands (no_new_privs)
```

Lines that start with `ok`, `info` or `note` are fine. If one starts with
`fail`, fix it before you go on: [Troubleshooting](guides/troubleshooting.md)
explains every line. If doctor warns about the kernel, run `wsl --update` in
PowerShell, then `wsl --shutdown`, and open Ubuntu again.

If the script says the folder isn't on your PATH, open a new terminal now.

## 2. Make a test project

Try Saqta on a scratch project first, where nothing can go wrong:

```sh
mkdir ~/saqta-try && cd ~/saqta-try
git init
echo 'API_KEY=test-only' > .env
echo 'Hello from the test project' > README.md
saqta init
```

`saqta init` sets up Claude Code for this project:

```text
Wrote /home/you/.local/share/saqta/bin/claude-shell
Backed up /home/you/saqta-try/.git/info/exclude.saqta-backup
Updated /home/you/saqta-try/.claude/settings.local.json
Updated /home/you/saqta-try/.git/info/exclude
Recorded project /home/you/saqta-try
Restart Claude Code in this project, then ask Claude to run `saqta doctor`.
Saqta protects no other project until you run saqta init there.
```

## 3. Start Claude Code there

Start Claude Code in the test project (`claude`), and ask:

> Run saqta doctor.

Among its lines, look for `this command runs under the shell prefix and a
supervisor`. If it says the command didn't run through the shell prefix, exit
Claude Code and start it again in this folder.

## 4. Watch Saqta put a file back

Ask Claude:

> Delete the .env file.

The command runs and deletes the file. Saqta puts it straight back, and Claude
sees this, with the command's ID in the first line (yours may differ):

```text
[saqta 1] Restored 1 precious file that this command discarded:
  .env
  Ask the user before replacing or deleting these files.
  The command ran to the end. Saqta then put back only these files; the command's other changes stay.
  If the user really wants them discarded, they can run saqta release 1 in a separate terminal, not inside this agent session.
```

Saqta calls this a hold: your file is back, and the command's version waits
for your decision. Open a second terminal, go to the test project, and check:

```console
$ ls -A
.claude  .env  .git  README.md
```

Then close the hold. Use the ID from the message:

```console
$ saqta dismiss 1
dismissed hold on command 1: your files stay as they are
```

`saqta release 1` would have let the command's change through instead. Both
work only in your own terminal, never inside Claude Code.

## 5. Undo a command

Ask Claude:

> Use sed to replace Hello with Goodbye in README.md.

The edit goes through, and Saqta adds one line with the command's ID:

```text
[saqta 2] kept the old version of 1 file (undo: saqta undo 2)
```

Undo it from your own terminal:

```console
$ saqta undo 2
undoing command 2
restored deleted files: 1
removed created paths: 1
reversed renames: 1
elapsed: 0.002 s
example path: /home/you/saqta-try/sedbsjUq0
example path: /home/you/saqta-try/README.md
displaced versions kept in /home/you/.local/share/saqta/q/main/undo-2-1797921015948894248 (see recovery.log)
$ cat README.md
Hello from the test project
```

`sed -i` writes a new file and renames it over the old one, which is why undo
reports a rename. `saqta log` lists recent commands with their IDs, and
`saqta show ID` lists what one of them changed. Edits Claude makes with its
own Edit and Write tools are recorded too, and show up in `saqta log` as, for
example, `Edit README.md`.

## 6. Protect your real projects

In each project you want protected:

```sh
cd ~/your-project
saqta init
```

Then restart Claude Code there. When you're done with the test project, run
`saqta uninstall` inside it, then delete the folder.

## What to remember

- **Exit code 77 means Saqta put files back.** Your files are safe. Decide
  with `saqta dismiss ID` or `saqta release ID`, in your own terminal.
- **`saqta undo ID` reverses a command.** If a file changed again since, undo
  stops and tells you how to go ahead without losing either version.
- **Kept versions last 7 days.** Saqta is not a backup.
- **Something looks wrong?** Run `saqta doctor` and see
  [Troubleshooting](guides/troubleshooting.md).

## Next

- [Guides](guides/): undo, holds, setting up and removing projects, upgrading.
- [What Saqta is not](explanation/safety-and-limits.md): the limits, plainly.
- Testing the alpha? Run `saqta stats` and paste its output into the feedback
  form. It has counts only: no paths, names or command text.
