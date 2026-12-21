# A glibc binary, installed by each release's own script

## Context

The alpha needs a one-line install on WSL's Ubuntu. The plan said a static musl binary.

## Decision

- Ship `x86_64-unknown-linux-gnu`, built on ubuntu-22.04. It runs with glibc 2.35 and newer, and it is the target CI tests. The release script refuses a binary that needs more.
- Musl waits for the launch. `src/sys` doesn't compile for it: libc hides `statx` there, and the types of ioctl requests and `statfs.f_type` differ. Its allocator is unmeasured under the supervisor.
- Each release carries the binary, `SHA256SUMS`, and an `install.sh` with that version built in. The install line names the version, because GitHub's `releases/latest` skips prereleases.
- The script checks the checksum and runs the binary once before it installs anything. It renames the file into `~/.local/bin`: no sudo, and an upgrade is one step.
- The checksum comes from the same release, so it catches a broken download, not a stolen account. The build provenance attestation covers that, for whoever runs `gh attestation verify`.
- Only a tag that equals the Cargo version, on a commit of main, publishes. Everything else is a dry run. Only the job that publishes can write to the repository, and only the attesting job can attest.

## Alternatives considered

- Musl now: it changes the seccomp layer just before the first users.
- `cargo install`: needs a Rust toolchain and minutes.
- A .deb: needs sudo.
- Verify the attestation in the script: needs `gh` and a login.

## Consequences

Ubuntu 20.04 isn't supported; the script says so. Every release needs a new install line, so the quick start names the version and a test compares it with Cargo's.
