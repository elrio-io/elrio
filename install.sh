#!/bin/sh
# Installs elrio on a Mac or Linux computer, or replaces it with the newest
# release:
#
#   curl -fsSL https://github.com/elrio-io/elrio/releases/latest/download/install.sh | sh
#
# It downloads one program, checks it against the release's checksums and
# puts it in ~/.local/bin. It needs no sudo and changes no other file.
#
#   ELRIO_VERSION=0.1.346     that release instead of the newest
#   ELRIO_INSTALL_DIR=<dir>   somewhere other than ~/.local/bin
#   ELRIO_RELEASES=<url>      releases kept somewhere else
set -eu

repo=elrio-io/elrio
releases=${ELRIO_RELEASES:-https://github.com/$repo/releases}
version=${ELRIO_VERSION:-}
dir=${ELRIO_INSTALL_DIR:-$HOME/.local/bin}

fail() {
    echo "error: $*" >&2
    exit 1
}

# The release's file for this computer.
program() {
    system=$(uname -s)
    machine=$(uname -m)
    # A terminal under Rosetta says x86_64 on an Apple Silicon Mac.
    if [ "$system" = Darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
        machine=arm64
    fi
    case "$system $machine" in
        "Darwin arm64") echo elrio-aarch64-apple-darwin ;;
        "Darwin x86_64") echo elrio-x86_64-apple-darwin ;;
        "Linux x86_64") echo elrio-x86_64-linux-musl ;;
        *) fail "there is no ready-made elrio for $system on $machine; build it from source: https://github.com/$repo" ;;
    esac
}

# Downloads the release's file $1 into $tmp.
fetch() {
    if [ -n "$version" ]; then
        from=$releases/download/v$version
    else
        from=$releases/latest/download
    fi
    curl -fsSL "$from/$1" -o "$tmp/$1" 2>/dev/null && return
    # While elrio's repository is private, only a GitHub login can read it.
    if [ -z "${ELRIO_RELEASES:-}" ] && command -v gh >/dev/null 2>&1; then
        gh release download ${version:+"v$version"} --repo "$repo" --pattern "$1" --dir "$tmp" && return
    fi
    fail "cannot download $from/$1"
}

checksum() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1"
    else
        shasum -a 256 "$1"
    fi | cut -d ' ' -f 1
}

# In a function, so that a download of this script cut short runs nothing.
main() {
    name=$(program)
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    echo "Downloading elrio…"
    fetch SHA256SUMS
    fetch "$name"
    want=$(awk -v name="$name" '$2 == name { print $1 }' "$tmp/SHA256SUMS")
    [ -n "$want" ] || fail "the release's checksums do not list $name"
    [ "$(checksum "$tmp/$name")" = "$want" ] ||
        fail "the download does not match the release's checksum, so it was not installed; try again"

    mkdir -p "$dir"
    chmod 755 "$tmp/$name"
    # Moved into place in one step, so a running elrio keeps its own copy.
    mv "$tmp/$name" "$dir/.elrio.new"
    mv "$dir/.elrio.new" "$dir/elrio"
    echo "Installed $("$dir/elrio" --version) in $dir."

    case ":$PATH:" in
        *":$dir:"*) ;;
        *)
            echo "$dir is not on your PATH yet. Add this line to ~/.zshrc or ~/.bashrc, then open a new terminal:"
            echo "  export PATH=\"$dir:\$PATH\""
            ;;
    esac
    command -v docker >/dev/null 2>&1 ||
        echo "elrio needs Docker, and it isn't installed: https://docs.docker.com/get-started/get-docker/"
}

main
