#!/usr/bin/env bash
# Install the Rust toolchain that rust-toolchain.toml names, for the workflows,
# and fail if rustc is any other. To move to a new Rust, change that file only.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^channel = "\([0-9]*\.[0-9]*\.[0-9]*\)"$/\1/p' rust-toolchain.toml)
if [[ -z $version ]]; then
  echo '::error::rust-toolchain.toml names no exact version'
  exit 1
fi
rustup toolchain install "$version" --profile minimal --component rustfmt,clippy --no-self-update
actual=$(rustc --version)
echo "$actual"
if [[ $actual != "rustc $version "* ]]; then
  echo "::error::rust-toolchain.toml names $version, but rustc is: $actual"
  exit 1
fi
