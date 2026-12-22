# Troubleshooting

Start with `saqta doctor`, in the project folder, in your own terminal. Each
line begins with a level:

- `ok`, `info` and `note` are fine.
- `warn` means Saqta works here, with a limitation.
- `fail` means Saqta can't protect you here. `saqta doctor` then exits with 1.

## Every doctor line

| Line | When it isn't ok | What to do |
| --- | --- | --- |
| `kernel` | `fail` below Linux 5.6. `warn` below 6.6: commands run a little slower. | In WSL, run `wsl --update` in PowerShell, then `wsl --shutdown`, and open Ubuntu again. On Linux, install a newer kernel. |
| `architecture` | `fail` on anything but x86_64. | Saqta 0.1 runs on x86_64 only. |
| `functional probe` | `fail`: the system won't let Saqta supervise commands. `warn`: doctor itself runs under a supervisor, Saqta's or another sandbox's. | Run doctor in a plain terminal. If it still fails, your kernel or container blocks the seccomp feature Saqta needs. |
| `synchronous wake-up` | `warn`: commands run a little slower. | Comes with kernel 6.6 or newer. Nothing breaks without it. |
| `Yama ptrace_scope` | `fail` at 3: Saqta can't read the paths a command passes to the kernel. `warn` at 2: it may not be able to. | Set it to 1, Ubuntu's default: `sudo sysctl kernel.yama.ptrace_scope=1`. |
| `WSL` | `warn`: the project is under `/mnt`. | Move it under `~`. Saqta can't protect projects on the Windows drive. |
| `SAQTA_HOME` | `fail`: the project is on another filesystem than the store. `warn`: Saqta can't write there, or others can read it. | Keep projects on the same filesystem as your home folder. Run `chmod 700` on the store folder. |
| `PATH` | `warn`: typing `saqta` runs another copy. `info`: `saqta` isn't on your PATH yet. | Remove the copy you don't use. After a fresh install, open a new terminal. |
| `git` | `warn`: Saqta trusts no git, so its rules can't tell which files git still has, or it passed over one on your PATH. The line says which and why. | If it trusts none, install git from your system's packages, for example `sudo apt install git`. |
| `settings` | `warn`: Saqta ignores a settings file it can't read, a setting it doesn't know, or one that has no effect in a project's `.saqta.toml`, such as a higher limit. The line names the file and the reason. | Fix that file. To make a rule looser, use your own `config.toml`. See [Configuration](../reference/configuration.md). |
| `claude` | `warn`: Claude Code didn't report its version. | Check that `claude --version` works. |
| `Claude Code commands` | `warn`: Saqta didn't recognize some of Claude's commands lately. Claude Code may have changed how it runs them. | Update Saqta, or [report it](#report-a-problem) with the output of `saqta stats`. |
| `Claude Code` | `warn`, inside Claude Code: this project isn't set up. | Run `saqta init` in your own terminal. |
| `Claude Code script` | `fail`: the script Claude Code runs commands through is missing or runs another `saqta`. | Run `saqta init`. |
| `Claude Code settings` | `fail`: a setting, hook or rule is missing or out of date, or `disableAllHooks` is true in `.claude/settings.local.json`. | Run `saqta init`. If `disableAllHooks` is true, remove that setting first. |
| `Claude Code env` | `warn`: `SAQTA_OFF` or `SAQTA_RULES` in one of Claude Code's settings files turns Saqta or its rules off here. The line names the file. | Remove the setting from that file, then restart Claude Code. |
| `Claude Code shell` | `fail`: the command didn't run through Saqta. | Restart Claude Code in the project. If it still fails, run `saqta init`, then restart again. |
| `inside Codex sandbox` | `fail`: Saqta can't record changes inside Codex's sandbox. | See [Use Saqta with Codex](use-with-codex.md). |

The last line is always the same note: sudo and other programs that gain
privileges when they start don't work inside protected commands.

## A command prints `[saqta] not protected: ...`

Saqta couldn't supervise that command, so it ran it without protection and
said why. Nothing from that command can be undone. The common reasons:

- `another seccomp supervisor is already active`: the command already runs
  inside a sandbox of that kind.
- `can't write ...`: Saqta can't write to its store. Check the store's owner
  and free space.
- `... is missing; run saqta init --claude again`: the `saqta` program moved.
  Run `saqta init` in the project.

To have Saqta refuse such commands instead of running them, set
`SAQTA_STRICT=1` in the environment you start Claude Code from. They then fail
with exit code 125. The one case strict mode can't catch is a missing `saqta`
program: the script then has nothing to ask, and runs the command itself.

## A command fails with "Operation not permitted"

```text
/bin/sh: 1: cannot create /home/you/.config/saqta/config.toml: Operation not permitted
```

That's Saqta refusing an agent's command that tried to change Saqta's own
store or settings, or your agent settings, such as
`.claude/settings.local.json`. This is on purpose: it keeps an agent from
turning Saqta off. Make such changes yourself, in your own terminal.

If `saqta log`, `saqta show` or `saqta status` fails this way in an agent's
command, update Saqta: they work there since 0.1.0-alpha.3.

Git can update a `.claude/settings.json` that your team commits, so `git pull`
works. If git still prints this error, the file is one of these:

- **`.claude/settings.local.json`,** as with `git clean -fdx`. It holds Saqta's
  setup, so it stays.
- **A settings file git doesn't track,** as with `git clean -fd` or
  `git stash -u`. Commit it, or move it yourself.
- **Codex's settings in a project set up for Codex,** or any agent settings in
  your home folder. Run that git command yourself.

If it's none of these, run `saqta doctor` in the project: its `git` line shows
which git Saqta trusts.

## Saqta kept Claude's command but didn't hold it

If `saqta log` shows a command of Claude's with a `!` in front, Claude Code ran
no hook for it, and Saqta took it for yours. Run `saqta doctor` in the project.
If its `Claude Code settings` line is ok, `disableAllHooks` may be set by
`claude --settings` or by your organization's managed settings, which Saqta
can't override.

## sudo doesn't work inside Claude Code

```text
sudo: The "no new privileges" flag is set, which prevents sudo from running as root.
```

Protected commands can't gain privileges, so sudo, and on some systems ping,
don't work in them. Run those commands yourself, in your own terminal.

## `saqta: command not found`

The installer put `saqta` in `~/.local/bin`, and your `~/.profile` adds that
folder to PATH once it exists. Open a new terminal.

## Saqta says to run something in your own terminal

`saqta: run undo in your own terminal` and
`saqta: release must be run by a person in their own terminal` mean you ran the
command inside an agent's command, or a `!` command in Claude Code. Use a
separate terminal. `saqta log`, `saqta show` and `saqta status` work in both
places.

## The store keeps growing

`saqta status` shows its size and when cleanup last ran. Cleanup runs by
itself at most once a day, removes kept versions after 7 days and the oldest
ones once the store passes 5 GB, and drops copies of files that tools rebuild
after a day. `saqta gc --dry-run` shows what it would remove now. See
[where Saqta keeps things](../reference/files.md).

## Logs

- `~/.local/share/saqta/logs/hook.log` records hook errors and the commands
  Saqta couldn't match to Claude.
- With `SAQTA_DEBUG=1` in the environment, each supervisor writes a log to
  `~/.local/share/saqta/logs/PID.log`.

## Report a problem

Open an [issue](https://github.com/Alpi157/saqta/issues) with:

- the output of `saqta doctor` and `saqta stats`,
- the command and what Saqta printed,
- for a hold you think is wrong, `saqta show ID --json` with paths, names and
  secrets edited out.

Don't attach your store or files from it: it holds copies of your files,
secrets included. For a security problem, follow [SECURITY.md](../../SECURITY.md)
instead.
