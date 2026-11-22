#!/bin/sh
# Trims a cargo profile directory (target/debug or target/release) before
# the job's dependency cache saves it. Kiln's own crates are rebuilt on every
# run anyway (a fresh checkout gives them new mtimes), so the cache keeps
# only third-party crates. This is what Swatinem/rust-cache does.
set -eu
dir=${1:?usage: trim-target.sh <profile dir>}
[ -d "$dir" ] || exit 0
rm -rf "$dir/incremental" "$dir/kiln" "$dir/kiln-server" "$dir/examples"
rm -rf "$dir"/build/kiln-* "$dir"/.fingerprint/kiln-*
# Libraries and metadata of the workspace's crates (kiln, kiln_*), and test
# binaries: executables without an extension (it-*, cel-*, kiln-*). Third-
# party crates leave only .rlib, .rmeta, .so and .d files here.
find "$dir/deps" -maxdepth 1 -type f \( -name '*kiln*' -o \( -perm -u+x ! -name '*.*' \) \) -delete 2>/dev/null || true
du -sh "$dir" 2>/dev/null || true
