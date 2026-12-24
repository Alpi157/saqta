# Where Saqta keeps things

Everything Saqta keeps stays on your machine. Nothing is sent anywhere.

## On your machine

| Path | What it is |
| --- | --- |
| `~/.local/bin/saqta` | The program. |
| `~/.local/share/saqta/` | The store: kept versions and the record of every command. Set `SAQTA_HOME` or `XDG_DATA_HOME` to move it. |
| `~/.config/saqta/config.toml` | Your settings, if you make the file. See [configuration](configuration.md). |

## In each project you set up

| Path | What it is |
| --- | --- |
| `.claude/settings.local.json` | Saqta's Claude Code settings, next to yours. See [Claude Code](claude-code.md). |
| `.codex/hooks.json`, `.codex/config.toml` | Saqta's Codex hooks and sandbox setting, if you ran `saqta init --codex`. |
| `.git/info/exclude` | One line per file above, so git ignores them. Files git already tracks are left out. |
| `FILE.saqta-backup` | A copy of each of those files from before Saqta first changed it. |
| `.saqta.toml` | Stricter settings for this project, if someone made the file. A subfolder can have one too. |

`saqta uninstall` puts those files back as they were, or takes only Saqta's
entries out if you changed them since. The backups stay.

## Inside the store

| Path | What it is |
| --- | --- |
| `cmd/ID/` | One folder per command: what it ran, every change it made, in order, and how it ended. |
| `q/main/` | The kept versions, as hard links and copies. Also the undo folders, `undo-ID-...`, with what each undo moved aside, listed in their `recovery.log`. |
| `holds/ID/` | The versions held back when Saqta put files back after command ID. |
| `journal.db` | An index of the commands, for `log` and `status`. Saqta can rebuild it from `cmd/`. |
| `sessions/` | Which commands belong to which agent session. |
| `notices/` | For each session, what its next command still has to tell the agent about background jobs. |
| `bin/claude-shell` | The script Claude Code runs commands through. |
| `claude-installs.json`, `codex-installs.json`, `projects` | The projects Saqta set up, and the original bytes of each file it changed there. |
| `stats.json` | The counts that `saqta stats` prints. |
| `git-trust.json` | Which git Saqta trusts, per project. |
| `logs/hook.log` | Hook errors, and Claude commands Saqta couldn't recognize. |
| `logs/PID.log` | A supervisor's log, only with `SAQTA_DEBUG=1`. |

Other files are Saqta's own bookkeeping: locks, counters and the state of
undos and cleanup. Don't change anything in the store by hand. Use
`saqta gc` to make room, and `saqta uninstall --all` before you delete the
whole store.

The store and everything in it can be read only by you. It holds copies of
your files, secrets included, so don't share it or attach files from it to a
bug report. `saqta stats` gives counts you can share instead.

## How long versions are kept

Saqta cleans up the store by itself, at most once a day. It removes:

1. copies of [files that tools rebuild](rules.md#changes-the-rules-never-hold),
   such as `node_modules` and build output that git doesn't track, after one
   day,
2. commands older than 7 days, with their kept versions,
3. the oldest commands, until the store is under 5 GB.

Copies of files that an agent's command made in `/tmp` can go sooner, once a
later command changes files there. They show as `expired early (temp rotation)`.

It always keeps the newest three commands, commands that may still be running,
open holds and unfinished undos. When only some of a command's versions are
gone, `saqta show` and `saqta undo` label them `expired (collected by gc)`, and
undo puts back everything else. A command that is removed is gone from `saqta log`
too.

`saqta status` shows the store's size and when cleanup last ran.
`saqta gc --dry-run` shows what cleanup would remove now, and `saqta gc` runs
it, with other limits if you like. See [commands](commands.md#saqta-gc).

## Disk space

A hard link costs no extra space while the file exists. Once the command
deletes or replaces the file, its old content stays on disk until cleanup
removes the kept version. A copy, made before an in-place change, takes the
file's size right away. The store counts each file once, however many names it
has.

## Background

How retention works: [decision 0010](../decisions/0010-retention.md),
[0039](../decisions/0039-collection-after-agent-commands.md) and
[0040](../decisions/0040-temp-rotation.md).
