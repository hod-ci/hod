#!/bin/sh
# Installs cargo-nextest into $CARGO_HOME/bin for the pipeline's test job:
# the prebuilt release, checked against its SHA-256, instead of compiling it
# (cargo install takes minutes). The version is nextest_version in the
# justfile; change both together.
set -eu
version=0.9.152
case "$(uname -m)" in
x86_64)
    target=x86_64-unknown-linux-gnu
    sha256=d039b43c3e0958441b6ad0a39c8884d018b3d2e8fb9928f209074b1100b5e17a
    ;;
aarch64 | arm64)
    target=aarch64-unknown-linux-gnu
    sha256=ca1f81a5b86533eb45ab97e0064aa88e925e53aab9a698ca6331a7cad1f85f07
    ;;
*)
    echo "install-nextest.sh: no cargo-nextest build for $(uname -m)" >&2
    exit 1
    ;;
esac
archive=cargo-nextest-$version-$target.tar.gz
url=https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$version/$archive
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl --fail --silent --show-error --location --retry 3 -o "$tmp/$archive" "$url"
echo "$sha256  $tmp/$archive" | sha256sum -c --quiet -
bin=${CARGO_HOME:-$HOME/.cargo}/bin
mkdir -p "$bin"
tar -xzf "$tmp/$archive" -C "$bin" cargo-nextest
cargo nextest --version
