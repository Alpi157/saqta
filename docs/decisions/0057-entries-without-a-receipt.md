# Init adopts its own entries when they have no receipt

## Context

Uninstall works from a receipt with each file's bytes before and after init. People move, copy, delete and clone projects. A moved or copied project held Saqta's entries without a receipt, so init recorded no change, and uninstall said "Removed" and left them. A fresh clone held none, and uninstall called that ambiguous.

## Decision

- **None left means nothing to remove.** The file isn't written. In `info/exclude` whole lines are compared. A line there twice is refused.
- **Init adopts.** Without a receipt, it takes Saqta's entries out of the current settings in memory. What stays is recorded as the bytes before Saqta. Then init goes on as always, with a repair if another binary wrote the entries.
- Saqta's entries: the prefix that names this store's script, exec-form hooks with the args `hook claude` that run a `saqta` or `saqta-*` binary or the one init used, and the deny rules init writes.
- **The general deny rules and the exclude line could be the person's own.** They count only beside an entry nobody else writes: the prefix, a hook, or the rule that names this store.
- Git worktrees share `info/exclude`. A line that another existing project's receipt covers isn't adopted.
- Uninstall completes receipts from an older Saqta the same way.

## Alternatives considered

- Follow the old receipt to the new path: a copy has no old path, and the receipt may be gone.
- Remove every entry that looks like Saqta's: that can take a person's rule.

## Consequences

A moved project's own settings may come back reformatted. If its settings file is gone too, the exclude line stays, and init says so. Codex isn't covered.
