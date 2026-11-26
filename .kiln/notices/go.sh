#!/bin/sh
# Writes the Go part of THIRD-PARTY-NOTICES.txt (.kiln/notices.sh) to the
# file given: the licence and notice files of the Go standard library and of
# every module compiled into the CEL checker module (celcheck/, built for
# wasip1, the way it is embedded in kiln and kiln-server). Needs Go and the
# modules downloaded; run from the repository root.
set -eu
out=${1:?usage: notices/go.sh <out>}

modules=$(cd celcheck && GOOS=wasip1 GOARCH=wasm go list -deps \
    -f '{{with .Module}}{{if not .Main}}{{.Path}} {{.Version}} {{.Dir}}{{end}}{{end}}' . | sort -u)

{
    echo "Go modules (the CEL checker, compiled into kiln and kiln-server)"
    echo "================================================================"
    echo
    echo "----------------------------------------------------------------------"
    echo "Go standard library $(cd celcheck && go env GOVERSION)  https://go.dev"
    echo
    cat "$(cd celcheck && go env GOROOT)/LICENSE"
    echo "$modules" | while read -r path version dir; do
        [ -n "$path" ] || continue
        echo
        echo "----------------------------------------------------------------------"
        echo "$path $version  https://pkg.go.dev/$path"
        found=
        for f in "$dir"/LICENSE* "$dir"/LICENCE* "$dir"/COPYING* "$dir"/NOTICE*; do
            [ -f "$f" ] || continue
            found=1
            echo
            cat "$f"
        done
        if [ -z "$found" ]; then
            echo "notices/go.sh: $path $version has no licence file in $dir" >&2
            exit 1
        fi
    done
} > "$out"
