#!/bin/sh
# Mutation testing (docs/design/testing.md, section 6) with the pinned
# cargo-mutants, configured in .cargo/mutants.toml. Arguments go to
# cargo mutants: --shard 0/4 (shards count from 0), or --in-diff FILE for a pull request's
# changes. The report is in mutants.out/ (missed.txt: mutants no test
# caught). Mutant copies of the tree go under target/, not /tmp, which is
# RAM on some machines.
set -eu
version=27.1.0
cd "$(dirname "$0")/.."
# cargo-mutants builds in a copy of the tree without target/, so a
# relative KILN_CELCHECK_WASM (relative to the workspace) would miss.
case ${KILN_CELCHECK_WASM:-/} in
/*) ;;
*) export KILN_CELCHECK_WASM="$PWD/$KILN_CELCHECK_WASM" ;;
esac
bin=tools/rust/bin
if ! "$bin/cargo-mutants" --version 2>/dev/null | grep -q "$version"; then
    cargo install --quiet --locked --root tools/rust --target-dir target/tools "cargo-mutants@$version"
fi
export PATH="$PWD/$bin:$PATH"
cargo nextest --version >/dev/null 2>&1 || sh .kiln/install-nextest.sh
mkdir -p target/mutants-tmp
TMPDIR=$PWD/target/mutants-tmp cargo mutants --no-shuffle "$@"
