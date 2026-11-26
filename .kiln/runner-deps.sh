#!/bin/sh
# Fails if kiln-runner links wasmtime, the CEL checker's runtime: jobs arrive
# compiled, so the runner only evaluates expressions (kiln-cel without its
# `check` feature). `just runner-deps`, and the pipeline's lint job.
set -eu
# The whole tree, then a search: `cargo tree -i wasmtime` fails when
# wasmtime is absent and when it is there twice, so its failure says nothing.
# A failing `cargo tree` fails the check.
tree=$(cargo tree --quiet -p kiln-runner -e normal --prefix none --format '{p}')
found=$(printf '%s\n' "$tree" | grep '^wasmtime ' | sort -u || true)
if [ -n "$found" ]; then
    echo "kiln-runner links wasmtime; take kiln-pipeline and kiln-cel without default features:" >&2
    echo "$found" >&2
    exit 1
fi
