#!/usr/bin/env bash
# What .github/workflows/release.yml does, in one place that also runs and is
# tested outside CI (tests/install.rs).
#
#   scripts/release.sh version                 the version in Cargo.toml
#   scripts/release.sh check-tag TAG           refuse a tag that must not be published
#   scripts/release.sh check-glibc BINARY      refuse one that Ubuntu 22.04 can't run
#   scripts/release.sh package BINARY FOLDER   write the release files to a new folder
#   scripts/release.sh smoke FOLDER            try them in a scratch HOME and project
#   scripts/release.sh publish TAG FOLDER      create the GitHub release (needs gh)
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
  echo "::error::$*" >&2
  exit 1
}
version() {
  local version
  version=$(sed -n '/^\[package\]/,/^\[dependencies\]/s/^version = "\([0-9A-Za-z.-]*\)"$/\1/p' Cargo.toml)
  [[ -n $version ]] || fail 'Cargo.toml names no version'
  echo "$version"
}
name() { echo "saqta-$(version)-x86_64-linux-gnu"; }

check_tag() {
  local tag=$1 version
  version=$(version)
  [[ $tag == "v$version" ]] || fail "the tag is $tag, but Cargo.toml says $version: tag v$version instead"
  git --no-optional-locks merge-base --is-ancestor HEAD refs/remotes/origin/main ||
    fail "commit $(git --no-optional-locks rev-parse HEAD) is not on origin/main: merge it first"
}

# Ubuntu 22.04 has glibc 2.35, and install.sh promises that is enough.
check_glibc() {
  local newest
  newest=$(objdump -T "$1" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -n 1)
  [[ -n $newest ]] || fail "$1 names no glibc version"
  [[ $(printf '%s\n' "$newest" GLIBC_2.35 | sort -V | tail -n 1) == GLIBC_2.35 ]] ||
    fail "$1 needs $newest, newer than Ubuntu 22.04's GLIBC_2.35"
  echo "needs $newest"
}

package() {
  local binary=$1 folder=$2 version name
  version=$(version)
  name=$(name)
  [[ ! -e $folder ]] || fail "$folder already exists"
  mkdir -p "$folder"
  install -m 755 "$binary" "$folder/$name"
  sed "s/^BUILT_IN=\$/BUILT_IN=$version/" scripts/install.sh > "$folder/install.sh"
  grep -qx "BUILT_IN=$version" "$folder/install.sh" || fail 'scripts/install.sh has no BUILT_IN line'
  (cd "$folder" && sha256sum "$name" install.sh > SHA256SUMS)
}

smoke() {
  local folder binary scratch version id
  folder=$(cd "$1" && pwd)
  version=$(version)
  binary=$folder/$(name)
  mkdir -p target
  scratch=$(mktemp -d "$PWD/target/release-smoke.XXXXXX")
  mkdir "$scratch/home" "$scratch/home/project"
  # Nothing of the machine's own settings, store or Claude Code session.
  clean() { env -i PATH="$PATH" HOME="$scratch/home" TMPDIR="$scratch" "$@"; }

  echo "== saqta --version"
  [[ $(clean "$binary" --version) == "saqta $version" ]] || fail "the binary doesn't say saqta $version"
  cd "$scratch/home/project"
  echo "== saqta doctor"
  clean "$binary" doctor
  echo "== saqta exec, then saqta undo"
  printf 'before\n\x00\xff' > file
  cp file ../expected
  clean "$binary" exec -c 'echo after > file; echo new > other'
  [[ $(cat file) == after && -e other ]] || fail 'saqta exec did not run the command'
  # Not always command 1: in a container, doctor records one of its own.
  id=$(clean "$binary" log -n 1 --json | sed -n 's/^ *"id": \([0-9]*\),*$/\1/p')
  [[ -n $id ]] || fail 'saqta log --json names no command'
  clean "$binary" undo "$id"
  cmp file ../expected || fail 'saqta undo did not bring the file back'
  [[ ! -e other ]] || fail 'saqta undo left the new file'
  echo "== install.sh"
  clean SAQTA_RELEASE_FROM="$folder" sh "$folder/install.sh"
  cmp "$binary" "$scratch/home/.local/bin/saqta" || fail 'install.sh installed another file'
  cd "$folder"
  rm -rf -- "${scratch:?}"
  echo "smoke test passed: saqta $version"
}

publish() {
  local tag=$1 folder=$2 version name kind=()
  check_tag "$tag"
  version=$(version)
  name=$(name)
  (cd "$folder" && sha256sum --check --strict SHA256SUMS)
  # A tag like v0.1.0-alpha.1 is a prerelease.
  [[ $tag != *-* ]] || kind=(--prerelease)
  gh release create "$tag" --verify-tag --title "saqta $version" "${kind[@]}" --notes "Install or upgrade:

    curl -fsSL https://github.com/Alpi157/saqta/releases/download/$tag/install.sh | sh

Needs Ubuntu 22.04 or newer on x86_64, WSL2 included. Start with [the quick start](https://github.com/Alpi157/saqta/blob/$tag/docs/quick-start.md).

To check where the binary was built: \`gh attestation verify $name --repo Alpi157/saqta\`" \
    "$folder/$name" "$folder/SHA256SUMS" "$folder/install.sh"
}

case "${1:-} $#" in
  'version 1') version ;;
  'check-tag 2') check_tag "$2" ;;
  'check-glibc 2') check_glibc "$2" ;;
  'package 3') package "$2" "$3" ;;
  'smoke 2') smoke "$2" ;;
  'publish 3') publish "$2" "$3" ;;
  *)
    sed -n '5,10s/^# *//p' "$0" >&2
    exit 2
    ;;
esac
