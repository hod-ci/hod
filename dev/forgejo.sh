#!/usr/bin/env bash
# The dev forge (design/walking-skeleton.md, phases 4 and 5): starts
# Forgejo in a container named hod-dev-forgejo, seeds it, and writes
# .dev/env for `just dev-server`, `just dev-runner`, `just dev-push` and
# `just dev-trigger`.
#
# Seeding is idempotent: an admin user `hod` with an API token, a public
# repository hod/hod with a webhook to the dev server
# (localhost:8090), and the current HEAD pushed to it. Hod's repository
# stays on this machine: the forge listens on 127.0.0.1 only.
#
# The container uses the host's network, so its webhooks reach the dev
# server on localhost; Forgejo only calls loopback addresses when allowed
# (FORGEJO__webhook__ALLOWED_HOST_LIST). HOD_DEV_FORGEJO_PORT (default 3000)
# picks the port.
set -euo pipefail

root=$(git rev-parse --show-toplevel)
cd "$root"
port=${HOD_DEV_FORGEJO_PORT:-3000}
name=hod-dev-forgejo
image=codeberg.org/forgejo/forgejo:17-rootless
forge=http://localhost:$port
state=$root/.dev
hod_url=http://localhost:8090
hook_url=$hod_url/api/v1/orgs/default/webhooks/forgejo
mkdir -p "$state"

# A container from before webhooks (bridge network, no loopback webhooks) is
# replaced. Its data (users, tokens, repositories) lives in the named volume
# hod-dev-forgejo, which stays.
if [ -n "$(docker ps -aq --filter "name=^$name$")" ] &&
    ! docker inspect "$name" --format '{{range .Config.Env}}{{println .}}{{end}}' |
        grep -qx 'FORGEJO__webhook__ALLOWED_HOST_LIST=loopback'; then
    echo "Replacing $name with one that can send webhooks to localhost (its data volume stays)"
    docker rm -f "$name" >/dev/null
fi

# Start the container, or the stopped one from last time.
if [ -z "$(docker ps -q --filter "name=^$name$" --filter status=running)" ]; then
    if [ -n "$(docker ps -aq --filter "name=^$name$")" ]; then
        docker start "$name" >/dev/null
    else
        docker run -d --name "$name" --network host \
            -v hod-dev-forgejo:/var/lib/gitea \
            -e "FORGEJO__server__HTTP_PORT=$port" \
            -e FORGEJO__server__HTTP_ADDR=127.0.0.1 \
            -e FORGEJO__security__INSTALL_LOCK=true \
            -e "FORGEJO__server__ROOT_URL=$forge/" \
            -e FORGEJO__server__DISABLE_SSH=true \
            -e FORGEJO__server__START_SSH_SERVER=false \
            -e FORGEJO__database__DB_TYPE=sqlite3 \
            -e FORGEJO__service__DISABLE_REGISTRATION=true \
            -e FORGEJO__webhook__ALLOWED_HOST_LIST=loopback \
            "$image" >/dev/null
    fi
fi
for _ in $(seq 1 120); do
    curl -sf "$forge/api/healthz" >/dev/null && break
    sleep 0.5
done
curl -sf "$forge/api/healthz" >/dev/null || { echo "Forgejo didn't start; see: docker logs $name" >&2; exit 1; }

# An API token for the admin user, kept in .dev/forgejo-token while it works.
token=$(cat "$state/forgejo-token" 2>/dev/null || true)
if [ -z "$token" ] || ! curl -sf -H "Authorization: token $token" "$forge/api/v1/user" >/dev/null; then
    if out=$(docker exec "$name" forgejo admin user create --username hod \
        --email hod@localhost.invalid --admin --random-password \
        --access-token --access-token-name "dev-$(date +%s)" --access-token-scopes all 2>&1); then
        token=$(printf '%s\n' "$out" | sed -n 's/^Access token was successfully created\.\.\. //p')
    else
        token=$(docker exec "$name" forgejo admin user generate-access-token \
            --username hod --token-name "dev-$(date +%s)" --scopes all --raw)
    fi
    [ -n "$token" ] || { echo "couldn't get a Forgejo token: $out" >&2; exit 1; }
    printf '%s\n' "$token" > "$state/forgejo-token"
