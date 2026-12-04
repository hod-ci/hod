set shell := ["bash", "-euo", "pipefail", "-c"]

# Hod is written in Rust (ADR-0007). Go is a build tool only: it runs buf,
# pinned in tools/go.mod (`go tool -n` prints the cached binary's path), and
# builds the CEL checker module in celcheck/ (hod-cel's build.rs runs it).
buf := `go -C tools tool -n buf`
# OpenAPI breaking-change checks for the REST API (design/rest-api.md)
oasdiff := `go -C tools tool -n oasdiff`

# protoc plugins for Rust (buffa messages, connect-rust services), installed
# into tools/rust/bin by `just tools`
buffa_version := "0.9.2"
connect_version := "0.9.0"
sqlx_version := "0.9.1"
# Also pinned, with checksums, in .hod/install-nextest.sh (the pipeline).
nextest_version := "0.9.152"
insta_version := "1.49.0"
llvm_cov_version := "0.9.2"
sweep_version := "0.8.0"

# The dev database started by `just db` (ADR-0008). With HOD_DOCKER_NETWORK=host
# it uses the host network, for machines where Docker's bridge network fails.
db_url := "postgres://postgres:hod@127.0.0.1:54329/postgres"

# List recipes
default:
    @just --list

# Install the pinned protoc plugins into tools/rust/bin
tools:
    cargo install --quiet --locked --root tools/rust protoc-gen-buffa@{{buffa_version}} protoc-gen-buffa-packaging@{{buffa_version}}
    cargo install --quiet --locked --root tools/rust connectrpc-codegen@{{connect_version}}
    cargo install --quiet --locked --root tools/rust sqlx-cli@{{sqlx_version}} --no-default-features --features postgres,rustls
    cargo install --quiet --locked --root tools/rust --target-dir target/tools cargo-nextest@{{nextest_version}}
    cargo install --quiet --locked --root tools/rust --target-dir target/tools cargo-insta@{{insta_version}}
    cargo install --quiet --locked --root tools/rust --target-dir target/tools cargo-llvm-cov@{{llvm_cov_version}}
    cargo install --quiet --locked --root tools/rust --target-dir target/tools cargo-sweep@{{sweep_version}}
    rustup component add llvm-tools-preview

# Generate Rust code from proto/: the IR and its descriptor image into
# crates/hod-proto, the runner protocol into crates/hod-runner-proto
gen: tools
    rm -rf crates/hod-proto/src/gen crates/hod-runner-proto/src/gen crates/hod-runner-proto/src/connect
    {{buf}} generate
    {{buf}} generate --template buf.gen.runner.yaml
    {{buf}} build --exclude-source-info --path proto/hod/v1 -o crates/hod-proto/descriptors.binpb

# Fail if generated code is out of date with proto/
gen-check: gen
    git diff --exit-code --stat -- crates/hod-proto/src/gen crates/hod-proto/descriptors.binpb crates/hod-runner-proto/src/gen crates/hod-runner-proto/src/connect || { echo "generated code is out of date: run just gen"; exit 1; }

# Write the REST API's OpenAPI document (api/openapi.json) from the code
openapi:
    cargo run --quiet -p hod-server -- openapi > api/openapi.json

# The web UI (ui/, design/ui.md) needs Node 24+ and pnpm 11+; Rust
# work doesn't. Install its packages
ui-install:
    cd ui && pnpm install --frozen-lockfile

# Vite's dev server on localhost:5173, forwarding /api to `just dev-server`
# (HOD_DEV_SERVER to point elsewhere); sign in with `hod ui` or the token
ui-dev: ui-install
    cd ui && pnpm dev

# Build ui/dist, which `cargo build -p hod-server --features ui` embeds
ui-build: ui-install
    cd ui && pnpm build

# Regenerate the UI's API types (ui/src/api/schema.d.ts) from api/openapi.json
ui-types: ui-install
    cd ui && pnpm types

# The UI end to end in Chromium (ui/e2e): the server with the UI built in,
# on a fresh test database (hod-server's ui_e2e example). Needs the test
# services (dev/start-test-services.sh); installs Playwright's Chromium.
ui-e2e: ui-build
    cd ui && pnpm exec playwright install --only-shell chromium && pnpm e2e

# Lint, type-check and test the UI, check its licences, and fail if its API
# types are out of date with api/openapi.json
ui-check: ui-install
    cd ui && pnpm check && pnpm test && pnpm licences && pnpm types
    git diff --exit-code --stat -- ui/src/api/schema.d.ts || { echo "the UI's API types are out of date: run just ui-types"; exit 1; }

