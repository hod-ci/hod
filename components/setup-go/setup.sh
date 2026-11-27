# kiln/setup-go (component.yaml).
set -eu
version=$KILN_INPUT_VERSION
if [ -z "$version" ]; then
    f=$KILN_INPUT_VERSION_FILE
    if [ ! -f "$f" ]; then
        echo "setup-go: no version and no $f" >&2
        exit 1
    fi
    case "$f" in
    *go.mod)
        version=$(sed -n 's/^toolchain go\([0-9][0-9.]*\).*/\1/p' "$f" | head -1)
        [ -n "$version" ] || version=$(sed -n 's/^go \([0-9][0-9.]*\).*/\1/p' "$f" | head -1)
        ;;
    *) version=$(tr -d ' \n\r' <"$f" | sed 's/^go//') ;;
    esac
fi
case "$version" in
*.*.*) ;;
*.*) version="$version.0" ;;
esac
case "$(uname -s)" in Linux) os=linux ;; Darwin) os=darwin ;; *) echo "setup-go: unsupported OS" >&2; exit 1 ;; esac
case "$(uname -m)" in x86_64) arch=amd64 ;; aarch64 | arm64) arch=arm64 ;; *) echo "setup-go: unsupported arch" >&2; exit 1 ;; esac
file="go$version.$os-$arch.tar.gz"
root="${HOME:-/tmp}/.kiln/tools/go/$version"
if [ ! -x "$root/go/bin/go" ]; then
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    # go.dev's own list of releases and their SHA-256.
    curl --fail --silent --show-error --location --retry 3 -o "$tmp/list.json" 'https://go.dev/dl/?mode=json&include=all'
    sha256=$(tr -d '\n' <"$tmp/list.json" | sed 's/},/}\n/g' | grep "\"filename\": *\"$file\"" | sed -n 's/.*"sha256": *"\([0-9a-f]*\)".*/\1/p' | head -1)
    if [ -z "$sha256" ]; then
        echo "setup-go: go.dev lists no $file" >&2
        exit 1
    fi
    curl --fail --silent --show-error --location --retry 3 -o "$tmp/$file" "https://dl.google.com/go/$file"
    echo "$sha256  $tmp/$file" | sha256sum -c --quiet -
    mkdir -p "$root"
    tar -xzf "$tmp/$file" -C "$root"
fi
printf '{"path":"%s"}\n' "$root/go/bin" >>"$KILN_EXPORTS"
printf '{"env":"GOROOT","value":"%s"}\n' "$root/go" >>"$KILN_EXPORTS"
# The toolchain installed, not one go downloads by itself.
printf '{"env":"GOTOOLCHAIN","value":"local"}\n' >>"$KILN_EXPORTS"
printf '%s' "$version" >"$KILN_OUTPUTS/version"
