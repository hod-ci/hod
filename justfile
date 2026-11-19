set shell := ["bash", "-euo", "pipefail", "-c"]

# Kiln is written in Rust (ADR-0007). Go is a build tool only: it runs buf,
# pinned in tools/go.mod (`go tool -n` prints the cached binary's path), and
# builds the CEL checker module in celcheck/ (kiln-cel's build.rs runs it).
buf := `go -C tools tool -n buf`

# protoc plugins for Rust (buffa messages, connect-rust services), installed
# into tools/rust/bin by `just tools`
buffa_version := "0.9.2"
connect_version := "0.9.0"

# List recipes
default:
    @just --list

# Install the pinned protoc plugins into tools/rust/bin
tools:
    cargo install --quiet --locked --root tools/rust protoc-gen-buffa@{{buffa_version}} protoc-gen-buffa-packaging@{{buffa_version}}
    cargo install --quiet --locked --root tools/rust connectrpc-codegen@{{connect_version}}

# Generate Rust code and the descriptor image from proto/ into crates/kiln-proto
gen: tools
    rm -rf crates/kiln-proto/src/gen crates/kiln-proto/src/connect
    {{buf}} generate
    {{buf}} build --exclude-source-info -o crates/kiln-proto/descriptors.binpb

# Fail if generated code is out of date with proto/
gen-check: gen
    git diff --exit-code --stat -- crates/kiln-proto/src/gen crates/kiln-proto/src/connect crates/kiln-proto/descriptors.binpb || { echo "generated code is out of date: run just gen"; exit 1; }

# Build cel-go's checker as a WebAssembly module (ADR-0002). Cargo builds it
# by itself (crates/kiln-cel/build.rs); this is for CI jobs without Go, which
# pass the result in KILN_CELCHECK_WASM.
celcheck:
    mkdir -p target
    cd celcheck && GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -trimpath -ldflags="-s -w" -o ../target/celcheck.wasm .

# Format protos and Rust code
fmt:
    {{buf}} format -w
    cargo fmt --all

# Lint protos and Rust code
lint:
    {{buf}} lint
    {{buf}} format --diff --exit-code
    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings

# Check protos for breaking changes against a git branch
breaking against="master":
    {{buf}} breaking --against '.git#branch={{against}}'

# Run tests
test:
    cargo test --workspace

# Build everything
build:
    cargo build --workspace

# Install the kiln CLI into ~/.cargo/bin
install:
    cargo install --locked --path crates/kiln

# Full check; run before committing
check: gen-check lint test build
