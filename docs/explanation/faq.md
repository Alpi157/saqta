# FAQ

## Why not just use git?

Use git too. But git keeps only what you committed. It doesn't have your
uncommitted edits, untracked files, `.env`, local databases, or anything
outside the repository, and a command can delete `.git` itself. Those are
exactly what agents' commands tend to destroy. Saqta keeps them, and asks git
what it still has before deciding whether to put files back.

## Doesn't Claude Code already have checkpoints?

It does, for edits Claude makes with its file tools. Claude Code's own
documentation says
[a file changed only by a shell command isn't tracked](https://code.claude.com/docs/en/checkpointing):
`rm`, `mv`, `git checkout`, a script, an installer. Saqta records those, and
Claude's file edits too, so `saqta undo` covers both.

## Is Saqta a sandbox?

No. A sandbox limits what a command can do. Saqta lets commands run normally,
on your real files, and makes each one undoable afterward. Tools like
[try](https://github.com/binpash/try) run a command in an overlay and let you
commit the result; sandboxes confine a command, and some can roll back.
Saqta's bet is that an agent works best with nothing in its way, as long as
every mistake can be reversed, and the worst ones are reversed right away. See
[Safety and limits](safety-and-limits.md).

## Would Saqta have saved the files in those stories?

We checked each report the README links, and the best-known others. Saqta
runs on Linux and WSL2 only, so for some the honest answer is no.

| Report | Would Saqta have helped? |
| --- | --- |
| [claude-code#75859](https://github.com/anthropics/claude-code/issues/75859): `rm -rf "$HOME"` after `HOME` was set in an earlier command | Yes. We replayed it: Saqta stopped the command once it had deleted more than 20 files from Documents, and every file came back byte for byte. |
| [claude-code#93099](https://github.com/anthropics/claude-code/issues/93099): `rm -rf "$HOME"` during test cleanup, 57,235 files | Yes, the same way. |
| [claude-code#16098](https://github.com/anthropics/claude-code/issues/16098): `git checkout -- .` threw away a day of work | Yes. Saqta puts back uncommitted edits that git doesn't have (rule R2). |
| [claude-code#10077](https://github.com/anthropics/claude-code/issues/10077): a home folder wiped on WSL2 | Probably. The report doesn't say which command ran. A recursive delete of a home folder is stopped like the one above. |
| [Claude Code's `rm -rf tests/ patches/ plan/ ~/`](https://simonwillison.net/2025/Dec/9/claude/) on a Mac | Not on a Mac. We replayed it on Linux: Saqta stopped it and put back everything git couldn't. Three test files git still had stayed deleted until `saqta undo`. |
| [Gemini CLI's moves into a folder that was never made](https://anuraag2601.github.io/gemini_cli_disaster.html), on Windows | Not on Windows. On Linux, Saqta keeps each file a move replaces, so undo brings them all back. |
| [Antigravity's `rmdir /s /q d:`](https://www.theregister.com/2025/12/01/google_antigravity_wipes_d_drive/), on Windows | No. Saqta doesn't run on Windows, and in WSL it doesn't protect the Windows drives. |
| [Replit's agent deleting a production database](https://www.theregister.com/2025/07/21/replit_saastr_vibe_coding_incident/) | No. The database lived on a server, outside any machine Saqta runs on. |

## Does it slow my agent down?

Usually not so you'd notice. Reads, and writes to files that are already open,
pass straight through. A call that could destroy data waits while Saqta keeps
the old version: a rename over a file took about 25 µs more on a Ryzen 9 9900X,
and a change in place takes as long as copying the file. Details in
[How Saqta works](how-it-works.md#speed).

## Does Saqta send my data anywhere?

No. Everything stays on your machine. `saqta stats` prints counts you can
choose to share, with no paths, names or command text.

## Can the agent turn Saqta off?

Not by accident, and not with ordinary commands. Saqta refuses changes to its
store, its settings and the agent settings that set it up, and only a person in
a terminal can release or dismiss a hold. The `env` in Claude Code's settings
can, also in the file your team shares, and `saqta doctor` then warns. So can a
program built to get around Saqta. See
[Safety and limits](safety-and-limits.md#what-can-still-turn-saqta-off).

## Which agents does it work with?

Claude Code, set up with `saqta init`, is what the alpha is tested with. Codex
works through its project hooks: see [Use Saqta with Codex](../guides/use-with-codex.md).
Any other tool can run a command under Saqta with `saqta exec`. Support for
more agents, such as Hermes, is planned.

## Does it work on macOS or Windows?

Not yet. Saqta needs Linux's seccomp user notifications. On Windows, use it in
WSL2, with your projects in your Linux home folder.

## How much disk space does it use?

Usually little. Deleted and replaced files are kept as hard links, so they use
the space the file already used, until cleanup removes them. Copies are made
only before in-place changes. Versions are kept for 7 days, and once a day
cleanup brings the store back under 5 GB. `saqta status` shows its size. See
[where Saqta keeps things](../reference/files.md).

## What does exit code 77 mean?

Saqta stopped the command or put files back after it, and the agent should ask
you. See [When Saqta holds a command](../guides/when-saqta-holds-a-command.md).

## What does "Saqta" mean?

"Keep, preserve" in Kazakh.
