#!/bin/sh
# Installs squawk, the Postgres migration linter, into the directory given
# (default $CARGO_HOME/bin): the prebuilt release, checked against its
# SHA-256. `just lint-migrations` runs it; the pipeline's migrations job uses
# it as a component (component.yaml), which puts the directory on PATH for
# the steps after it.
set -eu
version=2.74.0
case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
    asset=squawk-linux-x64
    sha256=62e2df12169cfdc77bb5f151261cdce419db9b72c49816d6fbcc421314bf1083
    ;;
Linux-aarch64 | Linux-arm64)
    asset=squawk-linux-arm64
    sha256=89aacf30e03ab578b4c750a111fbfc9eb9077ea5a485b22cc5d8f8be03aa815d
    ;;
Darwin-arm64)
    asset=squawk-darwin-arm64
    sha256=026890261715b55cd5bbc591ce763b485d72fff5252a5bf2bd035b9f8ea54f09
    ;;
Darwin-x86_64)
    asset=squawk-darwin-x64
    sha256=3f296928f6e33b1c0384fa5e34600b6e35f3f571d336b15e040dd50305d15fd7
    ;;
*)
    echo "install-squawk: no squawk build for $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac
bin=${1:-${CARGO_HOME:-$HOME/.cargo}/bin}
# As a component: the directory on PATH for later steps, and the version.
exported() {
    if [ -n "${KILN_EXPORTS:-}" ]; then
        printf '{"path":"%s"}\n' "$bin" >>"$KILN_EXPORTS"
        printf '%s' "$version" >"$KILN_OUTPUTS/version"
    fi
}
if [ -x "$bin/squawk" ] && "$bin/squawk" --version | grep -q "$version"; then
    exported
    exit 0
fi
url=https://github.com/sbdchd/squawk/releases/download/v$version/$asset
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl --fail --silent --show-error --location --retry 3 -o "$tmp/squawk" "$url"
echo "$sha256  $tmp/squawk" | sha256sum -c --quiet -
mkdir -p "$bin"
install -m 0755 "$tmp/squawk" "$bin/squawk"
"$bin/squawk" --version
exported
