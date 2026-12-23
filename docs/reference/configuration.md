# Configuration

Saqta works without any configuration. You can change its limits and file
patterns in two files, and a few things with environment variables.

## Settings files

| File | Applies to |
| --- | --- |
| `~/.config/saqta/config.toml` | Every project. This is your own file: it can make the rules looser or stricter. Saqta reads it there even if you set `XDG_CONFIG_HOME`. |
| `.saqta.toml` in a project | That project. It can only make the rules stricter. |

Edit your own file yourself, in your own terminal: an agent's command can't
change your Saqta settings folder ([R0](rules.md#r0-saqtas-own-files)).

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

Patterns use `*` and `?`. The defaults are `.env*`, `*.pem`, `*.key`, `id_*`,
`*.sqlite*`, `*.db` and `*.kdbx`. A pattern without a `/` matches the file
name. A pattern with a `/` matches the path from the project's root or, in a
`.saqta.toml`, from the folder that has the file. For files outside the
project, it matches from your home folder.

Your `precious_exclude` wins over the defaults and your own `precious`. A
project's `precious` wins over your `precious_exclude`.

A pattern that matches a SQLite database also covers the files beside it that
end in `-wal`, `-shm` and `-journal`, whatever the pattern looks like. So
`dev.db-wal` is precious by default, and `precious_exclude = ["*.db"]` excludes
`dev.db-wal` too. See [SQLite databases](rules.md#sqlite-databases).

### What a project's file can do

An agent, or whoever wrote a repository you clone, can write a `.saqta.toml`.
So it can add protection and never take any away:

- A limit counts only when it is lower than yours, or than the default if you
  set none.
- `precious` adds patterns.
- `precious_exclude` and `release_without_terminal` have no effect.

Saqta skips a setting without effect and uses the rest of the file. To make a
rule looser, set it in your own `config.toml`, for all your projects. There is
no way to do that for one project.

Every `.saqta.toml` counts, from the folder the command starts in up to the
project's root, and the strictest value wins. The root is the nearest folder
with `.git`. Outside a repository, the project is the folder the command starts
in, and Saqta looks for files up to your home folder. A `.saqta.toml` never
changes which folder is the project.

An agent can also delete a line from a project's file. Put what you rely on in
your own `config.toml`.

### Release without a terminal

`release_without_terminal = true` is for a devcontainer, where you have no
terminal to run release from. Release and dismiss still refuse inside an
agent's command.

### Check your settings

A settings file must be a regular file of at most 64 KiB. If one can't be read
or has a wrong value, such as `max_files = "500"` in quotes, Saqta ignores that
whole file and uses the others and the defaults.

After you change one, run `saqta doctor` in the folder you work in. Its
`settings` line names the files Saqta uses:

```text
ok: settings: from /home/you/.config/saqta/config.toml, /home/you/project/.saqta.toml and /home/you/project/src/.saqta.toml
```

It warns about a file it ignores, a setting it doesn't know, and a setting that
has no effect in a project's file:

```text
warn: settings: max_files in /home/you/project/.saqta.toml has no effect: a project's file can only lower a limit, and this one is already 200; to raise it, set it in your own config.toml
```

## Environment variables

Set these in the environment you start the agent from, or for one command.
Claude Code also passes on the `env` of its settings files, so `SAQTA_OFF` and
`SAQTA_RULES` work there too. `saqta doctor` warns when they do.

| Variable | Effect |
| --- | --- |
| `SAQTA_HOME` | Where the store lives. Default: `$XDG_DATA_HOME/saqta`, or `~/.local/share/saqta`. Keep it on the same filesystem as your projects. |
| `SAQTA_MAX_COPY` | The largest file, in bytes, that Saqta copies before an in-place change. Default: 268435456 (256 MiB). Hard links, for deletes and replacements, have no limit. |
| `SAQTA_STRICT=1` | When Saqta can't supervise a command, refuse it with exit code 125 instead of running it without protection. |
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

The install script takes a version, as in `sh install.sh 0.1.0-alpha.3` or
`SAQTA_VERSION=0.1.0-alpha.3`, and `SAQTA_INSTALL_DIR=FOLDER` installs
somewhere other than `~/.local/bin`.
