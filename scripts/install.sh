#!/bin/sh
# Install Saqta for this user, or upgrade it in place:
#   curl -fsSL https://github.com/Alpi157/saqta/releases/download/vVERSION/install.sh | sh
# GitHub's releases/latest skips prereleases, so each release's copy of this
# script installs that release.
#
# Settings:
#   sh install.sh VERSION       another release; SAQTA_VERSION=VERSION does the same
#   SAQTA_INSTALL_DIR=FOLDER    install there instead of in ~/.local/bin
#   SAQTA_RELEASE_FROM=PLACE    take the release files from PLACE, a local folder
#                               or a base URL, instead of GitHub (tests, mirrors)
#
# Nothing outside the install folder changes, apart from what saqta doctor does:
# it creates Saqta's store folder. The script needs curl or wget, sha256sum and
# coreutils. main runs on the last line, so a download that was cut off runs
# nothing.
set -eu

# The release workflow writes the release's version here.
BUILT_IN=
RELEASES=https://github.com/Alpi157/saqta/releases/download

tmp=
staged=

say() { printf '%s\n' "$*"; }
refuse() {
    printf 'saqta install: %s\n' "$*" >&2
    exit 1
}
cleanup() {
    if [ -n "$staged" ]; then rm -f -- "$staged"; fi
    if [ -n "$tmp" ]; then
        rm -f -- "$tmp/saqta" "$tmp/SHA256SUMS" "$tmp/error"
        rmdir -- "$tmp" || :
    fi
}

# fetch NAME TARGET: one release file, from the release's folder or URL.
fetch() {
    case $from in
        http://* | https://*)
            if command -v curl >/dev/null 2>&1; then
                curl -fsSL --retry 2 -o "$2" "$from/$1"
            elif command -v wget >/dev/null 2>&1; then
                wget -q -O "$2" "$from/$1"
            else
                refuse "install curl or wget first; nothing was installed."
            fi
            ;;
        *) cp -- "$from/$1" "$2" ;;
    esac || refuse "can't get $1 from $from; nothing was installed."
}

# The checksum SHA256SUMS lists for NAME.
listed_checksum() {
    while read -r sum file; do
        if [ "$file" = "$1" ] || [ "$file" = "*$1" ]; then
            say "$sum"
            return 0
        fi
    done <"$tmp/SHA256SUMS"
    return 1
}

verify_checksum() {
    listed=$(listed_checksum "$1") ||
        refuse "SHA256SUMS doesn't list $1; nothing was installed."
    actual=$(sha256sum <"$tmp/saqta")
    [ "${actual%% *}" = "$listed" ] ||
        refuse "the downloaded $1 doesn't match its checksum in SHA256SUMS; nothing was installed."
}

# Run the downloaded binary once, before anything is installed.
verify_binary() {
    chmod 700 "$tmp/saqta"
    if ! found=$("$tmp/saqta" --version 2>"$tmp/error" </dev/null); then
        case $(cat "$tmp/error") in
            *GLIBC_*) refuse "Saqta needs Ubuntu 22.04 or newer; nothing was installed." ;;
            *) refuse "the downloaded saqta doesn't run on this machine ($(head -n 1 "$tmp/error")); nothing was installed." ;;
        esac
    fi
    [ "$found" = "saqta $version" ] ||
        refuse "the downloaded file says it is \"$found\", not saqta $version; nothing was installed."
}

# Write next to the old file and rename over it: a running Saqta keeps its own
# copy, and there is never a half-written saqta.
place() {
    if [ -d "$dest/saqta" ]; then
        refuse "$dest/saqta is a folder; nothing was installed."
    fi
    staged=$(mktemp "$dest/.saqta-new.XXXXXX") ||
        refuse "can't write to $dest; nothing was installed."
    { cp -- "$tmp/saqta" "$staged" && chmod 755 "$staged" && mv -f -T -- "$staged" "$dest/saqta"; } ||
        refuse "can't write to $dest; nothing was installed."
    staged=
}

