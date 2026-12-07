# dogfood-fixes: report

## What works now

Pytest-style cleanup under system temp finishes without a hold and can be undone.
A project file moved to temp and deleted comes back byte for byte.
An offline uv build can unpack copied settings. Registered hooks stay protected.
Failed missing-parent calls drop out of gap counts. Undo restores empty directories and symlinks.

## How it works

`paths::temp_root` resolves system `/tmp`. Tests use the debug-only
`SAQTA_TEST_TEMP_ROOT` setting and fixtures under `target/saqta-tests/`.
`Policy::regenerable` checks the resolved capture path. `Capture::capture`
skips breaker accounting for that class, and `classify` excludes it from
the hold selection. Superseded by Follow-up r1: capture retained pre-images
even on tmpfs under that root, but tmpfs is now skipped everywhere.
`gc::collect_content` gives eligible temp pre-images the same first-pass
priority as other regenerable content.

`codex::registered_projects` reads the installation receipts that `saqta init`
writes. `Capture::denied_path` applies R0 to agent settings at those project
roots and in the user's home. Editing a registered hook or its configuration
fails even when the command runs from a cache directory. Moving the settings
directory or the installed project is also blocked. The registration ledger
lives in the protected store, so a supervised shell cannot remove an
installation entry before editing its hooks. The unpacked copies are outside
those roots. An unreadable registry keeps the broader settings-file protection.
The supervisor opens the registry in nonblocking mode and requires a regular file.

When path resolution fails, `Capture::handle_targets` journals the requested
path before continuing. `MissingParent` in `src/capture/context.rs` watches
the first missing component and its directory ancestry. If it stays absent
until the thread's next notification or exit, `Capture::complete` records
a failed outcome. `saqta show`, `saqta log` and undo skip that failed gap.
A component that appears during the call keeps the risk visible, including
when it disappears again before observation.

The directory warnings came from plain `unlink` calls followed by successful
`rmdir` calls. Linux requires `rmdir` or `unlinkat` with `AT_REMOVEDIR`
to remove a directory. Saqta skips the plain directory unlink and records
the mode and timestamps on actual removal or rename-over. Undo recreates
the empty directory with those attributes. For pytest's `pytest-current`,
the journal shows an unlink followed by creation of the new symlink.
The old link needed cross-mount fallback after `linkat` returned `EXDEV`.
`Capture::copy_symlink` reads the target bytes from a pinned descriptor
and recreates the link in quarantine. Undo restores the link itself.

## Original dogfood evidence

Selected `saqta show` lines from the original journals. Spacing is compacted
and user-specific paths are redacted. Two spaces between the operation
and the first dash indicate the original empty path.

```text
58: /bin/bash -c .venv/bin/python -m pytest -q -ra (held) | 19035 effects, 13799 kept, 0 blocked, 498 not protected
automatic restore rule R4
   4  not protected  /tmp/pytest-of-<user>/pytest-current  -  -  only regular files can be copied
  16  not protected  -  -  No such file or directory (os error 2)

65: /bin/bash -c npm --prefix apps/play run build (finished) | 284 effects, 65 kept, 0 blocked, 4 not protected
   8  not protected  <project>/apps/play/dist/art  -  -  only regular files can be copied

84: /bin/bash -c env FLYBENCH_V2L_BROWSER_OUT=/tmp/flybench-d... (finished) | 480 effects, 1 kept, 0 blocked, 3 not protected
 431  not protected  /tmp/playwright-artifacts-<id>  -  -  only regular files can be copied

121: /bin/bash -c uv build --offline (finished) | 877 effects, 179 kept, 1 blocked, 2 not protected
 867  blocked  <home>/.cache/uv/sdists-v9/.tmp<id>/<package>/.codex/config.toml  -  -  deny floor: protected path

137: /bin/bash -c uv run --no-sync python -m pytest -q --baset... (finished) | 1252 effects, 51 kept, 0 blocked, 81 not protected
  80  not protected  -  -  No such file or directory (os error 2)
```

The archived hold plan for 58 lists 158 SQLite-pattern paths at their names
before the directory rename. The journal shows 158 matching deletes under
`garbage-*`. The regression uses the reported 10-file cleanup and sets the R1
file threshold to zero to exercise both rule exclusions.

I also ran `uv build --offline` on a dependency-free fixture whose source
distribution contains both settings directories. The installed binary returned
2 when uv unpacked `.codex/config.toml` into its cache. The fixed binary built
both the source distribution and wheel, with zero blocked operations and
zero gaps.

## Acceptance checklist

