#!/bin/sh
# Runs gitleaks, which looks for secrets with the rules in .gitleaks.toml,
# passing on its arguments. The first run downloads the prebuilt release,
# checked against its SHA-256, into a cache every worktree shares. The
# pre-commit hook and the pipeline's secrets job use it.
set -eu
version=8.30.1
case "$(uname -s)-$(uname -m)" in
Linux-x86_64)
    platform=linux_x64
    sha256=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb
    ;;
Linux-aarch64 | Linux-arm64)
    platform=linux_arm64
    sha256=e4a487ee7ccd7d3a7f7ec08657610aa3606637dab924210b3aee62570fb4b080
    ;;
Darwin-arm64)
    platform=darwin_arm64
    sha256=b40ab0ae55c505963e365f271a8d3846efbc170aa17f2607f13df610a9aeb6a5
    ;;
Darwin-x86_64)
    platform=darwin_x64
    sha256=dfe101a4db2255fc85120ac7f3d25e4342c3c20cf749f2c20a18081af1952709
    ;;
*)
    echo "gitleaks.sh: no gitleaks build for $(uname -s) $(uname -m): go install github.com/zricethezav/gitleaks/v8@v$version" >&2
    exit 1
    ;;
esac
dir=${XDG_CACHE_HOME:-$HOME/.cache}/hod/gitleaks-$version
if [ ! -x "$dir/gitleaks" ]; then
    name=gitleaks_${version}_$platform.tar.gz
    url=https://github.com/gitleaks/gitleaks/releases/download/v$version/$name
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 130' INT TERM
    echo "gitleaks.sh: downloading gitleaks $version" >&2
    curl --fail --silent --show-error --location --retry 3 -o "$tmp/$name" "$url"
    if command -v sha256sum >/dev/null; then
        # Not --quiet: BusyBox's sha256sum lacks it.
        echo "$sha256  $tmp/$name" | sha256sum -c - >&2
    else
        echo "$sha256  $tmp/$name" | shasum -a 256 -c - >&2
    fi
    tar -xzf "$tmp/$name" -C "$tmp" gitleaks
    mkdir -p "$dir"
    # Rename into place, so a hook running in another worktree never sees
    # half a binary.
    install -m 0755 "$tmp/gitleaks" "$dir/gitleaks.$$"
    mv -f "$dir/gitleaks.$$" "$dir/gitleaks"
    rm -rf "$tmp"
    trap - EXIT INT TERM
fi
exec "$dir/gitleaks" "$@"
