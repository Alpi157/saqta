# Quick start for WSL2

Saqta keeps the old version of every file an agent's command changes or
deletes, so you can undo the command. This takes about two minutes. It is an
alpha: keep your usual backups and push your work.

## Before you start

- WSL2 with Ubuntu 22.04 or newer, on x86_64.
- Claude Code installed and run inside WSL, not on Windows.
- Projects under `~` in the Linux filesystem, not under `/mnt/c`. Each one is a
  git repository. Start Claude Code in the project's folder.

## Install

```sh
curl -fsSL https://github.com/Alpi157/saqta/releases/download/v0.1.0-alpha.1/install.sh | sh
```

It installs `~/.local/bin/saqta` without sudo, then runs `saqta doctor`. If it
says the folder isn't on your PATH, do what it says first.

Doctor should print `ok` lines, and one `note` about sudo. `info` is fine. Fix
a `fail` before you go on. If it warns about the kernel, run `wsl --update` in
PowerShell, then `wsl --shutdown`, and open Ubuntu again.

## Set up a project

1. In your own terminal: `cd` into the project and run `saqta init`.
2. Restart Claude Code there.
3. Ask Claude to run `saqta doctor`. It should say `this command runs under the
   shell prefix and a supervisor`.

Do this once per project. Saqta protects no other project.

## When Saqta holds a command

Some commands destroy work that git can't bring back, such as deleting `.env` or
discarding your uncommitted edits. Saqta puts the files back at once, and Claude
sees exit code 77 and a message like this:

```
[saqta 12] Restored 1 precious file that this command discarded:
  .env
  Ask the user before replacing or deleting these files.
  The command ran to the end. Saqta then put back only these files; the command's other changes stay.
  If the user really wants them discarded, they can run saqta release 12 in a separate terminal, not inside this agent session.
```

Your files are already back. You decide what happens to the command's version:

- `saqta dismiss 12` keeps your files as they are and closes the hold.
- `saqta release 12` lets the command have its way. You can undo that too.

Run both in a separate terminal, not with `!` inside Claude Code.

## See and undo

```sh
saqta log        # recent commands, newest first
saqta show 12    # what command 12 changed
saqta undo 12    # put it all back
```

Undo runs in your own terminal. If a file changed again since the command, undo
refuses and says what to do.

## Upgrade, feedback, uninstall

- Upgrade: run the install line of a newer release. If `saqta doctor` then says
  that a project's hooks are old, run `saqta init` there again.
- Feedback: paste the output of `saqta stats` into the form. It has counts only:
  no paths, names or command text.
- Uninstall: if you moved or copied a project after setting it up, run
  `saqta uninstall` inside it first. Then run `saqta uninstall --all`, and
  delete `~/.local/bin/saqta`. The store, `~/.local/share/saqta`, holds every
  version you could still undo to. Delete it last, when you need none of them.

## Optional: check where the binary was built

With the [GitHub CLI](https://cli.github.com):

```sh
gh attestation verify ~/.local/bin/saqta --repo Alpi157/saqta
```

More: [Claude Code](claude-code.md), [rules and configuration](rules.md).
