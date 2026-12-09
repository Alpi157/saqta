# Paths through /proc mean what the traced thread means

## Context

Saqta resolves paths in its own process with openat2 and RESOLVE_IN_ROOT.
There `/proc/self` names Saqta, and magic links (root, cwd, fd/N) fail with
EXDEV. So `truncate -s 0
/proc/self/fd/3` recorded nothing, `/proc/self/root/<file>` was "not
protected", and the deny floor saw neither file. The same held for
`/dev/fd/N` and `/dev/stdout`. Worker threads naming themselves through
`/proc/self/task/<tid>/comm` failed with ENOENT and showed as gaps (dogfood
session 2, commands 224 and 229).

## Decision

When a lookup fails with EXDEV or ENOENT, or lands in a procfs folder, Saqta
walks the path again one component at a time (`src/capture/procfs.rs`).
`self` becomes the traced thread's process and `thread-self` its task folder.
A magic link is opened, so Saqta reaches the object the kernel reaches. That
object is found again by name, checked by inode, then captured and checked
against the deny floor like any path. A link to a pipe, socket, terminal,
anonymous inode or unnamed file records nothing. An ENOENT path that never
reaches procfs keeps its original error.

This holds only when the thread shares Saqta's mount and PID namespaces.
Elsewhere the call stays "not protected", and Saqta refuses it if any reading
it can compute from the text falls under the deny floor.

Procfs is recognised by filesystem type, cached per mount; disk paths skip
the check.

## Alternatives considered

Rewrite path text (`/proc/self` to `/proc/<pid>`): magic links don't follow
text, and `/dev/fd` reaches procfs through a symlink. Read `/proc/<pid>/fd/N`
targets as text: a deleted or renamed file's text is wrong.

## Consequences

The walk costs a few system calls per component, only on procfs and missing
paths. Another namespace keeps its gap, now visible and refused at the floor.
Main had that hole too.