| # | Item | Result | Proven by |
| --- | --- | --- | --- |
| 1 | Temp SQLite cleanup avoids R1 and R4 and remains undoable | Pass | `pytest_garbage_cleanup_under_system_temp_causes_no_hold` |
| 2 | Temp move and delete restores project bytes | Pass | `moving_project_file_into_system_temp_then_deleting_it_undoes_exactly` |
| 3 | Temp pre-images collect before ordinary content | Pass | `system_temp_preimages_are_collected_before_ordinary_content` |
| 4 | Cache copy succeeds and installed settings stay protected | Pass | `cache_copy_succeeds_and_registered_project_settings_stay_protected`, offline uv fixture |
| 5 | Failed lookup records the requested path and no gap | Pass | `missing_parent_delete_and_create_are_failed_attempts` |
| 6 | Transient appearance of a missing parent keeps the gap visible | Pass | `missing_parent_observation_keeps_a_transient_race_visible` |
| 7 | Empty directory and symlink replacements undo without gaps | Pass | `directory_and_symlink_replacements_undo_without_capture_gaps`, `cross_mount_pytest_symlink_replacement_restores_target_bytes` |
| 8 | Invalid registry cannot stall supervisor startup | Pass | `nonregular_project_registry_keeps_the_deny_floor_without_blocking_supervision` |
| 9 | Format, Clippy and full suite | Pass | `cargo fmt --all`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` |
| 10 | 1,000-case harness | Pass | `SAQTA_HARNESS_CASES=1000 cargo test --locked --test harness` |
| 11 | Two four-CPU flake runs | Pass, zero failures | `scripts/flake-hunt.sh 2 --mode ci4` |

## Decisions

[0027: Classify system temp and scope the deny floor to installations](../docs/decisions/0027-temp-and-installed-settings.md)

Keep `/var/tmp` under ordinary rules because its contents can survive reboots.
Keep `$TMPDIR` under ordinary rules because callers can point it at arbitrary
directories, including project or user data.

## Measurements

Ubuntu 24.04.1 on WSL2, kernel `6.18.58.1-microsoft-standard-WSL2`,
AMD Ryzen 9 9900X, 24 logical CPUs. The full suite reported 266 passed
and one ignored inode-reuse stress test. The offline fixture used uv 0.12.13.
Superseded by Follow-up r1, which skips tmpfs: a separate tmpfs fixture
deleted one SQLite file with no hold and zero gaps, and the restored file
matched its original SHA-256 digest.
The final harness ran 1,000 inputs for each of its three properties and
finished in 709 seconds. The two four-CPU suite runs took 299 seconds total.
Those runs overlapped with the extended harness.

## Known gaps and risks

Seccomp provides a pre-call notification. Saqta uses filesystem evidence
and retains gaps when the watch cannot establish that the path stayed
missing. Older journals retain ambiguous rows from the original run.
The named regressions and offline build use isolated fixtures. The original
138-command session was inspected from its journals.

The existing Codex patch hook reports protected paths as capture gaps.
R0 denial applies to supervised shell system calls.

Existing machine-dependent checks printed skips for unavailable pytest and
pnpm, a direct tmpfs mount, bare i386 syscalls, a Unix socket fixture, and
an OverlayFS backing-device collision. The overlay, FIFO, and focused
cross-mount symlink tests ran.

## Questions for review

Is the boundary at system `/tmp` appropriate for the next dogfood session?

## Follow-up r1: tmpfs stays skipped

### What changed

`Capture::skip_filesystem` no longer makes an exception for tmpfs under the
temp root. It is now the free function `skip_filesystem(fs_type)` in
`src/capture.rs`, which returns `SKIPPED_FILESYSTEMS.contains(&fs_type)`,
the same rule as main. Nothing else read the `temp_root` field on `Capture`,
so it was removed. `temp_root` in `paths.rs`, `classify.rs`, `rules.rs` and
`gc.rs` is untouched. The mount cache still stores the filesystem type and
calls the free function.

This supersedes two sentences above: "Capture retains pre-images even on
tmpfs under that root" (How it works), and the tmpfs fixture in Measurements.
On a tmpfs `/tmp` that delete is now not captured at all.

### Why

On most Linux desktops `/tmp` is tmpfs, which is never the store's
filesystem. Every captured temp file would be a cross-mount copy instead of
a hard link, and one dogfood test run kept 13,799 temp files. It also adds
no protection. A move from the project into a tmpfs `/tmp` crosses devices,
so it is a copy then an unlink, and capture already keeps the originals at
their source. When `/tmp` is on the store's disk filesystem (WSL uses ext4),
the move is a plain rename. There the regenerable class still applies and
the later delete in `/tmp` is captured.

### Tests

New:
- `capture::tests::tmpfs_is_always_skipped` (unit, `src/capture.rs`).
- `capture::tests::disk_filesystems_are_not_skipped` (unit: ext4, btrfs, xfs).
- `tmpfs_under_system_temp_is_skipped` (`tests/capture.rs`, debug only).
  It mounts tmpfs as the fixture temp root inside a user and mount
  namespace, deletes a file there under `saqta exec`, and asserts the
  command has no effects. It skips when namespaces or the mount are
  unavailable. It ran here. With the old exception put back, it fails with a
  `copied (cross-mount)` delete effect.

Existing: `pytest_garbage_cleanup_under_system_temp_causes_no_hold`
(`tests/rules.rs`) already covers a disk filesystem under the fixture temp
root. Here that is ext4. It checks the deletes are regenerable with
quarantined pre-images, with `max_files = 0` and no hold, and that undo
restores the tree. No existing test expected tmpfs under the temp root to be
captured, so no test changed.

### Docs

README.md, docs/rules.md and docs/decisions/0027-temp-and-installed-settings.md
now say `/tmp` is captured as regenerable on a disk filesystem and tmpfs,
including a tmpfs `/tmp`, is skipped. The ADR gives the reason and stays
under 300 words (287).

### Results

Same machine, kernel `6.18.58.1-microsoft-standard-WSL2`.
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --all-targets --locked -- -D warnings`: clean.
- `cargo test --locked`: 269 passed, 0 failed, 1 ignored (the existing
  inode-reuse stress test). Skips printed: pytest, pnpm, the direct
  `mount` in `tmpfs_mount_is_skipped` (needs root), and the OverlayFS
  backing-device collision (twice).