# The docs site (docs/, design/docs-site.md), built with Rspress; needs
# Node 24+ and pnpm 11+ like the UI. Install its packages
docs-install:
    cd docs && pnpm install --frozen-lockfile

# The docs site's dev server, with live reload
docs-dev: docs-install
    cd docs && pnpm dev

# Build the docs site into docs/doc_build; fails on dead links and anchors
docs-build: docs-install
    cd docs && pnpm build

# Lint and type-check the docs site, check its licences, and build it
docs-check: docs-install
    cd docs && pnpm check && pnpm licences && pnpm build

# Build the docs site and serve it as Cloudflare will (wrangler dev, no login)
docs-serve: docs-build
    cd docs && pnpm serve

# Build and deploy the docs site to docs.hod.sh, from a clean main that is origin/main (design/docs-site.md)
docs-deploy: docs-install
    #!/usr/bin/env bash
    set -euo pipefail
    [ "$(git branch --show-current)" = main ] || { echo "docs-deploy: deploy from main"; exit 1; }
    git diff --quiet HEAD || { echo "docs-deploy: commit or stash local changes first"; exit 1; }
    [ -z "$(git ls-files --others --exclude-standard -- docs/content docs/theme docs/scripts)" ] || { echo "docs-deploy: untracked files in docs/"; exit 1; }
    git fetch --quiet origin main
    [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || { echo "docs-deploy: main is not origin/main"; exit 1; }
    cd docs
    pnpm build
    # --strict refuses if the Worker was changed outside this recipe (the dashboard).
    pnpm exec wrangler deploy --strict --tag "$(git rev-parse --short=12 HEAD)" --message "$(git log -1 --format=%s)"

# Write the CLI's and the runner's Markdown references (docs/content/reference/cli.md,
# runner.md) and the CLI's man pages (target/man) from their command trees
cli-docs:
    cargo run --quiet -p hod -- __docs --markdown docs/content/reference/cli.md --man target/man
    cargo run --quiet -p hod-runner -- __docs --markdown docs/content/reference/runner.md

# Build cel-go's checker as a WebAssembly module (ADR-0002). Cargo builds it
# by itself (crates/hod-cel/build.rs); this is for CI jobs without Go, which
# pass the result in HOD_CELCHECK_WASM.
celcheck:
    mkdir -p target
    cd celcheck && GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -trimpath -ldflags="-s -w" -o ../target/celcheck.wasm .

# Start the dev Postgres (hod-dev-postgres), apply migrations, print its URL
db:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -z "$(docker ps -q --filter name=^hod-dev-postgres$ --filter status=running)" ]; then
        docker rm -f hod-dev-postgres >/dev/null 2>&1 || true
        if [ "${HOD_DOCKER_NETWORK:-}" = host ]; then
            docker run -d --name hod-dev-postgres --network host -e PGPORT=54329 -e POSTGRES_PASSWORD=hod postgres:18 -c listen_addresses=127.0.0.1 >/dev/null
        else
            docker run -d --name hod-dev-postgres -p 127.0.0.1:54329:5432 -e POSTGRES_PASSWORD=hod postgres:18 >/dev/null
        fi
    fi
    until docker exec hod-dev-postgres pg_isready -U postgres >/dev/null 2>&1; do sleep 0.5; done
    tools/rust/bin/sqlx migrate run --source crates/hod-store/migrations --database-url {{db_url}} >/dev/null
    echo "DATABASE_URL={{db_url}}"

# The dev environment: the dev Postgres (just db) and a Forgejo with Hod's
# repository pushed to it and a webhook to the dev server (dev/forgejo.sh).
# Hod itself runs from cargo on this machine: just dev-server and
# just dev-runner, then just dev-push.
dev: db
    dev/forgejo.sh

# Run hod-server against the dev environment, on localhost:8090; with the
# dev GitHub App too, once just dev-github-setup has written .dev/github-app.env
dev-server *args:
    #!/usr/bin/env bash
    set -euo pipefail
    . .dev/env
    if [ -f .dev/github-app.env ]; then
        set -a; . .dev/github-app.env; set +a
        case ",$HOD_GIT_PROTOCOLS," in *,https,*) ;; *) export HOD_GIT_PROTOCOLS="$HOD_GIT_PROTOCOLS,https" ;; esac
    fi
    cargo run -p hod-server -- {{args}}

# Register a GitHub App for the dev server (hod github setup) whose webhooks
# go to RELAY, a public URL that forwards them to the dev server (CONTRIBUTING.md)
[positional-arguments]
dev-github-setup relay *args:
    . .dev/env && relay="$1" && shift && cargo run --quiet -p hod -- github setup --server "$HOD_PUBLIC_URL" --webhook-url "$relay" --out .dev "$@"

