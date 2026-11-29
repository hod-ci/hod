#!/bin/sh
# Writes THIRD-PARTY-NOTICES.txt: the licences and copyright notices of the
# third-party code compiled into Kiln's binaries, which those licences ask
# to ship with the binaries. Kiln's own licence is LICENSE, next to it.
#
#   notices.sh <out> <other-notices> <cargo-about args...>
#
# <other-notices> is the file notices/go.sh wrote (with the web UI's from
# ui/scripts/notices.mjs after it, for the image), or - for a binary
# without Go code (kiln-runner). The cargo-about arguments
# pick the crates: `-m crates/<package>/Cargo.toml` for the release archives
# (.kiln/dist.sh), `--workspace` for the image (Dockerfile). Needs
# cargo-about on PATH (notices/install-cargo-about.sh). Run from the
# repository root.
set -eu
usage="usage: notices.sh <out> <other-notices> <cargo-about args...>"
out=${1:?$usage}
other_notices=${2:?$usage}
shift 2
dir=$(dirname "$0")
rust=$(mktemp)
trap 'rm -f "$rust"' EXIT
cargo-about generate --locked --fail -c "$dir/about.toml" "$@" -o "$rust" "$dir/about.hbs"
{
    cat <<'HEADER'
Third-party notices for Kiln
============================

Kiln is licensed as LICENSE describes: the kiln command line and
kiln-runner under the Apache License 2.0, the server under the GNU AGPL,
version 3 only. Its source is at https://github.com/itayporezky/kiln.

Kiln's binaries include the third-party code listed below, under the
licences given with it.

HEADER
    cat "$rust"
    if [ "$other_notices" != - ]; then
        echo
        cat "$other_notices"
    fi
} > "$out"
