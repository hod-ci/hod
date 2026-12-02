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
# hod-engine: step reason texts (components: copying, hashing, inputs,
# exports). hod-pipeline: compile diagnostics, and the component files
# behind them (Files::read, resolve).
limits='
hod-api 3
hod-cel 1
hod-client-ip 0
hod-engine 52
hod-executor 0
hod-forge 2
hod-git 0
hod-oci 0
hod-pipeline 15
hod-runner-proto 0
hod-server 55
hod-store 0
hod-tls 0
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
