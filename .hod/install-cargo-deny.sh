#!/bin/sh
# Installs cargo-deny, which checks the licence rules in deny.toml, into the
# directory given (default $CARGO_HOME/bin): the prebuilt release, checked
# against its SHA-256. `just deny` and the pipeline's licenses job use it.
set -eu
version=0.22.1
case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
    target=x86_64-unknown-linux-musl
    sha256=13f7e825e9cb811c2f8de63f29b0f45851dfb53004029f0f2501af524728364d
    ;;
Linux-aarch64 | Linux-arm64)
    target=aarch64-unknown-linux-musl
    sha256=0bac0838a1653ce693e4602b8634d15ca179edd2198e438af9c35ab1c551d509
    ;;
Darwin-arm64)
    target=aarch64-apple-darwin
    sha256=2afa2d672d2b2ee012835528d0c2acb73693ee973a8dc377db0e09d7d8dee9a2
    ;;
*)
    echo "install-cargo-deny.sh: no cargo-deny build for $(uname -s) $(uname -m): cargo install --locked cargo-deny@$version" >&2
    exit 1
    ;;
esac
bin=${1:-${CARGO_HOME:-$HOME/.cargo}/bin}
if [ -x "$bin/cargo-deny" ] && "$bin/cargo-deny" --version | grep -q "$version"; then
    exit 0
fi
name=cargo-deny-$version-$target
url=https://github.com/EmbarkStudios/cargo-deny/releases/download/$version/$name.tar.gz
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl --fail --silent --show-error --location --retry 3 -o "$tmp/$name.tar.gz" "$url"
echo "$sha256  $tmp/$name.tar.gz" | sha256sum -c --quiet -
tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
mkdir -p "$bin"
install -m 0755 "$tmp/$name/cargo-deny" "$bin/cargo-deny"
"$bin/cargo-deny" --version