# Run a protected runner for the dev server (main's jobs), allowed to give
# jobs a Docker daemon (Hod's own tests need one), on the host network
# (dev-machine-friendly)
dev-runner *args:
    . .dev/env && cargo run -p hod-runner -- start --server "$HOD_SERVER" --allow-docker --network host --work-dir "$PWD/.dev/runner" --state-dir "$PWD/.dev/runner-state" {{args}}

# Run an unprotected runner for the dev server: other branches' and pull
# requests' jobs (KIL-198). On one dev machine both kinds share the host,
# which is fine for your own code only
dev-runner-unprotected *args:
    . .dev/env && HOD_RUNNER_TOKEN="$HOD_RUNNER_TOKEN_UNPROTECTED" cargo run -p hod-runner -- start --server "$HOD_SERVER" --allow-docker --network host --work-dir "$PWD/.dev/runner-unprotected" --state-dir "$PWD/.dev/runner-unprotected-state" {{args}}

# Push HEAD to the dev Forgejo: its webhook starts a run on the dev server
dev-push:
    . .dev/env && git -c "http.extraHeader=Authorization: token $HOD_FORGEJO_TOKEN" push --force "$HOD_DEV_REPO" "HEAD:refs/heads/$(git rev-parse --abbrev-ref HEAD | sed 's/^HEAD$/main/')"

# Push HEAD to the dev Forgejo and start a run of it, on the branch it was
# pushed to (a manual run's commit must be its ref's tip)
dev-trigger: dev
    . .dev/env && cargo run --quiet -p hod -- run trigger --repo "$HOD_DEV_REPO" --sha "$(git rev-parse HEAD)" --ref "$(git rev-parse --abbrev-ref HEAD | sed 's/^HEAD$/main/')"

# Regenerate sqlx's offline query cache (.sqlx/) after changing queries or migrations
sqlx-prepare: db
    DATABASE_URL={{db_url}} PATH="$PWD/tools/rust/bin:$PATH" cargo sqlx prepare --workspace -- --all-targets

# Fail if .sqlx/ is out of date with the queries or migrations
sqlx-check: db
    DATABASE_URL={{db_url}} PATH="$PWD/tools/rust/bin:$PATH" cargo sqlx prepare --workspace --check -- --all-targets

# Install the git hooks in prek.toml (pre-commit: file hygiene, secret
# scanning and rustfmt; pre-push: clippy). Needs prek and curl on PATH, see
# CONTRIBUTING.md.
hooks:
    prek install

# Format protos and Rust code
fmt:
    {{buf}} format -w
    cargo fmt --all

# Build hod/egress-guard's image: the guard as a static binary (built in
# rust:alpine, as this user), with nft and ip (components/egress-guard).
egress-guard-image tag="hod-egress-guard:dev":
    mkdir -p target/egress-guard/out
    docker run --rm --network host --user "$(id -u):$(id -g)" \
        -v "$PWD":/src -v "$HOME/.cargo/registry":/tmp/cargo/registry -w /src \
        -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/src/target/egress-guard \
        rust:1-alpine cargo build --quiet --locked --release -p hod-egress-guard
    cp target/egress-guard/release/hod-egress-guard target/egress-guard/out/
    docker build --quiet --network host -t {{tag}} -f components/egress-guard/Dockerfile target/egress-guard/out

# Lint protos and Rust code
lint: runner-deps
    {{buf}} lint
    {{buf}} format --diff --exit-code
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    sh .hod/no-string-errors.sh
    sh .hod/no-git-cli.sh
    sh .hod/no-old-name.sh

# Fail if hod-runner links the CEL checker (wasmtime): jobs arrive compiled,
# so the runner only evaluates. Build it on its own (-p hod-runner) to get
# that: a workspace build unifies features and turns the checker back on.
runner-deps:
    sh .hod/runner-deps.sh

