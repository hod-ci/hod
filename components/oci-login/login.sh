# hod/oci-login (component.yaml).
set -eu
auth=$(printf '%s:%s' "$HOD_INPUT_USERNAME" "$(cat "$HOD_SECRETS/OCI_PASSWORD")" | base64 | tr -d '\n')
printf '{"auths":{"%s":{"auth":"%s"}}}\n' "$HOD_INPUT_REGISTRY" "$auth" >"$HOD_EXPORT_FILES/docker_config"
printf '%s' "$HOD_INPUT_REGISTRY" >"$HOD_OUTPUTS/registry"
