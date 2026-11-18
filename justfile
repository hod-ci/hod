set shell := ["bash", "-euo", "pipefail", "-c"]

# Dev tools are pinned in tools/go.mod, so nothing needs a global install except just and Go.
buf := "go tool -modfile=tools/go.mod buf"

# List recipes
default:
    @just --list

# Generate Go code from proto/ into gen/
gen:
    rm -rf gen
    {{buf}} generate

# Format protos and Go code
fmt:
    {{buf}} format -w
    go fmt ./...

# Lint protos and Go code
lint:
    {{buf}} lint
    {{buf}} format --diff --exit-code
    go vet ./...

# Run Go tests
test:
    go test ./...

# Check protos for breaking changes against a git branch
breaking against="master":
    {{buf}} breaking --against '.git#branch={{against}}'

# Build the CLI into bin/
build:
    go build -o bin/kiln ./cmd/kiln

# Fail if gen/ is out of date with proto/ (without touching gen/)
gen-check:
    tmp=$(mktemp -d) && trap 'rm -rf "$tmp"' EXIT && \
      {{buf}} generate -o "$tmp" && \
      diff -r "$tmp/gen" gen > /dev/null || { echo "gen/ is out of date: run just gen"; exit 1; }

# Full check: generated code up to date, lint, test, build
check: gen-check lint test build
