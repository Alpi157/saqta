# Undo closes a hold

## Context

`saqta undo N` on a held command reversed its other changes and left the hold open. Status, log and show still asked for a decision, and `saqta release N` then applied the held versions, deleting those files again. This refines 0031.

## Decision

- **A finished undo closes the command's open hold.** The person asked for the state before the command, and that is what they have. Release and dismiss refuse and say why.
- **The command's own `cmd/N/undone` is the record.** It appears in one atomic step when the undo finishes, so no crash can leave the undo and the hold apart. `holds/N/undone` already exists in every hold: it marks a finished automatic restore. Released and dismissed keep their own files and win over it.
- A dry run, a refusal or an unfinished undo closes nothing. While an undo is unfinished, release and dismiss refuse and name `saqta undo N --resume`.
- `saqta undo N --resume` that finishes an automatic restore is not an undo. The hold opens then.
- A release that began and didn't finish keeps its hold, because only `saqta release N` can finish it.
- Stats counts the outcome as undone. gc treats the hold like a dismissed one, and a background hold's notice no longer appears.

## Alternatives considered

- A separate marker in `holds/N`: a crash between two files needs repair, and it adds nothing the command's folder doesn't say.
- Marking the hold dismissed: stats and show would report a decision nobody made.

## Consequences

Holds that were undone under an older Saqta count as closed too. After a downgrade, an older Saqta can't read a `stats.json` that counts an undone hold: it sets the file aside and counts again.