# Whether a new login shell of this person reads a ~/.profile that adds
# ~/.local/bin, as Ubuntu's does.
profile_adds_it() {
    [ "$dest" = "${HOME:-}/.local/bin" ] && [ -r "$HOME/.profile" ] || return 1
    if [ -e "$HOME/.bash_profile" ] || [ -e "$HOME/.bash_login" ]; then return 1; fi
    case ${SHELL:-} in */zsh | */fish) return 1 ;; esac
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in *.local/bin*) return 0 ;; esac
    done <"$HOME/.profile"
    return 1
}

path_advice() {
    case ":${PATH:-}:" in
        *":$dest:"*) ;;
        *)
            say ""
            if profile_adds_it; then
                say "$dest isn't on this terminal's PATH. Open a new terminal: your ~/.profile adds it now that the folder exists."
            else
                case ${SHELL:-} in */zsh) rc='~/.zshrc' ;; *) rc='~/.bashrc' ;; esac
                say "$dest isn't on your PATH. Add this line to $rc, then open a new terminal:"
                say "  export PATH=\"$dest:\$PATH\""
            fi
            ;;
    esac
    first=$(command -v saqta || :)
    if [ -n "$first" ] && ! [ "$first" -ef "$dest/saqta" ]; then
        say ""
        say "Another saqta comes first on your PATH: $first"
        case $first in
            */.cargo/bin/saqta) say "Remove it with: cargo uninstall saqta" ;;
            *) say "Remove it, or put $dest before its folder on your PATH." ;;
        esac
        say "Then run saqta init again in each project you set up with it."
    fi
}

main() {
    version=${1:-${SAQTA_VERSION:-$BUILT_IN}}
    version=${version#v}
    [ -n "$version" ] ||
        refuse "this copy has no version built in; name one, for example: sh install.sh 0.1.0-alpha.1"
    system=$(uname -s)
    machine=$(uname -m)
    if [ "$system" != Linux ] || [ "$machine" != x86_64 ]; then
        refuse "Saqta runs on Linux x86_64 only, and this is $system $machine; nothing was installed."
    fi
    dest=${SAQTA_INSTALL_DIR:-}
    if [ -z "$dest" ]; then
        [ -n "${HOME:-}" ] || refuse "HOME isn't set; set it or SAQTA_INSTALL_DIR."
        dest=$HOME/.local/bin
    fi
    name=saqta-$version-x86_64-linux-gnu
    from=${SAQTA_RELEASE_FROM:-$RELEASES/v$version}

    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    tmp=$(mktemp -d) || refuse "can't make a temporary folder; nothing was installed."
    say "Getting saqta $version from $from"
    fetch SHA256SUMS "$tmp/SHA256SUMS"
    fetch "$name" "$tmp/saqta"
    verify_checksum "$name"
    verify_binary

    mkdir -p -- "$dest" || refuse "can't make $dest; nothing was installed."
    dest=$(cd -- "$dest" && pwd)
    old=$("$dest/saqta" --version 2>/dev/null </dev/null || :)
    old=${old#saqta }
    place
    if [ -n "$old" ] && [ "$old" != "$version" ]; then
        say "Upgraded $dest/saqta from $old to $version"
    else
        say "Installed $dest/saqta $version"
    fi
    path_advice

    say ""
    say "Checking this machine with saqta doctor:"
    healthy=yes
    (cd -- "${HOME:-$dest}" && "$dest/saqta" doctor </dev/null) || healthy=no
    say ""
    if [ "$healthy" = no ]; then
        say "Saqta is installed, but doctor found a problem. Fix the lines above that start with \"fail\" first."
    fi
    say "Next:"
    say "  1. cd into a project (in WSL, keep projects under ~, not /mnt/c)"
    say "  2. run: saqta init"
    say "  3. restart Claude Code there"
    say "  4. ask Claude to run saqta doctor"
    [ "$healthy" = yes ]
}

main "$@"
