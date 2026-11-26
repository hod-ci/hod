#!/bin/sh
# Fails if kiln-runner links wasmtime, the CEL checker's runtime: jobs arrive
# compiled, so the runner only evaluates expressions (kiln-cel without its
# `check` feature). `just runner-deps`, and the pipeline's lint job.
set -eu
found=$(cargo tree --quiet -p kiln-runner -e normal -i wasmtime 2>/dev/null || true)
if [ -n "$found" ]; then
    echo "kiln-runner links wasmtime; take kiln-pipeline and kiln-cel without default features:" >&2
    echo "$found" >&2
    exit 1
fi
