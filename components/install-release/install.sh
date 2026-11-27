# kiln/install-release (component.yaml). Inputs: $KILN_INPUT_<NAME>; lists
# as JSON, one entry per line in $KILN_INPUTS/<name>.
set -eu
name=$KILN_INPUT_NAME
version=$KILN_INPUT_VERSION
platform=$(printf '%s-%s' "$(uname -s)" "$(uname -m)" | tr 'A-Z' 'a-z' | sed 's/arm64$/aarch64/')
# "<platform>=<value>" from a list input, or nothing.
pick() {
    printf '%s' "$1" | tr -d '[]"' | tr ',' '\n' | sed 's/^ *//' |
        while IFS='=' read -r p v; do
            p=$(printf '%s' "$p" | sed 's/arm64$/aarch64/')
            [ "$p" = "$platform" ] && printf '%s' "$v" && break
        done
}
asset=$(pick "$KILN_INPUT_ASSETS")
sha256=$(pick "$KILN_INPUT_SHA256")
if [ -z "$sha256" ]; then
    echo "install-release: no sha256 for $platform; give sha256: [$platform=<hex>, ...]" >&2
    exit 1
fi
fill() { printf '%s' "$1" | sed "s|{version}|$version|g; s|{asset}|$asset|g"; }
url=$(fill "$KILN_INPUT_URL")
inner=$(fill "$KILN_INPUT_PATH")
dir="${HOME:-/tmp}/.kiln/tools/$name/$version"
bin="$dir/bin"
if [ ! -x "$bin/$name" ]; then
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    curl --fail --silent --show-error --location --retry 3 -o "$tmp/download" "$url"
    echo "$sha256  $tmp/download" | sha256sum -c --quiet -
    mkdir -p "$bin"
    case "$url" in
    *.tar.gz | *.tgz)
        mkdir "$tmp/x" && tar -xzf "$tmp/download" -C "$tmp/x"
        cp "$tmp/x/${inner:-$name}" "$bin/$name"
        ;;
    *.zip)
        mkdir "$tmp/x" && (cd "$tmp/x" && unzip -q "$tmp/download")
        cp "$tmp/x/${inner:-$name}" "$bin/$name"
        ;;
    *) cp "$tmp/download" "$bin/$name" ;;
    esac
    chmod 0755 "$bin/$name"
fi
printf '{"path":"%s"}\n' "$bin" >>"$KILN_EXPORTS"
printf '%s' "$version" >"$KILN_OUTPUTS/version"
printf '%s' "$bin/$name" >"$KILN_OUTPUTS/bin"
