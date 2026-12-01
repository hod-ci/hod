# hod/aws-credentials (component.yaml). The token file is the aws grant's,
# refreshed by the runner; it exists in the steps granted that identity.
set -eu
dir=$(dirname "${HOD_IDENTITY_TOKEN_FILE:?hod/aws-credentials: grant the step identity: [{name: aws, audience: sts.amazonaws.com}]}")
export_env() { printf '{"env":"%s","value":"%s"}\n' "$1" "$2" >>"$HOD_EXPORTS"; }
export_env AWS_ROLE_ARN "$HOD_INPUT_ROLE_ARN"
export_env AWS_WEB_IDENTITY_TOKEN_FILE "$dir/aws"
export_env AWS_ROLE_SESSION_NAME "$HOD_INPUT_SESSION_NAME"
if [ -n "$HOD_INPUT_REGION" ]; then
    export_env AWS_REGION "$HOD_INPUT_REGION"
    export_env AWS_DEFAULT_REGION "$HOD_INPUT_REGION"
fi
