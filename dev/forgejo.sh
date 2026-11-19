#!/usr/bin/env bash
# The dev forge (docs/design/walking-skeleton.md, phase 4): starts Forgejo in
# a container named kiln-dev-forgejo, seeds it, and writes .dev/env for
# `just dev-server`, `just dev-trigger` and, later, `just dev-runner`.
#
# Seeding is idempotent: an admin user `kiln` with an API token, a public
# repository kiln/kiln, and the current HEAD pushed to it. Kiln's repository
# stays on this machine: the forge listens on 127.0.0.1 only.
#
# KILN_DEV_FORGEJO_PORT (default 3000) picks the port. With
# KILN_DOCKER_NETWORK=host the container uses the host's network, for
# machines where Docker's bridge network doesn't work.
set -euo pipefail

root=$(git rev-parse --show-toplevel)
cd "$root"
port=${KILN_DEV_FORGEJO_PORT:-3000}
name=kiln-dev-forgejo
image=codeberg.org/forgejo/forgejo:17-rootless
forge=http://localhost:$port
state=$root/.dev
mkdir -p "$state"

# Start the container, or the stopped one from last time. Its data (users,
# tokens, repositories) lives in a named volume, so it survives restarts.
if [ -z "$(docker ps -q --filter "name=^$name$" --filter status=running)" ]; then
    if [ -n "$(docker ps -aq --filter "name=^$name$")" ]; then
        docker start "$name" >/dev/null
    else
        net=(-p "127.0.0.1:$port:3000")
        http=(-e FORGEJO__server__HTTP_PORT=3000)
        if [ "${KILN_DOCKER_NETWORK:-}" = host ]; then
            net=(--network host)
            http=(-e "FORGEJO__server__HTTP_PORT=$port" -e FORGEJO__server__HTTP_ADDR=127.0.0.1)
        fi
        docker run -d --name "$name" "${net[@]}" "${http[@]}" \
            -v kiln-dev-forgejo:/var/lib/gitea \
            -e FORGEJO__security__INSTALL_LOCK=true \
            -e "FORGEJO__server__ROOT_URL=$forge/" \
            -e FORGEJO__server__DISABLE_SSH=true \
            -e FORGEJO__server__START_SSH_SERVER=false \
            -e FORGEJO__database__DB_TYPE=sqlite3 \
            -e FORGEJO__service__DISABLE_REGISTRATION=true \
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
    if out=$(docker exec "$name" forgejo admin user create --username kiln \
        --email kiln@localhost.invalid --admin --random-password \
        --access-token --access-token-name "dev-$(date +%s)" --access-token-scopes all 2>&1); then
        token=$(printf '%s\n' "$out" | sed -n 's/^Access token was successfully created\.\.\. //p')
    else
        token=$(docker exec "$name" forgejo admin user generate-access-token \
            --username kiln --token-name "dev-$(date +%s)" --scopes all --raw)
    fi
    [ -n "$token" ] || { echo "couldn't get a Forgejo token: $out" >&2; exit 1; }
    printf '%s\n' "$token" > "$state/forgejo-token"
fi
auth=(-H "Authorization: token $token")

# The repository; 409 means it exists already.
code=$(curl -s -o /dev/null -w '%{http_code}' "${auth[@]}" -H 'Content-Type: application/json' \
    -d '{"name":"kiln","private":false,"default_branch":"master"}' "$forge/api/v1/user/repos")
case $code in 201 | 409) ;; *) echo "creating kiln/kiln failed: HTTP $code" >&2; exit 1 ;; esac

# Push HEAD, authenticating with a header so the token stays out of URLs and
# git config.
repo=$forge/kiln/kiln.git
branch=$(git rev-parse --abbrev-ref HEAD)
[ "$branch" = HEAD ] && branch=master
git -c "http.extraHeader=Authorization: token $token" push --quiet --force "$repo" "HEAD:refs/heads/$branch"

# Kiln's own tokens, generated once.
admin=$(sed -n 's/^export KILN_TOKEN=//p' "$state/env" 2>/dev/null || true)
runner=$(sed -n 's/^export KILN_RUNNER_TOKEN=//p' "$state/env" 2>/dev/null || true)
[ -n "$admin" ] || admin=$(openssl rand -hex 32)
[ -n "$runner" ] || runner=$(openssl rand -hex 32)
cat > "$state/env" <<EOF
# Written by dev/forgejo.sh (just dev). Read by just dev-server, dev-runner
# and dev-trigger.
export DATABASE_URL=postgres://postgres:kiln@127.0.0.1:54329/postgres
export KILN_LISTEN=127.0.0.1:8090
export KILN_PUBLIC_URL=http://localhost:8090
export KILN_SERVER=http://localhost:8090
export KILN_STORAGE=file://$state/blobs
export KILN_GIT_PROTOCOLS=http
export KILN_TOKEN=$admin
export KILN_ADMIN_TOKEN=$admin
export KILN_RUNNER_TOKEN=$runner
export KILN_DEV_REPO=$repo
EOF
chmod 600 "$state/env" "$state/forgejo-token"
echo "Forgejo: $forge (user kiln), repository $repo at $(git rev-parse --short HEAD) on $branch"
echo "Next: just dev-server, then just dev-trigger"
