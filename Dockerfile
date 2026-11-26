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

FROM rust:1.99 AS build
WORKDIR /src
COPY . .
COPY --from=celcheck /celcheck.wasm /celcheck.wasm
# sqlx queries are checked against the committed .sqlx/ cache: no database
# at build time.
ENV KILN_CELCHECK_WASM=/celcheck.wasm SQLX_OFFLINE=true
ARG KILN_VERSION
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p kiln-server -p kiln \
 && cargo build --release --locked -p kiln-runner \
 && cp target/release/kiln-server target/release/kiln target/release/kiln-runner /usr/local/bin/

FROM debian:13-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --create-home --home-dir /var/lib/kiln kiln
COPY --from=build /usr/local/bin/kiln-server /usr/local/bin/kiln /usr/local/bin/kiln-runner /usr/local/bin/
# The runner starts job containers with the docker CLI, on the host's Docker
# through its socket (compose.yaml).
COPY --from=docker:29.9.2-cli /usr/local/bin/docker /usr/local/bin/docker
# Never root: blobs and state live in /var/lib/kiln, owned by kiln.
USER kiln
WORKDIR /var/lib/kiln
VOLUME /var/lib/kiln
EXPOSE 8080
ENTRYPOINT ["kiln-server"]
