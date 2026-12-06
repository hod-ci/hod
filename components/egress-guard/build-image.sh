#!/bin/sh
# Builds hod/egress-guard's image, tagged $1 (default hod-egress-guard:dev):
# the guard as a static binary, built in rust:alpine as this user, with nft
# and ip (Dockerfile). `just egress-guard-image` and hod-engine's tests run
# it; the tests can't count on just, which the CI test job hasn't got.
set -eu
tag=${1:-hod-egress-guard:dev}
cd "$(dirname "$0")/../.."
registry=${CARGO_HOME:-$HOME/.cargo}/registry
# Made here, as this user: one Docker made for the mount would be root's.
mkdir -p target/egress-guard/out "$registry"
docker run --rm --network host --user "$(id -u):$(id -g)" \
    -v "$PWD":/src -v "$registry":/tmp/cargo/registry -w /src \
    -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/src/target/egress-guard \
    rust:1-alpine cargo build --quiet --locked --release -p hod-egress-guard
cp target/egress-guard/release/hod-egress-guard target/egress-guard/out/
docker build --quiet --network host -t "$tag" -f components/egress-guard/Dockerfile target/egress-guard/out
