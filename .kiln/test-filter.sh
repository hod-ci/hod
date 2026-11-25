#!/bin/sh
# Prints the nextest filterset a run's tests are chosen with
# (docs/design/testing.md, section 5): on a pull request, the tests of the
# crates it changes and of every crate that depends on them (rdeps); all()
# otherwise, and when it changes anything every crate builds from. Usage:
# cargo nextest run -E "$(sh .kiln/test-filter.sh)".
set -eu
base=${KILN_BASE_BRANCH:-}
if [ -z "$base" ] || ! changed=$(git diff --name-only "$base...HEAD" 2>/dev/null); then
    echo 'all()'
    exit
fi
filter=
for f in $changed; do
    case "$f" in
    crates/*/*)
        crate=${f#crates/}
        crate=${crate%%/*}
        case " $filter " in
        *"rdeps($crate)"*) ;;
        *) filter="${filter:+$filter | }rdeps($crate)" ;;
        esac
        ;;
    # Docs, research, the README and the fuzz targets (fuzzed at night)
    # change no test.
    docs/* | *.md | LICENSE* | LICENSES/* | fuzz/*) ;;
    # The workspace, toolchain and test settings, protos, the API document,
    # the pipeline, the test services: everything.
    *)
        echo 'all()'
        exit
        ;;
    esac
done
echo "${filter:-none()}"
