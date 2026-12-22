# Git updates the agent settings a team shares

## Context

Teams commit `.claude/settings.json`. R0 looked only at the path, so it refused git's own update of that file: `git pull`, merge, rebase, reset and stash failed halfway. This refines 0027 and uses the trust of 0054.

## Decision

A change that R0 would refuse is allowed when all of these hold:

- The caller is a git that Saqta trusts. A hook that git starts is not git.
- The file is `.claude/settings*.json` but not `settings.local.json`, or a Codex settings file in a project not recorded as set up for Codex. Never in the home folder.
- Nothing is at the path, git's index names it at that moment, or git made it earlier in the same command.
- Every name the call reaches it by qualifies, as text and resolved.

Git may also make a missing `.claude` or `.codex` as a real folder, and remove an empty one. Without an answer from git, or with an unreadable registry, the call stays refused. An allowed change is captured, undoable and checked by R1 to R7. Only a call that R0 would refuse asks. The trusted git is settled before every command, because R0 also covers commands without the rules.

## Alternatives considered

- Trust git with every settings file: `git clean` would delete a person's untracked settings.
- Use the first index seen: a rebase adds the file, then changes it.

## Consequences

- An agent can change the shared file through git, as with `git apply`. Saqta's setup isn't there, `settings.local.json` has precedence, and Saqta is not a security boundary.
- Git can finish or abort a conflict there. Editing it is the person's job.
- `git clean -fdx` still leaves `settings.local.json` and exits with 1.
