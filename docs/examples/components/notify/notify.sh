# Inputs arrive as variables (and files in $KILN_INPUTS); the secret is a
# file in $KILN_SECRETS, never pasted into this script.
set -eu
body=$(printf '{"channel":"%s","text":"%s"}' "$KILN_INPUT_CHANNEL" "$KILN_INPUT_MESSAGE")
if [ "$KILN_INPUT_DRY_RUN" = true ]; then
    echo "would post to $KILN_INPUT_CHANNEL: $body"
    printf 'dry-run' >"$KILN_OUTPUTS/sent_at"
    exit 0
fi
wget -q -O /dev/null --header 'Content-Type: application/json' \
    --post-data "$body" "$(cat "$KILN_SECRETS/WEBHOOK_URL")"
date -u +%Y-%m-%dT%H:%M:%SZ | tr -d '\n' >"$KILN_OUTPUTS/sent_at"
