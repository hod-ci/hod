set shell := ["bash", "-euo", "pipefail", "-c"]

# Kiln is written in Rust (ADR-0007). Go is a build tool only: it runs buf,
# pinned in tools/go.mod (`go tool -n` prints the cached binary's path), and
# builds the CEL checker module in celcheck/.
buf := `go -C tools tool -n buf`

# protoc plugins for Rust, installed into tools/rust/bin by `just tools`
buffa_version := "0.9.2"

# List recipes
default:
    @just --list

# Install the pinned protoc plugins into tools/rust/bin
tools:
    cargo install --locked --root tools/rust protoc-gen-buffa@{{buffa_version}} protoc-gen-buffa-packaging@{{buffa_version}}

# Generate Rust code from proto/ into crates/kiln-proto/src/gen
gen: tools
    rm -rf crates/kiln-proto/src/gen
    {{buf}} generate

# Fail if generated code is out of date with proto/
gen-check: gen
    git diff --exit-code --stat -- crates/kiln-proto/src/gen || { echo "generated code is out of date: run just gen"; exit 1; }

# Build cel-go's checker as a WebAssembly module (ADR-0002)
celcheck:
    mkdir -p target
    cd celcheck && GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -trimpath -ldflags="-s -w" -o ../target/celcheck.wasm .

# Build the protobuf descriptor image that CEL type-checks against
descriptors:
    mkdir -p target
    {{buf}} build -o target/kiln.binpb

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
test: celcheck descriptors
    cargo test --workspace

# Build everything
build: celcheck descriptors
    cargo build --workspace

# Full check; run before committing
check: gen-check lint test build
