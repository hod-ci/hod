#!/bin/sh
# Builds the release archives of the kiln CLI and kiln-runner into dist/:
# static Linux binaries for x86_64 and aarch64 (musl, so they run on any
# distribution), each in <binary>-<version>-<target>.tar.gz with the license
# texts and the third-party notices (.kiln/notices/), and dist/SHA256SUMS.
# KILN_DIST_PACKAGES narrows the binaries (the image builds only
# kiln-runner). cargo-zigbuild links with zig, so one Linux machine builds
# both. Kiln's `dist` job runs this in the rust image; the job's dependency
# cache keeps the tools in $tools. The Go part of the CLI's notices is
# target/celcheck-notices.txt, from the celcheck job; kiln-runner has no Go
# code (it leaves the CEL checker out).
set -eu
version=${1:?usage: dist.sh <version>}

zig_version=0.17.1
zigbuild_version=0.24.1
targets="x86_64-unknown-linux-musl aarch64-unknown-linux-musl"
tools=/opt/kiln-dist

case $(uname -m) in
    x86_64) zig_arch=x86_64 zig_sha256=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a ;;
    aarch64 | arm64) zig_arch=aarch64 zig_sha256=a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 ;;
    *) echo "dist.sh: no zig for $(uname -m)" >&2; exit 1 ;;
esac
if [ ! -x "$tools/zig/zig" ]; then
    tarball=zig-$zig_arch-linux-$zig_version.tar.xz
    curl --proto '=https' -fsSL -o "/tmp/$tarball" "https://ziglang.org/download/$zig_version/$tarball"
    echo "$zig_sha256  /tmp/$tarball" | sha256sum -c -
    mkdir -p "$tools/zig"
    tar -xJf "/tmp/$tarball" -C "$tools/zig" --strip-components=1
    rm "/tmp/$tarball"
fi
if [ ! -x "$tools/bin/cargo-zigbuild" ]; then
    cargo install --quiet --locked --root "$tools" "cargo-zigbuild@$zigbuild_version"
fi
sh .kiln/notices/install-cargo-about.sh "$tools/bin" >/dev/null
export PATH="$tools/zig:$tools/bin:$PATH"

# shellcheck disable=SC2086 # $targets is a list
rustup target add $targets
rm -rf dist
mkdir -p dist
packages=${KILN_DIST_PACKAGES:-kiln kiln-runner}
target_args=
for target in $targets; do target_args="$target_args --target $target"; done
for package in $packages; do
    # One notices file per package, for all targets: its crates on any of them.
    case $package in
        kiln) go_notices=target/celcheck-notices.txt ;;
        *) go_notices=- ;;
    esac
    # shellcheck disable=SC2086 # $target_args is a list
    sh .kiln/notices/notices.sh dist/THIRD-PARTY-NOTICES.txt "$go_notices" \
        -m "crates/$package/Cargo.toml" $target_args
    for target in $targets; do
        # One package per build: built with the CLI, kiln-runner would get
        # the CEL checker it leaves out (cargo unifies features).
        cargo zigbuild --release --locked -p "$package" --target "$target"
        name=$package-$version-$target
        mkdir -p "dist/$name"
        cp "target/$target/release/$package" LICENSE dist/THIRD-PARTY-NOTICES.txt "dist/$name/"
        cp -R LICENSES "dist/$name/"
        tar -czf "dist/$name.tar.gz" -C dist "$name"
        rm -rf "dist/${name:?}"
    done
    rm dist/THIRD-PARTY-NOTICES.txt
done
(cd dist && sha256sum ./*.tar.gz | sed 's| \./| |' > SHA256SUMS)
cat dist/SHA256SUMS
