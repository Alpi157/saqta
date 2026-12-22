# A project's settings only make the rules stricter

## Context

A project's `.saqta.toml` was read after the person's `config.toml` and overrode it. An agent or a cloned repository can write that file, so either could switch R1, R3 and R4 off. Only the nearest file was read. The file also moved the project's root, which decides R6, the rebuildable folder names and which git is trusted. This refines 0023, 0038 and 0054.

## Decision

- A limit in a project's file counts only when it is lower than the person's value, or than the default. `precious` adds patterns and still wins over the person's `precious_exclude`. `precious_exclude` there has no effect.
- Every `.saqta.toml` from the command's folder up to the repository's root applies, or up to the home folder outside a repository. The strictest value wins.
- The project is the nearest folder with `.git`, or else the command's folder. A settings file never changes that.
- A pattern with a slash matches from its file's folder. Outside the project it also matches from the home folder, as before.
- A setting without effect is skipped alone, and doctor names it. A broken file is ignored whole.
- The person's own file keeps full power.

## Alternatives considered

- Protect `.saqta.toml` with R0. A committed one would break `git pull`, as in 0059, and it wouldn't cover a cloned repository's file.
- Ask the person to trust each file. That is another prompt, for a rarely used file.

## Consequences

- There is no way to loosen a rule for one project.
- An agent can remove a stricter setting from a project's file. What the person relies on belongs in their own `config.toml`.
