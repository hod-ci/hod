#!/bin/sh
# Installs cargo-about, which writes the Rust part of THIRD-PARTY-NOTICES.txt
# (.kiln/notices/notices.sh), into the directory given (default
# $CARGO_HOME/bin): the prebuilt release, checked against its SHA-256.
set -eu
version=0.9.3
case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
    target=x86_64-unknown-linux-musl
    sha256=3ad1e94ea1e63d69d1961f4fb15ccbbe9575d906111f96d2cb4dce6df48f71b4
    ;;
Linux-aarch64 | Linux-arm64)
    target=aarch64-unknown-linux-musl
    sha256=eb4d9ff6ebd2518152a8308729431a04b3836e71d2bd5ead7aea69f91a71162e
    ;;
Darwin-arm64)
    target=aarch64-apple-darwin
    sha256=45520df8680978a6e7c4023ace0e3f311c73efc208cd68e5a7f4ed4822fa0349
    ;;
*)
    echo "install-cargo-about.sh: no cargo-about build for $(uname -s) $(uname -m): cargo install --locked cargo-about@$version" >&2
    exit 1
    ;;
esac
bin=${1:-${CARGO_HOME:-$HOME/.cargo}/bin}
if [ -x "$bin/cargo-about" ] && "$bin/cargo-about" --version | grep -q "$version"; then
    exit 0
fi
name=cargo-about-$version-$target
url=https://github.com/EmbarkStudios/cargo-about/releases/download/$version/$name.tar.gz
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl --fail --silent --show-error --location --retry 3 -o "$tmp/$name.tar.gz" "$url"
echo "$sha256  $tmp/$name.tar.gz" | sha256sum -c --quiet -
tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$bin"
install -m 0755 "$tmp/$name/cargo-about" "$bin/cargo-about"
"$bin/cargo-about" --version
