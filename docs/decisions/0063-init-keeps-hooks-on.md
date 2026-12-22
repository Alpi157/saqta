# Init keeps Claude Code's hooks on

## Context

Hooks tell Saqta which commands are Claude's. With `"disableAllHooks": true` in the shared `.claude/settings.json` or the person's own file, no hook runs. Saqta then took Claude's commands for the person's and held nothing. Doctor said ok. Since 0059, git can change the shared file inside an agent's command. This extends 0028 and 0057.

## Decision

- Init writes `"disableAllHooks": false` into `settings.local.json`, which wins over both files. It is recorded, repaired, adopted and removed like Saqta's other entries. A setup without it is out of date.
- False that was there before init is the person's. Without a receipt it counts as Saqta's only beside an entry nobody else writes, like the deny rules.
- Init refuses true in `settings.local.json`. Over true in another file it goes on, and says that all hooks run here now.
- Doctor warns when `env` in a settings file sets `SAQTA_OFF` or `SAQTA_RULES` to the value that turns something off. It names the file whose value counts.

## Alternatives considered

- Refuse when another file turns hooks off. A person would have to change a setting for all their projects to use Saqta in one.
- Check the settings on every command. That costs time on each, and the person can't act on it there.
- Override `env` too. Turning Saqta off that way is a documented choice.

## Consequences

- People on alpha.1 and alpha.2 run init again in each project.
- `claude --settings` and managed settings win over this. With hooks off there, Claude's commands still count as the person's, and doctor can't tell.
- In a moved or copied project, uninstall also takes a false that the person wrote before the first init.
