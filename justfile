set shell := ["bash", "-euo", "pipefail", "-c"]

# Kiln is written in Rust (ADR-0007). Go is a build tool only: it runs buf,
# pinned in tools/go.mod (`go tool -n` prints the cached binary's path). Rust
# recipes (cargo build, test, clippy) and code generation return with the Rust
# workspace.
buf := `go -C tools tool -n buf`

# List recipes
default:
    @just --list

# Format protos
fmt:
    {{buf}} format -w

# Lint protos
lint:
    {{buf}} lint
    {{buf}} format --diff --exit-code

# Check protos for breaking changes against a git branch
breaking against="master":
    {{buf}} breaking --against '.git#branch={{against}}'

# Build the protobuf descriptor image that CEL type-checks against
descriptors:
    mkdir -p target
    {{buf}} build -o target/kiln.binpb

# Full check; run before committing
check: lint descriptors
