#!/bin/sh
# Errors in the library crates are types, not strings (CONTRIBUTING.md,
# "Errors"): fail if a crate has more `Result<_, String>` signatures or
# `map_err(|e| format!(...))` calls than it had when the rule came in.
# The ones left are messages for people (a reason text, a CEL diagnostic,
# a config error at startup); lower a crate's number when you remove some.
# With --counts, prints each crate's count instead.
set -eu
cd "$(dirname "$0")/.."

# crate  allowed
# kiln-engine: step reason texts (components: copying, hashing, inputs,
# exports). kiln-pipeline: compile diagnostics, and the component files
# behind them (Files::read, resolve).
limits='
kiln-api 3
kiln-cel 1
kiln-engine 52
kiln-executor 0
kiln-forge 2
kiln-git 0
kiln-oci 0
kiln-pipeline 15
kiln-runner-proto 0
kiln-server 55
kiln-store 0
kiln-tls 0
'

count() {
    find "crates/$1/src" -name '*.rs' \
        -not -path '*/gen/*' -not -path '*/connect/*' \
        -not -name tests.rs -not -name testing.rs -not -path '*/testing/*' \
        -exec cat {} + |
        grep -cE 'Result<[^;{]*, String>|map_err\(\|[a-z_]+\| format!' || true
}

failed=0
echo "$limits" | while read -r crate allowed; do
    [ -n "$crate" ] || continue
    n=$(count "$crate")
    if [ "${1:-}" = --counts ]; then
        echo "$crate $n"
    elif [ "$n" -gt "$allowed" ]; then
        echo "$crate: $n string errors, $allowed allowed: use an error type (CONTRIBUTING.md, \"Errors\")" >&2
        exit 1
    fi
done || failed=1
exit "$failed"
