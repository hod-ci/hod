#!/bin/sh
# Prints the nextest filterset a run's tests are chosen with
# (design/testing.md, section 5): on a pull request, the tests of the
# crates it changes and of every crate that depends on them (rdeps); all()
# otherwise, and when it changes anything every crate builds from. Usage:
# cargo nextest run -E "$(sh .kiln/test-filter.sh)".
set -eu
base=${KILN_BASE_BRANCH:-}
# A job's checkout is its one commit (a depth-1 fetch): fetch the base
# branch, and the history the two share, when it isn't here.
if [ -n "$base" ] && ! git rev-parse --verify --quiet "$base^{commit}" >/dev/null; then
    refspec="+refs/heads/$base:refs/remotes/origin/$base"
    if git fetch --quiet --no-tags --unshallow origin "$refspec" >/dev/null 2>&1 ||
        git fetch --quiet --no-tags origin "$refspec" >/dev/null 2>&1; then
        base=origin/$base
    fi
fi
if [ -z "$base" ] || ! changed=$(git diff --name-only "$base...HEAD" 2>/dev/null); then
    echo 'all()'
    exit
fi
filter=
add() {
    case " $filter " in
    *"rdeps($1)"*) ;;
    *) filter="${filter:+$filter | }rdeps($1)" ;;
    esac
}
for f in $changed; do
    case "$f" in
    crates/*/*)
        crate=${f#crates/}
        add "${crate%%/*}"
        ;;
    # Docs that tests read: the runner's reference (kiln-runner), the docs
    # pages and the README, whose pipelines and generated CLI reference the
    # kiln crate checks, and the example components (kiln-pipeline).
    docs/content/reference/runner.md) add kiln-runner ;;
    docs/content/* | README.md) add kiln ;;
    docs/examples/*) add kiln-pipeline ;;
    # Other docs, design docs, research and the fuzz targets (fuzzed at
    # night) change no test.
    docs/* | design/* | *.md | LICENSE* | LICENSES/* | fuzz/*) ;;
    # The workspace, toolchain and test settings, protos, the API document,
    # the pipeline, the test services: everything.
    *)
        echo 'all()'
        exit
        ;;
    esac
done
echo "${filter:-none()}"
