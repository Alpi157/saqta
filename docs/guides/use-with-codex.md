# Use Saqta with Codex

Saqta protects Codex projects through Codex's project hooks. It works, but the
alpha is tested mostly with Claude Code, and the parts marked below haven't
been checked against a live Codex yet.

## Set up a project

Run this in the project's git repository, in your own terminal, not inside
Codex:

```console
$ saqta init --codex
Updated /home/you/shop/.codex/hooks.json
Updated /home/you/shop/.codex/config.toml
Updated /home/you/shop/.git/info/exclude
Recorded project /home/you/shop
Open Codex in this project, type /hooks, and trust the three saqta hooks. Then run `saqta doctor` through Codex to check that protection works inside the sandbox.
```

Then do what the last line says: open Codex in the project, type `/hooks`,
trust the three `saqta` hooks, and ask Codex to run `saqta doctor`. Look for:

```text
ok: inside Codex sandbox: capture works
```

Init refuses the same folders as for Claude Code: one outside a git
repository, and one on another filesystem than Saqta's store. See
[Set up a project](set-up-a-project.md#what-init-refuses).

## What init changes

- `.codex/hooks.json` gets three hooks, each running `saqta hook codex`: one
  before every Bash command, one before every `apply_patch` and one after it.
- `.codex/config.toml` gets Saqta's store in
  `sandbox_workspace_write.writable_roots`, so Saqta can keep versions from
  inside Codex's sandbox. It gives the agent's commands no other new
  permission and doesn't skip approvals.
- Both files are backed up first (`.saqta-backup`) and kept out of git with
  `.git/info/exclude`, unless git already tracks them.

## What is protected

- **Bash commands** run under Saqta, with your login shell if it is bash or
  zsh, else `/bin/bash`. Codex's sandbox and approvals still apply. The rules
  and holds work as with Claude Code.
- **Patches.** Before `apply_patch` runs, Saqta keeps a copy of each file the
  patch names, so you can undo the patch like a command. A patch that touches
  Saqta's store or settings, or your agent settings, is denied. Not yet checked
  against a live Codex: if Codex ignored the denial, the patch would run.
- **Nothing else.** Other Codex tools have no hook, so Saqta doesn't see them.

Run `saqta undo ID` in your own terminal, as with Claude Code. `saqta log` and
`saqta show ID` work there and in Codex's commands. See
[Undo a command](undo-a-command.md).

## Limits

- Inside the sandbox, Saqta often has to copy a deleted file instead of making
  a hard link. `saqta show` labels those `copied (cross-mount)`. Large files
  and special files can go unprotected; `saqta show` says which.
- Background jobs end when Codex's sandbox ends, as they do without Saqta.
  Stopping Codex may leave a command's processes running.
- The hooks run outside the sandbox, as you. If a hook fails, the tool runs as
  it would without Saqta, and the error goes to
  `~/.local/share/saqta/logs/hook.log`.
- If you move the `saqta` program, run `saqta uninstall --codex` and then
  `saqta init --codex`, and trust the new hooks in `/hooks`.

## Remove Saqta from a Codex project

```sh
saqta uninstall --codex
```

Without `--codex`, `saqta uninstall` removes both the Codex and the Claude Code
setup from the project. Files you haven't changed since init go back to their
exact bytes; otherwise only Saqta's entries come out.

Init doesn't repair a Codex setup. If you deleted the `.codex` files, cloned
the project again or want to move it, run `saqta uninstall --codex` in the
project first, then `saqta init --codex` where it is now. In a moved or copied
project, Saqta doesn't recognize its own Codex entries.

## Background

[Decision 0008](../decisions/0008-codex-integration.md) covers the hooks and
the sandbox, and [decision 0033](../decisions/0033-codex-patch-guard.md) the
patch guard.
