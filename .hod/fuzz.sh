#!/bin/sh
# Fuzzes every target in fuzz/ for SECONDS each (design/testing.md,
# section 6), or the targets named after it: .hod/fuzz.sh 600 [target...].
# Pins the nightly toolchain and cargo-fuzz; installs them when missing.
# A crash leaves its input in fuzz/artifacts/<target>/: turn it into a
# regression test, then fix it.
set -eu
nightly=nightly-2026-11-24
fuzz_version=0.13.2
seconds=${1:-60}
[ $# -gt 0 ] && shift
# A checker module from the pipeline's celcheck job, relative to the
# checkout: absolute, since the build runs from fuzz/.
case "${HOD_CELCHECK_WASM:-}" in
    /* | "") ;;
    *) HOD_CELCHECK_WASM="$PWD/$HOD_CELCHECK_WASM"; export HOD_CELCHECK_WASM ;;
esac
cd "$(dirname "$0")/../fuzz"
targets=${*:-webhook_parse webhook_verify pipeline_compile mask proto_decode token_check client_ip}
rustup toolchain list | grep -q "^$nightly" || rustup toolchain install "$nightly" --profile minimal
bin=../tools/rust/bin
if ! "$bin/cargo-fuzz" --version 2>/dev/null | grep -q "$fuzz_version"; then
    cargo install --quiet --locked --root ../tools/rust --target-dir ../target/tools "cargo-fuzz@$fuzz_version"
fi
export PATH="$PWD/$bin:$PATH"
status=0
for t in $targets; do
    mkdir -p "corpus/$t"
    # The compiler runs CEL's checker in WebAssembly: under the address
    # sanitizer it manages one input a second, without it about 200.
    sanitizer=address
    [ "$t" = pipeline_compile ] && sanitizer=none
    echo "fuzzing $t for ${seconds}s"
    cargo "+$nightly" fuzz run -s "$sanitizer" "$t" "corpus/$t" "seeds/$t" -- \
        -max_total_time="$seconds" -rss_limit_mb=4096 -print_final_stats=1 || status=1
done
exit $status
