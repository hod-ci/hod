# kiln-server, the kiln CLI and kiln-runner (ADR-0007, ADR-0008).
# Build: docker build -t kiln .
# The quick start (compose.yaml) runs it as the server and as a runner, next
# to Postgres.

# The CEL checker module (ADR-0002): Go is a build tool only.
FROM golang:1.27 AS celcheck
WORKDIR /src/celcheck
COPY celcheck/go.mod celcheck/go.sum ./
RUN go mod download
COPY celcheck/ ./
RUN GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -trimpath -ldflags="-s -w" -o /celcheck.wasm .
# The Go part of the third-party notices (.kiln/notices/).
COPY .kiln/notices/go.sh /src/.kiln/notices/go.sh
RUN cd /src && sh .kiln/notices/go.sh /celcheck-notices.txt

# The web UI (ui/, design/ui.md), which kiln-server embeds with its `ui`
# feature, and the notices of the npm packages it ships. Node is a build
# tool only.
FROM node:24-slim AS ui
WORKDIR /src/ui
RUN corepack enable
COPY ui/package.json ui/pnpm-lock.yaml ui/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY ui/ ./
COPY api/openapi.json /src/api/openapi.json
RUN pnpm build && node scripts/notices.mjs /ui-notices.txt

# kiln-runner for both Linux architectures, static (musl), for the server to
# hand out (KILN_RUNNER_DOWNLOADS) and for the image's own runner. Built on
# its own, without the CEL checker.
FROM rust:1.99 AS runners
WORKDIR /src
COPY . .
ARG KILN_VERSION
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    --mount=type=cache,target=/opt/kiln-dist \
    KILN_DIST_PACKAGES=kiln-runner sh .kiln/dist.sh "${KILN_VERSION:-0.0.0}" \
 && for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do \
        mkdir -p "/runners/$t" && cp "target/$t/release/kiln-runner" "/runners/$t/"; \
    done

FROM rust:1.99 AS build
WORKDIR /src
COPY . .
COPY --from=celcheck /celcheck.wasm /celcheck-notices.txt /
COPY --from=ui /src/ui/dist ui/dist
COPY --from=ui /ui-notices.txt /
# sqlx queries are checked against the committed .sqlx/ cache: no database
# at build time.
ENV KILN_CELCHECK_WASM=/celcheck.wasm SQLX_OFFLINE=true
ARG KILN_VERSION
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p kiln-server --features ui \
 && cp target/release/kiln-server /usr/local/bin/ \
 && { grep -aq 'id="root"' /usr/local/bin/kiln-server || { echo "kiln-server has no web UI built in"; exit 1; }; } \
 && cargo build --release --locked -p kiln \
 && cp target/release/kiln /usr/local/bin/ \
 && sh .kiln/notices/install-cargo-about.sh /usr/local/cargo/bin \
 && cat /celcheck-notices.txt /ui-notices.txt > /other-notices.txt \
 && sh .kiln/notices/notices.sh /THIRD-PARTY-NOTICES.txt /other-notices.txt --workspace

# What the runtime image needs a shell to make, which it has none of: the
# directory for blobs and state, owned by kiln (uid 10001), and the runners.
# The server hands these out (docs/content/self-hosting/runners.md); the image's own runner
# is the one for its architecture.
FROM debian:13-slim AS rootfs
COPY --from=runners /runners /rootfs/usr/share/kiln/runners
RUN install -d -o 10001 -g 10001 /rootfs/var/lib/kiln \
 && install -d /rootfs/usr/local/bin /rootfs/usr/share/doc/kiln /rootfs/usr/share/doc/docker-cli \
 && ln -s "/usr/share/kiln/runners/$(uname -m)-unknown-linux-musl/kiln-runner" /rootfs/usr/local/bin/kiln-runner \
 && test -x "/rootfs/usr/share/kiln/runners/$(uname -m)-unknown-linux-musl/kiln-runner"

# Distroless (KIL-89): glibc, ca-certificates and Kiln's binaries, no shell,
# no package manager and no git. Kiln fetches and checks out through
# gitoxide; jobs bring their own git in their images.
FROM gcr.io/distroless/cc-debian13
COPY --from=rootfs /rootfs/usr /usr
COPY --from=rootfs --chown=10001:10001 /rootfs/var/lib/kiln /var/lib/kiln
COPY --from=build /usr/local/bin/kiln-server /usr/local/bin/kiln /usr/local/bin/
# Licences: Kiln's own and those of the code compiled into it. The Debian
# packages of the base image carry theirs in /usr/share/doc/<package>/
# (docs/content/self-hosting/licences.md).
COPY LICENSE /usr/share/doc/kiln/
COPY LICENSES /usr/share/doc/kiln/LICENSES
COPY --from=build /THIRD-PARTY-NOTICES.txt /usr/share/doc/kiln/
# The runner starts job containers with the docker CLI, on the host's Docker
# through its socket (compose.yaml).
COPY --from=docker:29.9.2-cli /usr/local/bin/docker /usr/local/bin/docker
ADD --chmod=644 --checksum=sha256:2d81ea060825006fc8f3fe28aa5dc0ffeb80faf325b612c955229157b8c10dc0 \
    https://raw.githubusercontent.com/docker/cli/v29.9.2/LICENSE /usr/share/doc/docker-cli/LICENSE
ADD --chmod=644 --checksum=sha256:a8c869fbda819afb8d80e0ac19bac52e766bc6c19cb38cf94f52d64c4be2aab6 \
    https://raw.githubusercontent.com/docker/cli/v29.9.2/NOTICE /usr/share/doc/docker-cli/NOTICE
# Never root: blobs and state live in /var/lib/kiln, owned by kiln (10001,
# as before, so existing volumes keep working). The base image has no
# passwd entry for it, hence the numbers and HOME.
USER 10001:10001
ENV HOME=/var/lib/kiln
WORKDIR /var/lib/kiln
VOLUME /var/lib/kiln
EXPOSE 8080
ENTRYPOINT ["kiln-server"]
