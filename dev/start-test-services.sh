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
#
# Prints the variables `just test` exports.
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
