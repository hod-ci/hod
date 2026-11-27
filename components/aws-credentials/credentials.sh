# kiln/aws-credentials (component.yaml). The token file is the aws grant's,
# refreshed by the runner; it exists in the steps granted that identity.
set -eu
dir=$(dirname "${KILN_IDENTITY_TOKEN_FILE:?kiln/aws-credentials: grant the step identity: [{name: aws, audience: sts.amazonaws.com}]}")
export_env() { printf '{"env":"%s","value":"%s"}\n' "$1" "$2" >>"$KILN_EXPORTS"; }
export_env AWS_ROLE_ARN "$KILN_INPUT_ROLE_ARN"
export_env AWS_WEB_IDENTITY_TOKEN_FILE "$dir/aws"
export_env AWS_ROLE_SESSION_NAME "$KILN_INPUT_SESSION_NAME"
if [ -n "$KILN_INPUT_REGION" ]; then
    export_env AWS_REGION "$KILN_INPUT_REGION"
    export_env AWS_DEFAULT_REGION "$KILN_INPUT_REGION"
fi
