# The Docker daemon `docker: true` jobs get in Kiln's own tests: the
# default one (kiln_executor::DIND_IMAGE), pulling through the test
# registry (dev/start-test-services.sh) at MIRROR, the host's address on
# Docker's bridge, which every job's own network reaches. dockerd falls
# back to Docker Hub for what the registry doesn't have. Its own networks
# are moved off 172.17.0.0/16: its docker0 would otherwise take MIRROR's
# address inside the job's network namespace.
FROM docker:29.9.2-dind
ARG MIRROR
LABEL dev.kiln.mirror=$MIRROR
RUN mkdir -p /etc/docker \
 && printf '{"registry-mirrors": ["http://%s"], "insecure-registries": ["%s"], "bip": "10.212.0.1/24", "default-address-pools": [{"base": "10.213.0.0/16", "size": 24}]}\n' "$MIRROR" "$MIRROR" \
    > /etc/docker/daemon.json
