# hod/npm-auth (component.yaml).
set -eu
registry=$HOD_INPUT_REGISTRY
case "$registry" in */) ;; *) registry="$registry/" ;; esac
host=${registry#*://}
token=$(cat "$HOD_SECRETS/NPM_TOKEN")
{
    printf 'registry=%s\n' "$registry"
    [ -n "$HOD_INPUT_SCOPE" ] && printf '%s:registry=%s\n' "$HOD_INPUT_SCOPE" "$registry"
    printf '//%s:_authToken=%s\n' "$host" "$token"
} >"$HOD_EXPORT_FILES/npmrc"
printf '%s' "$registry" >"$HOD_OUTPUTS/registry"
