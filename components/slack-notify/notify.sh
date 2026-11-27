# kiln/slack-notify (component.yaml). The JSON body is built from the input
# files, escaped, never from text pasted into this script.
set -eu
esc() { sed 's/\\/\\\\/g; s/"/\\"/g' | awk 'BEGIN{ORS="\\n"} {print}' | sed 's/\\n$//'; }
body=$(printf '{"channel":"%s","text":"%s"}' "$(esc <"$KILN_INPUTS/channel")" "$(esc <"$KILN_INPUTS/message")")
if [ "$KILN_INPUT_DRY_RUN" = "true" ]; then
    echo "slack-notify: would post $body"
    printf 'dry-run' >"$KILN_OUTPUTS/ts"
    exit 0
fi
out=$(wget -q -O - --header "Authorization: Bearer $(cat "$KILN_SECRETS/SLACK_TOKEN")" \
    --header 'Content-Type: application/json; charset=utf-8' \
    --post-data "$body" https://slack.com/api/chat.postMessage)
case "$out" in
*'"ok":true'*) ;;
*) echo "slack-notify: Slack said: $out" >&2; exit 1 ;;
esac
printf '%s' "$out" | sed -n 's/.*"ts":"\([^"]*\)".*/\1/p' >"$KILN_OUTPUTS/ts"
