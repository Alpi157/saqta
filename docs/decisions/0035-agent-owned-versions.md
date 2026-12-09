# Whose change is it: agent-owned versions

## Context

In dogfood session 2, command 214, the agent appended to a committed file and
then restored it with Git. R2 held the file as the person's work: Saqta only
counted files created by the same command as the agent's.

## Decision

Saqta asks whose version a command discarded. Agent commands are the
session's commands not typed by a person: Claude Bash and file calls, Codex
Bash with `--session`, and Codex patches. Two tests decide
(`src/classify/ownership.rs`).

Test 1, version chain: walk back from the discarded version through the
session's finished agent commands, each from the version it left to the one it
started with, through edits, creations and moves. The chain must end at an
absent file or content Git has. A gap record, an open file call, a missing kept
copy or a loop fails it.

Test 2, file lineage, for untracked files only: an agent command created the
file at a path that didn't exist, and no person command changed it since.

Tracked files use Test 1; untracked files pass with either. R2, R3, R4, the
R1 restore set and the kept notice use the answer; the live R1 breaker doesn't. `saqta show ID --json` lists each agent change with its test
and the commands it read.

## Alternatives considered

Trust the session alone: a person's dirty file, once edited by the agent,
would become the agent's. Hashing every version: too slow.

## Consequences

Unseen reads and copies count as the agent's. A person's editor edit
to an agent-created untracked file still passes Test 2. A same-size edit in
one clock tick looks unchanged. A whole-file rewrite over the person's
version counts as derived from it, so it holds. A new Claude Code session
starts a new scope.
