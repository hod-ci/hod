#!/bin/sh
# Installs the kiln CLI from a release of Kiln on GitHub, on Linux (x86_64
# or aarch64). See docs/content/start/index.md.
#
# Kiln's repository is private for now, so every download needs a GitHub
# account with access to it: the GitHub CLI (gh) when it is logged in,
# otherwise a token in GITHUB_TOKEN (or GH_TOKEN) and curl. Run it with
#
#   gh release download -R itayporezky/kiln -p install.sh -O - | sh
#
# Settings, from the environment:
#   KILN_VERSION      the version to install, e.g. 0.0.1-alpha.1 (default: the newest release)
#   KILN_INSTALL_DIR  where to put kiln (default: ~/.local/bin)
set -eu

repo=${KILN_REPO:-itayporezky/kiln}
api=https://api.github.com/repos/$repo
dir=${KILN_INSTALL_DIR:-$HOME/.local/bin}
token=${GITHUB_TOKEN:-${GH_TOKEN:-}}

say() { printf 'kiln install: %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }

os=$(uname -s)
arch=$(uname -m)
case $arch in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
esac
case $os/$arch in
    Linux/x86_64 | Linux/aarch64) target=$arch-unknown-linux-musl ;;
    *) die "there are no kiln binaries for $os $arch yet. Build it from source instead: clone https://github.com/$repo and run cargo build --release -p kiln (see its README)." ;;
esac

if command -v gh >/dev/null 2>&1 && gh auth status --hostname github.com >/dev/null 2>&1; then
    via=gh
elif [ -n "$token" ]; then
    command -v curl >/dev/null 2>&1 || die "curl is needed to download with GITHUB_TOKEN (or install the GitHub CLI and run gh auth login)"
    via=curl
else
    die "downloads need a GitHub account with access to $repo: log in with the GitHub CLI (gh auth login), or set GITHUB_TOKEN to a token that can read the repository"
fi

# GET from the GitHub API with the token, to stdout.
github() {
    curl --proto '=https' -fsSL -H "Authorization: Bearer $token" -H 'X-GitHub-Api-Version: 2022-11-28' "$@"
}

if [ -z "${KILN_VERSION:-}" ]; then
    if [ $via = gh ]; then
        tag=$(gh release list -R "$repo" --exclude-drafts --limit 1 --json tagName --jq '.[0].tagName')
    else
        # The newest release that isn't a draft. Prereleases count: kiln has
        # had nothing else yet. One field per line; fields of a release come
        # in API order (tag_name before draft).
        tag=$(github "$api/releases?per_page=20" | tr ',' '\n' |
            awk -F'"' '$2 == "tag_name" { t = $4 } $2 == "draft" && $3 ~ /false/ && t != "" { print t; exit }')
    fi
    [ -n "$tag" ] || die "$repo has no releases"
else
    tag=v${KILN_VERSION#v}
fi
version=${tag#v}
archive=kiln-$version-$target.tar.gz

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 130' INT TERM

say "downloading kiln $version for $target"
if [ $via = gh ]; then
    gh release download "$tag" -R "$repo" -D "$tmp" -p "$archive" -p SHA256SUMS ||
        die "couldn't download $archive and SHA256SUMS of release $tag"
else
    release=$(github "$api/releases/tags/$tag") || die "no release $tag in $repo (or the token can't read it)"
    for name in "$archive" SHA256SUMS; do
        # An asset's API URL comes before its name.
        url=$(printf '%s\n' "$release" | tr ',' '\n' |
            awk -F'"' -v want="$name" '$2 == "url" && $4 ~ /\/releases\/assets\// { u = $4 } $2 == "name" && $4 == want { print u; exit }')
        [ -n "$url" ] || die "release $tag has no $name"
        github -H 'Accept: application/octet-stream' -o "$tmp/$name" "$url" || die "couldn't download $name"
    done
fi

line=$(awk -v want="$archive" '$2 == want' "$tmp/SHA256SUMS")
[ -n "$line" ] || die "SHA256SUMS has no line for $archive"
if command -v sha256sum >/dev/null 2>&1; then
    (cd "$tmp" && printf '%s\n' "$line" | sha256sum -c - >/dev/null) || die "$archive doesn't match its SHA-256 in SHA256SUMS"
elif command -v shasum >/dev/null 2>&1; then
    (cd "$tmp" && printf '%s\n' "$line" | shasum -a 256 -c - >/dev/null) || die "$archive doesn't match its SHA-256 in SHA256SUMS"
else
    die "sha256sum or shasum is needed to check the download"
fi

tar -xzf "$tmp/$archive" -C "$tmp"
mkdir -p "$dir"
# Copy next to the old binary, then rename over it: a running kiln keeps working.
cp "$tmp/kiln-$version-$target/kiln" "$dir/.kiln.new"
chmod 755 "$dir/.kiln.new"
mv -f "$dir/.kiln.new" "$dir/kiln"
say "installed $("$dir/kiln" version 2>/dev/null || echo "kiln $version") in $dir/kiln"

case ":$PATH:" in
    *":$dir:"*) ;;
    *) say "$dir isn't on your PATH: add it, e.g. export PATH=\"$dir:\$PATH\" in your shell's profile" ;;
esac