# Lint the Postgres migrations with squawk (.squawk.toml; CONTRIBUTING.md,
# Migrations): locks that would block traffic on a big table
lint-migrations:
    sh .hod/components/install-squawk/install.sh tools/rust/bin >/dev/null
    tools/rust/bin/squawk crates/hod-store/migrations/*.sql

# Check the licence rules (deny.toml, LICENSE): permissive dependencies
# only, and the CLI never links the AGPL server crates
deny:
    sh .hod/install-cargo-deny.sh tools/rust/bin >/dev/null
    tools/rust/bin/cargo-deny check licenses bans sources

# Scan every commit for secrets (.gitleaks.toml); the hook scans only
# staged changes and the pipeline only the tree
secrets:
    sh .hod/gitleaks.sh git --redact --no-banner --verbose .

# Check protos and the REST API (api/openapi.json) for breaking changes
# against a git branch
breaking against="main":
    {{buf}} breaking --against '.git#branch={{against}}'
    if git cat-file -e '{{against}}:api/openapi.json' 2>/dev/null; then \
        mkdir -p target && git show '{{against}}:api/openapi.json' > target/openapi-base.json && \
        {{oasdiff}} breaking target/openapi-base.json api/openapi.json --fail-on ERR; \
    else echo "{{against}} has no api/openapi.json: nothing to compare"; fi

# Delete the oldest build files in target/ until it holds at most MAX
# (cargo-sweep; 25GB). Old builds pile up as dependencies and features
# change: target/ grew to 46 GB in a day and a half. just test runs this at
# most once a day.
sweep max="25GB": tools
    PATH="$PWD/tools/rust/bin:$PATH" cargo sweep --maxsize {{max}}
    mkdir -p target && touch target/.swept

# Run tests with cargo-nextest (.config/nextest.toml), then doc tests, which
# nextest doesn't run. Docker and Postgres tests must run here, not skip:
# they fail if either is missing (HOD_REQUIRE_DOCKER, HOD_REQUIRE_DB).
# Pass nextest arguments to narrow it down: just test -E 'test(runner)'.
# dev/start-test-services.sh starts what the tests need first, so it is up
# by the time they have built.
test *args: tools
    #!/usr/bin/env bash
    set -euo pipefail
    # At most once a day, before building: old builds pile up in target/
    # as dependencies and features change.
    if [ -z "$(find target/.swept -mtime -1 2>/dev/null)" ]; then just sweep; fi
    services=$(dev/start-test-services.sh); set -a; eval "$services"; set +a
    export HOD_REQUIRE_DOCKER=1 HOD_REQUIRE_DB=1 PATH="$PWD/tools/rust/bin:$PATH"
    cargo nextest run --workspace {{args}}
    cargo test --workspace --doc

# Record the webhook payloads a real Forgejo sends (pushes, tags, pull
# requests, a fork's pull request) into hod-forge's test fixtures, by running
# the Forgejo end-to-end test (crates/hod/tests/it/forgejo.rs). Then review
# the conversion snapshots: just snapshots.
record-forgejo-fixtures: tools
    rm -rf crates/hod-forge/tests/fixtures/forgejo
    HOD_RECORD_FIXTURES="$PWD/crates/hod-forge/tests/fixtures/forgejo" HOD_REQUIRE_DOCKER=1 HOD_REQUIRE_DB=1 \
        PATH="$PWD/tools/rust/bin:$PATH" cargo nextest run -p hod -p hod-runner -E 'test(forgejo::)'

# Record the webhook payloads a real GitLab sends (pushes, an annotated
# tag, a deleted branch, merge requests, one from a fork) into hod-forge's
# test fixtures, by running the GitLab end-to-end tests
# (crates/hod/tests/it/gitlab.rs) against hod-test-gitlab. Then review the
# conversion snapshots: just snapshots.
record-gitlab-fixtures: tools
    #!/usr/bin/env bash
    set -euo pipefail
    services=$(dev/start-test-services.sh); set -a; eval "$services"; set +a
    rm -rf crates/hod-forge/tests/fixtures/gitlab
    HOD_RECORD_FIXTURES="$PWD/crates/hod-forge/tests/fixtures/gitlab" HOD_REQUIRE_DOCKER=1 HOD_REQUIRE_DB=1 \
        PATH="$PWD/tools/rust/bin:$PATH" cargo nextest run -p hod -p hod-runner -E 'test(gitlab::)'

# Fuzz the targets in fuzz/ (cargo-fuzz, a pinned nightly toolchain) for
# SECONDS each, or only the targets named: just fuzz 60 webhook_parse
fuzz seconds="60" *targets:
    sh .hod/fuzz.sh {{seconds}} {{targets}}

# Mutation testing (.cargo/mutants.toml): mutants of the code changed since
# BASE that no test catches, or pass cargo-mutants arguments after it:
# just mutants main, just mutants main --shard 0/8 (shards count from 0). The report is in
# mutants.out/.
mutants base="main" *args:
    #!/usr/bin/env bash
    set -euo pipefail
    services=$(dev/start-test-services.sh); set -a; eval "$services"; set +a
    export HOD_REQUIRE_DOCKER=1 HOD_REQUIRE_DB=1
    mkdir -p target
    git diff "{{base}}...HEAD" > target/mutants.diff
    sh .hod/mutants.sh --in-diff target/mutants.diff {{args}}

# Line and region coverage of the test suite (cargo-llvm-cov over nextest),
# as target/coverage/html/index.html and target/coverage/lcov.info. A
# report, not a gate. Its instrumented build is in target/llvm-cov-target.
coverage *args: tools
    #!/usr/bin/env bash
    set -euo pipefail
    services=$(dev/start-test-services.sh); set -a; eval "$services"; set +a
    export HOD_REQUIRE_DOCKER=1 HOD_REQUIRE_DB=1 PATH="$PWD/tools/rust/bin:$PATH"
    cargo llvm-cov nextest --workspace --no-report --no-fail-fast {{args}}
    # Generated protobuf code is most of the lines and is tested upstream.
    ignore='hod-proto/src/(gen|connect)/'
    cargo llvm-cov report --ignore-filename-regex "$ignore" --html --output-dir target/coverage
    cargo llvm-cov report --ignore-filename-regex "$ignore" --lcov --output-path target/coverage/lcov.info
    cargo llvm-cov report --ignore-filename-regex "$ignore" --summary-only | tail -1

# Run the tests, then review changed snapshots one by one (cargo-insta).
# Accept a change only when it is intended (design/testing.md, section 2).
snapshots: tools
    HOD_REQUIRE_DOCKER=1 HOD_REQUIRE_DB=1 PATH="$PWD/tools/rust/bin:$PATH" cargo insta test --workspace --test-runner nextest || true
    PATH="$PWD/tools/rust/bin:$PATH" cargo insta review

# Build everything
build:
    cargo build --workspace

# Install the hod CLI into ~/.cargo/bin
install:
    cargo install --locked --path crates/hod

# Full check; run before committing
check: gen-check sqlx-check lint lint-migrations deny test build

# Tags v<version> on main, builds the release archives with Hod's own
# `dist` job (hod local run, from a clean worktree of the tag), pushes the tag to
# the `github` remote (hod-ci/hod) and creates a GitHub release with
# the archives, SHA256SUMS and install.sh. Versions with a pre-release part
# (0.0.1-alpha.1) become pre-releases. Extra arguments go to hod local run.
# Release the hod CLI on GitHub: just release 0.0.1-alpha.1 [--network host]
release version *hod_run_args:
    #!/usr/bin/env bash
    set -euo pipefail
    version={{version}}
    tag=v$version
    [ "$(git branch --show-current)" = main ] || { echo "release from main"; exit 1; }
    git diff --quiet HEAD || { echo "commit or stash your changes first"; exit 1; }
    git fetch --quiet github
    [ "$(git rev-parse HEAD)" = "$(git rev-parse github/main)" ] || { echo "push main to github first"; exit 1; }
    if git rev-parse -q --verify "refs/tags/$tag" >/dev/null || git ls-remote --exit-code --tags github "refs/tags/$tag" >/dev/null; then
        echo "$tag exists already"; exit 1
    fi
    command -v gh >/dev/null || { echo "the release needs the GitHub CLI (gh)"; exit 1; }
    cargo build --quiet -p hod
    hod=$PWD/target/debug/hod
    tmp=$(mktemp -d)
    pushed=0
    # Until the tag is pushed, a failed or interrupted release deletes it, so
    # the release can be retried.
    cleanup() {
        git worktree remove --force "$tmp/src" 2>/dev/null || true
        rm -rf "$tmp"
        [ "$pushed" = 1 ] || git tag -d "$tag" >/dev/null 2>&1 || true
    }
    trap cleanup EXIT
    git tag -a "$tag" -m "hod $version"
    # Build from exactly what is tagged: a worktree has no untracked files.
    git worktree add --quiet --detach "$tmp/src" "$tag"
    if ! (cd "$tmp/src" && "$hod" local run --event tag --ref "$tag" --job dist --files "$tmp/out" {{hod_run_args}}); then
        echo "the dist job failed; $tag was deleted"; exit 1
    fi
    git push --quiet github "refs/tags/$tag"
    pushed=1
    prerelease=()
    [[ $version == *-* ]] && prerelease=(--prerelease)
    gh release create "$tag" -R hod-ci/hod --verify-tag "${prerelease[@]}" --title "hod $version" \
        --notes "Static Linux binaries of the hod CLI and hod-runner (x86_64 and aarch64). Install with: \`gh release download $tag -R hod-ci/hod -p install.sh -O - | HOD_VERSION=$version sh\`. See docs/content/index.md." \
        "$tmp"/out/dist/dist/*.tar.gz "$tmp/out/dist/dist/SHA256SUMS" install.sh
