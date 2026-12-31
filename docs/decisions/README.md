# Design decisions

Each record explains one decision: the problem, what Saqta does, the
alternatives considered, and the consequences. Records are numbered in the
order they were made and never renumbered. A later record can refine an
earlier one. To add one, see [CONTRIBUTING.md](../../CONTRIBUTING.md#decision-records).

New to the design? Read [How Saqta works](../explanation/how-it-works.md)
first, then 0001, 0004, 0005, 0006 and 0023.

## Supervising commands and keeping versions

- [0001](0001-process-model.md) W, S and C lifetimes
- [0002](0002-fail-open.md) Fail open unless strict
- [0003](0003-unsafe-boundary.md) Unsafe syscall boundary
- [0004](0004-capture.md) Capture before continuing a syscall
- [0007](0007-bounded-parent-resolution-retry.md) Retry transient parent resolution without relaxing restrictions
- [0016](0016-bounded-task-context-cache.md) Cache task context behind explicit invalidation
- [0018](0018-linear-path-bookkeeping.md) Bound path bookkeeping and retain shared created aliases
- [0021](0021-key-filesystem-decisions-by-mount.md) Key filesystem decisions by pinned mount identity
- [0022](0022-retain-alias-repair-paths.md) Retain alias repair paths and record their parent changes
- [0025](0025-capture-growth-through-new-aliases.md) Capture growth through new aliases whose original name is gone
- [0036](0036-proc-links-and-the-deny-floor.md) Paths through /proc mean what the traced thread means
- [0037](0037-missing-path-proof.md) Proof that a lookup failed survives folders going away
- [0044](0044-alias-observations-carry-their-time.md) Alias observations carry their time
- [0053](0053-when-a-command-can-no-longer-run.md) When a command can no longer run

## The journal

- [0005](0005-journal.md) A per-command effect log with a rebuildable index
- [0011](0011-incremental-index.md) Import only changed command journals
- [0012](0012-unacknowledged-tail.md) Recover an unacknowledged trailing intent after supervisor death
- [0019](0019-batch-only-positive-outcomes.md) Batch positive outcomes without changing crash replay
- [0020](0020-write-one-notifications-effects-together.md) Write one notification's effect lines together
- [0042](0042-session-index.md) A per-session list of commands

## Undo

- [0006](0006-undo-safety.md) Check every conflict before restoring
- [0009](0009-resumable-undo.md) Resume undo from explicit steps
- [0013](0013-bulk-undo-checkpoints-and-diagnostics.md) Bulk undo checkpoints and timeout evidence
- [0015](0015-relocate-directory-observations.md) Preserve directory observations through reverse moves
- [0017](0017-append-plans-and-batched-checkpoints.md) Append undo plans and batch checkpoint replacement
- [0026](0026-inode-incarnation.md) Verify the incarnation of alias repair targets
- [0043](0043-force-undo-and-lost-growth-prefixes.md) --force undo leaves a replaced grown file and goes on
- [0045](0045-force-undo-and-moved-folders.md) --force undo and folders moved since
- [0046](0046-undo-follows-an-earlier-undos-moves.md) Undo follows the moves of an earlier command's undo
- [0047](0047-force-undo-keeps-changed-kept-copies.md) --force undo keeps a kept copy that changed
- [0052](0052-a-resume-plans-a-changed-unit-again.md) A resume plans a changed unit again
- [0070](0070-the-undo-log-holds-changes.md) The undo log holds only what changed
- [0071](0071-undo-syncs-in-groups.md) An undo syncs in groups
- [0073](0073-copies-within-the-store-have-no-marker.md) Copies within the store have no marker
- [0074](0074-what-counts-as-newer-work.md) What counts as newer work
- [0075](0075-undo-leaves-git-objects.md) Undo leaves git objects

## Rules and holds

- [0023](0023-rules-and-auto-restore.md) Apply automatic holds with the undo engine
- [0027](0027-temp-and-installed-settings.md) Classify system temp and scope the deny floor to installations
- [0031](0031-closing-a-hold.md) Closing a hold
- [0035](0035-agent-owned-versions.md) Whose change is it: agent-owned versions
- [0038](0038-tool-state-is-regenerable.md) Tool state in the home folder is regenerable, by one definition
- [0048](0048-a-hold-puts-back-the-held-file.md) A hold puts back the held file, not only the held name
- [0050](0050-saqtas-own-failures-after-a-command.md) Saqta's own failures after a command fail open
- [0054](0054-which-git-saqta-trusts.md) Which git Saqta trusts
- [0058](0058-undo-closes-a-hold.md) Undo closes a hold
- [0059](0059-git-updates-shared-agent-settings.md) Git updates the agent settings a team shares
- [0060](0060-project-settings-only-tighten.md) A project's settings only make the rules stricter
- [0061](0061-git-decides-in-named-folders.md) Git decides what is rebuilt in folders like dist
- [0062](0062-reading-the-store-inside-a-command.md) show, log and status work inside an agent's command
- [0064](0064-the-first-name-counts.md) A moved file is judged by its first name
- [0065](0065-a-database-is-one-set.md) A SQLite database is one set of files
- [0066](0066-one-changed-path-does-not-stop-a-restore.md) One changed path does not stop a restore
- [0067](0067-one-bad-kept-version-costs-one-entry.md) One bad kept version costs one entry
- [0068](0068-a-path-that-changes-during-a-restore.md) A path that changes during a restore is left out
- [0069](0069-a-folder-made-again-stays.md) A folder made again stays where it is
- [0076](0076-a-hold-puts-the-original-of-a-copy-back.md) A hold puts the original of a copy back
- [0072](0072-notices-have-a-list.md) A list of the notices still to give

## Claude Code

- [0028](0028-claude-code-integration.md) Claude Code through a shell prefix and exec-form hooks
- [0029](0029-reading-claude-code-invocations.md) Reading Claude Code's invocation and markers
- [0030](0030-calls-that-never-ran.md) Calls that never ran
- [0032](0032-claude-code-file-tools.md) Claude Code's file tools
- [0063](0063-init-keeps-hooks-on.md) Init keeps Claude Code's hooks on

## Codex

- [0008](0008-codex-integration.md) Codex project hooks and namespace lifetime
- [0033](0033-codex-patch-guard.md) Deny Codex patches to protected paths

## Retention and cleanup

- [0010](0010-retention.md) Retain recent work and label collected content
- [0039](0039-collection-after-agent-commands.md) Start collection after agent commands
- [0040](0040-temp-rotation.md) Expire temp copies of agent-created files early
- [0041](0041-changed-preimage-keeps-its-group.md) A changed pre-image keeps only its group
- [0051](0051-store-wide-passes-and-visible-deferral.md) Store-wide passes go on, and deferral is visible
- [0056](0056-lifetime-counts.md) Stats count a command when gc deletes it

## Testing

- [0014](0014-artifact-provenance-and-fault-readiness.md) Validate test builds and synchronize fault injection
- [0024](0024-ci-keeps-test-evidence.md) CI keeps test evidence
- [0034](0034-design-models-in-ci.md) Design models in the repository, checked in CI
- [0049](0049-ordinary-runs-replay-a-fixed-seed.md) Ordinary harness runs replay a fixed seed

## Install and release

- [0055](0055-release-and-install.md) A glibc binary, installed by each release's own script
- [0057](0057-entries-without-a-receipt.md) Init adopts its own entries when they have no receipt
