# Which git Saqta trusts

## Context

Saqta knew git only at `/usr/bin/git` and three other fixed paths. With Homebrew, Nix, conda, asdf, mise or a source build, R5 held the agent's own commits. Without a git in `/usr/bin`, no rule could ask git anything.

## Decision

- The fixed paths stay trusted. Saqta also trusts the first acceptable `git` on the supervisor's own PATH, read before the command starts. The agent's command line takes no part.
- Acceptable: a program named `git`, not writable by group or others, whose canonical path is outside the project and the store. An unacceptable one is passed over.
- Saqta runs that git once, from `/`, to learn the real program: while it waits for input, `/proc/PID/exe` shows what symlinks and shims led to. That program and `git` in its exec-path must be acceptable too. A shim may be a symlink to a program with another name, as with mise.
- The store caches the answer by the PATH entry's device, inode, size and mtime. A failure stands for an hour.
- `saqta doctor` asks again and explains.

## Alternatives considered

- Trust any program named git: the agent can write one.
- `--exec-path` alone: a relocated git names another install.

## Consequences

- A fake `git` in the project, or one chosen inside the agent's command, is never trusted.
- An agent that plants a fake `git` in a PATH folder outside the project is out of scope. Saqta is an undo layer, not a sandbox. That agent has the person's rights, and undo still has the copies.
- After a version change behind an unchanged shim, run `saqta doctor`.
- `saqta doctor` answers for the folder it runs in.
- Outside a repository, the current folder counts as the project. In `~`, a git under `~` isn't trusted.
