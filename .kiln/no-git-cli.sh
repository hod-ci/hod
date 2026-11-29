#!/bin/sh
# Kiln reads and fetches git through gitoxide (kiln-git), never the git
# binary (KIL-89, KIL-100): the image has no git, and developers' machines
# needn't either. Tests may still make fixtures with the git CLI.
set -eu
cd "$(dirname "$0")/.."
found=$(grep -rn --include='*.rs' 'Command::new("git")' crates/*/src \
    | grep -v -e '/tests\.rs:' -e '/tests/' -e '/testing\.rs:' -e '/testing/' || true)
if [ -n "$found" ]; then
    echo "$found"
    echo "the git binary is run outside tests; use kiln-git (gitoxide) instead"
    exit 1
fi
