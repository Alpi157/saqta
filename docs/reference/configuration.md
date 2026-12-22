# Configuration

Saqta works without any configuration. You can change its limits and file
patterns in two files, and a few things with environment variables.

## Settings files

| File | Applies to |
| --- | --- |
| `~/.config/saqta/config.toml` | Every project. Saqta reads it there even if you set `XDG_CONFIG_HOME`. |
| `.saqta.toml` at a project's root | That project. Read after your own file, so it can change the same keys. |

Edit these yourself, in your own terminal: an agent's command can't change
your Saqta settings folder ([R0](rules.md#r0-saqtas-own-files)). A project's
`.saqta.toml` lives in the project, so check what a repository you clone puts
there.

Every key is optional:

```toml
max_files = 200
max_bytes = 1000000000
max_irreplaceable = 20
max_untracked = 2
precious = ["*.vault", "secrets/*.json"]
precious_exclude = [".env.example"]
```

| Key | Default | Meaning |
| --- | --- | --- |
| `max_files` | 200 | [R1](rules.md#r1-too-much-at-once) stops a command that destroys more files than this that git can't bring back. |
| `max_bytes` | 1000000000 | R1 stops a command that destroys more bytes than this. Each file counts once, however many names it has. |
| `max_irreplaceable` | 20 | R1 stops a command that destroys more files than this in [personal folders](rules.md#r6-personal-folders). |
| `max_untracked` | 2 | [R3](rules.md#r3-untracked-files) puts files back when a command deletes more untracked files than this. |
| `precious` | none | More file patterns for [R4](rules.md#r4-precious-files), added to the defaults. |
| `precious_exclude` | none | Patterns that are not precious, even if another pattern matches. |
| `release_without_terminal` | false | Allow `saqta release` and `saqta dismiss` without a terminal. Read from your own file only. |

A limit is passed only when the count is strictly greater.

Patterns use `*` and `?`. A pattern with a `/` matches the path from the
project root; any other pattern matches the file name. The defaults are
`.env*`, `*.pem`, `*.key`, `id_*`, `*.sqlite*`, `*.db` and `*.kdbx`. Saqta
reads your file, then the project's, and within each file, `precious` before
`precious_exclude`; when several patterns match a file, the last one read
decides.

`release_without_terminal = true` is for a devcontainer, where you have no
terminal to run release from. Release and dismiss still refuse inside an
agent's command.

A settings file must be a regular file of at most 64 KiB. If one can't be read
or has a wrong value, such as `max_files = "500"` in quotes, Saqta ignores that
whole file and uses the other file and the defaults. Run `saqta doctor` in the
project after you change one: its `settings` line names the files Saqta uses,
any file it ignores and why, and any setting it doesn't know.

## Environment variables

Set these in the environment you start the agent from, or for one command.

| Variable | Effect |
| --- | --- |
| `SAQTA_HOME` | Where the store lives. Default: `$XDG_DATA_HOME/saqta`, or `~/.local/share/saqta`. Keep it on the same filesystem as your projects. |
| `SAQTA_MAX_COPY` | The largest file, in bytes, that Saqta copies before an in-place change. Default: 268435456 (256 MiB). Hard links, for deletes and replacements, have no limit. |
| `SAQTA_STRICT=1` | When Saqta can't supervise a command, refuse it with exit code 125 instead of running it without protection. A read-only store is an exception: the command still runs, with a warning. |
| `SAQTA_RULES=off` | Turn off R1 to R7. Saqta still keeps versions for undo, and R0 still applies. |
| `SAQTA_OFF=1` | Turn Saqta off for an agent started with it: commands run directly, and Saqta's hooks do nothing. |
| `SAQTA_DEBUG=1` | Each supervisor writes a log to `logs/PID.log` in the store. |
| `SAQTA_NO_SYNC_WAKE=1` | Don't use the kernel's synchronous wake-up. Slower; for testing. |
| `SAQTA_FORCE_PROC_MEM=1` | Read command arguments the slower way, through `/proc`. For testing. |
| `XDG_DATA_HOME`, `XDG_CACHE_HOME` | The usual folders for the store and for caches that tools rebuild. |
| `XDG_CONFIG_HOME` | Saqta protects `$XDG_CONFIG_HOME/saqta` as well, but doesn't read settings from it. |
| `CLAUDE_CODE_SHELL`, `SHELL` | The shell for Claude Code's commands: the first that names bash or zsh, else `/bin/bash`. |

Saqta sets `SAQTA_SUPERVISED` inside supervised commands itself; don't set it.
Variables that start with `SAQTA_TEST_` work only in test builds.

## Install settings

The install script takes a version, as in `sh install.sh 0.1.0-alpha.1` or
`SAQTA_VERSION=0.1.0-alpha.1`, and `SAQTA_INSTALL_DIR=FOLDER` installs
somewhere other than `~/.local/bin`.
