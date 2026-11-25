#!/usr/bin/env bash
# Starts what Kiln's tests need before they build (docs/design/testing.md,
# section 3), so it is ready by the time they run: `just test` runs this
# first. Idempotent and quick when everything is up.
#
# - kiln-test-registry (127.0.0.1:54333): a registry the job daemons of
#   `docker: true` tests use as their mirror, through the kiln-test-dind
#   image. Each job's daemon starts empty, and pulling the same images
#   from Docker Hub for every test ran into its rate limit (429). The
#   registry is filled from this machine's own images, so it works even
#   while Docker Hub refuses pulls, and kept in a volume between runs.
#   Job daemons are on networks of their own, where 127.0.0.1 is the job:
#   they reach a read-only copy, kiln-test-registry-bridge, on the host's
#   address on Docker's bridge (172.17.0.1), which isn't reachable from
#   the LAN. Registry mirrors in the runner itself are KIL-84.
# - kiln-test-gitlab (http://127.0.0.1:54332): GitLab CE for the GitLab
#   tests (kiln_server::testing::GitLabServer), on the host's network so
#   its webhooks reach test servers on localhost. Its first start takes
#   minutes, so it is started here, before the build, and kept, with its
#   data in volumes. Settings follow GitLab's memory-constrained guide
#   (about 2.5 GB of RAM), with Puma off port 8080 and no sshd.
#
# `start-test-services.sh gitlab` starts only GitLab (the test harness
# does, when it isn't running). Prints the variables `just test` exports.
set -euo pipefail

root=$(git rev-parse --show-toplevel)
registry=kiln-test-registry
port=54333
gateway=$(docker network inspect bridge --format '{{(index .IPAM.Config 0).Gateway}}')
mirror=$gateway:$port
dind_image=kiln-test-dind:29.9.2-3
# Images jobs pull inside their own Docker daemon in the tests.
images=(alpine:3.22 nginx:1.29-alpine)

running() { [ "$(docker inspect --format '{{.State.Running}}' "$1" 2>/dev/null)" = true ]; }

gitlab_image=gitlab/gitlab-ce:19.6.2-ce.0
gitlab_port=54332
start_gitlab() {
    running kiln-test-gitlab && return
    if docker inspect kiln-test-gitlab >/dev/null 2>&1 \
        && [ "$(docker inspect --format '{{.Config.Image}}' kiln-test-gitlab)" = "$gitlab_image" ]; then
        docker start kiln-test-gitlab >/dev/null
        return
    fi
    docker rm -f kiln-test-gitlab >/dev/null 2>&1 || true
    local config
    config=$(cat <<RUBY
external_url 'http://127.0.0.1:$gitlab_port'
gitlab_rails['initial_root_password'] = 'Kn7qZr4-Xw9vLp2m-Tb6sHy3d'
gitlab_rails['application_settings_cache_seconds'] = 0
gitlab_rails['usage_ping_enabled'] = false
gitlab_rails['webhook_timeout'] = 10
gitlab_rails['env'] = { 'MALLOC_CONF' => 'dirty_decay_ms:1000,muzzy_decay_ms:1000' }
puma['worker_processes'] = 0
puma['listen'] = '127.0.0.1'
puma['port'] = 54341
sidekiq['concurrency'] = 5
sidekiq['metrics_enabled'] = false
prometheus_monitoring['enable'] = false
gitlab_workhorse['prometheus_listen_addr'] = ''
gitaly['env'] = { 'GITALY_COMMAND_SPAWN_MAX_PARALLEL' => '2', 'MALLOC_CONF' => 'dirty_decay_ms:1000,muzzy_decay_ms:1000' }
gitlab_kas['enable'] = false
registry['enable'] = false
gitlab_pages['enable'] = false
nginx['status']['enable'] = false
letsencrypt['enable'] = false
RUBY
)
    docker run -d --name kiln-test-gitlab --label dev.kiln.test=true \
        --network host --shm-size 256m \
        -e GITLAB_DISABLE_OPENSSH=true -e GITLAB_OMNIBUS_CONFIG="$config" \
        -v kiln-test-gitlab-config:/etc/gitlab -v kiln-test-gitlab-data:/var/opt/gitlab \
        -v kiln-test-gitlab-logs:/var/log/gitlab \
        "$gitlab_image" >/dev/null
}

if [ "${1:-}" = gitlab ]; then
    start_gitlab
    exit
fi
start_gitlab

# Both on the host's network, listening on one address each; their debug
# listeners (:5001 by default, every interface) on localhost.
if ! running "$registry"; then
    docker rm -f "$registry" >/dev/null 2>&1 || true
    docker run -d --name "$registry" --label dev.kiln.test=true --network host \
        -e REGISTRY_HTTP_ADDR="127.0.0.1:$port" -e REGISTRY_HTTP_DEBUG_ADDR=127.0.0.1:54335 \
        -v kiln-test-registry:/var/lib/registry registry:3 >/dev/null
fi
if ! running "$registry-bridge"; then
    docker rm -f "$registry-bridge" >/dev/null 2>&1 || true
    docker run -d --name "$registry-bridge" --label dev.kiln.test=true --network host \
        -e REGISTRY_HTTP_ADDR="$mirror" -e REGISTRY_HTTP_DEBUG_ADDR=127.0.0.1:54336 \
        -v kiln-test-registry:/var/lib/registry:ro registry:3 >/dev/null
fi
for _ in $(seq 50); do
    curl -sf "http://127.0.0.1:$port/v2/" >/dev/null && break
    sleep 0.2
done

for image in "${images[@]}"; do
    name=${image%%:*} tag=${image#*:}
    if curl -sf -o /dev/null \
        -H 'Accept: application/vnd.docker.distribution.manifest.v2+json' \
        -H 'Accept: application/vnd.oci.image.manifest.v1+json' \
        "http://127.0.0.1:$port/v2/library/$name/manifests/$tag"; then
        continue
    fi
    docker image inspect "$image" >/dev/null 2>&1 || docker pull --quiet "$image" >/dev/null
    docker tag "$image" "127.0.0.1:$port/library/$image"
    docker push --quiet "127.0.0.1:$port/library/$image" >/dev/null
    docker rmi "127.0.0.1:$port/library/$image" >/dev/null
done

if [ "$(docker image inspect --format '{{index .Config.Labels "dev.kiln.mirror"}}' "$dind_image" 2>/dev/null)" != "$mirror" ]; then
    docker build --quiet --network host --build-arg "MIRROR=$mirror" -t "$dind_image" "$root/dev/test-dind" >/dev/null
fi

echo "KILN_DIND_IMAGE=$dind_image"
