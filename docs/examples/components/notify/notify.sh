# Inputs arrive as variables (and files in $HOD_INPUTS); the secret is a
# file in $HOD_SECRETS, never pasted into this script.
set -eu
body=$(printf '{"channel":"%s","text":"%s"}' "$HOD_INPUT_CHANNEL" "$HOD_INPUT_MESSAGE")
if [ "$HOD_INPUT_DRY_RUN" = true ]; then
    echo "would post to $HOD_INPUT_CHANNEL: $body"
    printf 'dry-run' >"$HOD_OUTPUTS/sent_at"
    exit 0
fi
wget -q -O /dev/null --header 'Content-Type: application/json' \
    --post-data "$body" "$(cat "$HOD_SECRETS/WEBHOOK_URL")"
date -u +%Y-%m-%dT%H:%M:%SZ | tr -d '\n' >"$HOD_OUTPUTS/sent_at"