fi
auth=(-H "Authorization: token $token")

# The repository; 409 means it exists already.
code=$(curl -s -o /dev/null -w '%{http_code}' "${auth[@]}" -H 'Content-Type: application/json' \
    -d '{"name":"hod","private":false,"default_branch":"main"}' "$forge/api/v1/user/repos")
case $code in 201 | 409) ;; *) echo "creating hod/hod failed: HTTP $code" >&2; exit 1 ;; esac

# Hod's own tokens and the webhook secret, generated once.
admin=$(sed -n 's/^export HOD_TOKEN=//p' "$state/env" 2>/dev/null || true)
runner=$(sed -n 's/^export HOD_RUNNER_TOKEN=//p' "$state/env" 2>/dev/null || true)
unprotected=$(sed -n 's/^export HOD_RUNNER_TOKEN_UNPROTECTED=//p' "$state/env" 2>/dev/null || true)
secret=$(sed -n 's/^export HOD_FORGEJO_WEBHOOK_SECRET=//p' "$state/env" 2>/dev/null || true)
[ -n "$admin" ] || admin=$(openssl rand -hex 32)
[ -n "$runner" ] || runner=$(openssl rand -hex 32)
[ -n "$unprotected" ] || unprotected=$(openssl rand -hex 32)
[ -n "$secret" ] || secret=$(openssl rand -hex 32)

# The webhook to the dev server: created once, its secret and events kept
# current. Pushes arriving while the dev server is down are lost (Forgejo
# doesn't retry); just dev-trigger starts a run by hand.
hook=$(curl -sf "${auth[@]}" "$forge/api/v1/repos/hod/hod/hooks" |
    python3 -c 'import json, sys; url = sys.argv[1]; print(next((str(h["id"]) for h in json.load(sys.stdin) if h["config"].get("url") == url), ""))' "$hook_url")
body=$(printf '{"type":"forgejo","active":true,"events":["push","pull_request"],"config":{"url":"%s","content_type":"json","secret":"%s"}}' "$hook_url" "$secret")
if [ -z "$hook" ]; then
    curl -sf -o /dev/null "${auth[@]}" -H 'Content-Type: application/json' -d "$body" \
        "$forge/api/v1/repos/hod/hod/hooks" || { echo "creating the webhook failed" >&2; exit 1; }
else
    curl -sf -o /dev/null -X PATCH "${auth[@]}" -H 'Content-Type: application/json' -d "$body" \
        "$forge/api/v1/repos/hod/hod/hooks/$hook" || { echo "updating the webhook failed" >&2; exit 1; }
fi

# Push HEAD, authenticating with a header so the token stays out of URLs and
# git config.
repo=$forge/hod/hod.git
branch=$(git rev-parse --abbrev-ref HEAD)
[ "$branch" = HEAD ] && branch=main
git -c "http.extraHeader=Authorization: token $token" push --quiet --force "$repo" "HEAD:refs/heads/$branch"

cat > "$state/env" <<EOF
# Written by dev/forgejo.sh (just dev). Read by just dev-server, dev-runner,
# dev-runner-unprotected and dev-trigger.
export DATABASE_URL=postgres://postgres:hod@127.0.0.1:54329/postgres
export HOD_LISTEN=127.0.0.1:8090
export HOD_PUBLIC_URL=$hod_url
export HOD_SERVER=$hod_url
export HOD_STORAGE=file://$state/blobs
export HOD_GIT_PROTOCOLS=http
export HOD_TOKEN=$admin
export HOD_ADMIN_TOKEN=$admin
export HOD_RUNNER_TOKEN=$runner
export HOD_RUNNER_TOKEN_UNPROTECTED=$unprotected
export HOD_DEV_REPO=$repo
export HOD_FORGEJO_URL=$forge
export HOD_FORGEJO_TOKEN=$token
export HOD_FORGEJO_WEBHOOK_SECRET=$secret
EOF
chmod 600 "$state/env" "$state/forgejo-token"
echo "Forgejo: $forge (user hod), repository $repo at $(git rev-parse --short HEAD) on $branch"
echo "Next: just dev-server, just dev-runner (main) and just dev-runner-unprotected (other branches, pull requests), then just dev-push (or just dev-trigger)"
