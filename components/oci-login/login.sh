# kiln/oci-login (component.yaml).
set -eu
auth=$(printf '%s:%s' "$KILN_INPUT_USERNAME" "$(cat "$KILN_SECRETS/OCI_PASSWORD")" | base64 | tr -d '\n')
printf '{"auths":{"%s":{"auth":"%s"}}}\n' "$KILN_INPUT_REGISTRY" "$auth" >"$KILN_EXPORT_FILES/docker_config"
printf '%s' "$KILN_INPUT_REGISTRY" >"$KILN_OUTPUTS/registry"
