# Deny Codex patches to protected paths

## Context

ADR 0008 let a patch to a protected path run and only journaled it. Codex skips
a new or changed hook until the person trusts it again, so one patch to
`.codex/hooks.json` would turn Saqta off for the next session, and one to
`.codex/config.toml` could drop the store from the sandbox's writable roots.

## Decision

The apply_patch PreToolUse hook denies a patch when any path it adds, updates,
deletes or moves to is protected, by `claude::hook::protected_target`, the Claude
Code guard's predicate. It prints only Codex's three documented deny fields,
because Codex's parser can reject unknown ones. A denied patch opens no command.

The hook reads headers at least as leniently as Codex's parser: it trims every
line and needs no envelope.

A path with `..` has two readings. Current Codex removes `..` by text, so
`link/../x` is `x`. Older Codex let the kernel resolve it, and the kernel follows
`link` first. Saqta can't tell which runs. It keeps both files, each once, and
denies the patch if either reading is protected, following symlinks in each. It
never records a path that neither reading names.

## Alternatives considered

Keep logging only: Saqta's hooks stay one patch from being skipped. Deny only
`.codex/hooks.json`: the writable roots stay open. Port Codex's parser line for
line: a later, more lenient Codex gets past it. Follow only current Codex: an
older one deletes a file Saqta never copied.

## Consequences

Not checked against a live Codex. If it rejected the output, it would run the
patch, as before. Header text in an update's context lines can name a file Codex
won't touch: that file gets an unneeded copy, or the patch is denied if the file
is protected.
