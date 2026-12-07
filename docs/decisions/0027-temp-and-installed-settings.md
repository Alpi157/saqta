# Classify system temp and scope the deny floor to installations

## Context

Pytest cleanup triggered R4 on SQLite files in an old test run's temporary
directory. An offline uv build hit R0 while copying project settings into its
build cache. Saqta needs to retain a file an agent moves into temp and protect
the settings that enable Saqta in each installed project.

## Decision

Treat captured paths under the canonical system `/tmp` as regenerable when that
directory is on a disk filesystem. Keep their pre-images for undo, make them
eligible for the first GC pass, and exclude them from R1 through R6. Keep
skipping tmpfs, including a tmpfs `/tmp`. Capturing there would make every temp
file a cross-mount copy, and a move into a tmpfs `/tmp` crosses devices, so it
unlinks the originals where Saqta already captures them.

Scope the agent settings deny floor to the user's home and project roots in
the installation registry written by `saqta init`. Protect the settings
directories and their ancestors from operations that would move the installed
settings out of place. Keep protecting the Saqta configuration and store.
An unreadable registry retains the broad settings-file protection.

## Alternatives considered

Skipping temp capture on a disk filesystem would lose the undo pre-image for
project files renamed there. Including `/var/tmp` would cover files intended to survive reboots.
`$TMPDIR` can designate any directory and is set by the caller.
Matching settings by filename alone blocks package builds. Scoping protection
to the current working directory would let a command in a different project
edit an installed project's hooks.

## Consequences

Temp content consumes space until retention runs. Cache copies can be built
and edited. Installed hooks and the registry remain protected during supervised
commands.
