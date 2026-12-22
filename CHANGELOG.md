# Changelog

Notable changes to Saqta. Versions follow [Semantic Versioning](https://semver.org);
alpha releases may change behavior between versions.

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
