# kiln/npm-auth (component.yaml).
set -eu
registry=$KILN_INPUT_REGISTRY
case "$registry" in */) ;; *) registry="$registry/" ;; esac
host=${registry#*://}
token=$(cat "$KILN_SECRETS/NPM_TOKEN")
{
    printf 'registry=%s\n' "$registry"
    [ -n "$KILN_INPUT_SCOPE" ] && printf '%s:registry=%s\n' "$KILN_INPUT_SCOPE" "$registry"
    printf '//%s:_authToken=%s\n' "$host" "$token"
} >"$KILN_EXPORT_FILES/npmrc"
printf '%s' "$registry" >"$KILN_OUTPUTS/registry"
