# Kiln

Self-hosted, open-source CI/CD that feels like Linear, configures like Terraform, runs like Buildkite, and comes with an AI agent that understands your pipelines.

> **Status:** early development, private. "Kiln" is a working name.

## Develop

Kiln is written in Rust ([ADR-0007](docs/adr/0007-rust.md)). Needs Rust, Go 1.27+ (a build tool only: it runs buf and builds the CEL checker module) and [just](https://github.com/casey/just). buf and the protoc plugins are pinned (`tools/go.mod`, `just tools`).

```
just          # list recipes
just check    # generated code up to date, lint, clippy, tests, build; run before committing
just install  # install the kiln CLI into ~/.cargo/bin
```

Building without Go: `just celcheck` on a machine with Go, then `KILN_CELCHECK_WASM=target/celcheck.wasm cargo build`.

## Use

The CLI compiles a pipeline, type-checks every CEL expression, and shows what a run would do for an event. It finds `.kiln/pipeline.yaml` in the current directory or the repository root; `--file` picks another.

```
kiln validate                                   # report every problem with file:line:col
kiln plan                                       # push to the current branch
kiln plan --event pull_request --base master    # changed files from git diff master...HEAD
kiln plan --event tag --ref v1.2.0
kiln plan --event-file event.json               # a kiln.v1.Event in proto JSON
kiln compile                                    # the compiled IR as JSON
```

v0 supports `on` (push, pull_request), `vars`, and jobs with `needs`, `runs-on`, `image`, `env`, `if` and steps (`run`, `dir`, `env`, `if`, `cache.inputs`, `outputs`). Other keys from the design are rejected with "not supported in v0 yet".

The first run compiles the embedded CEL checker (about 2 s) and caches it in `~/.cache/kiln` (`$KILN_CACHE_DIR` overrides); later runs take a few milliseconds.

## Docs

| Doc | What's in it |
|---|---|
| [VISION.md](VISION.md) | Why Kiln exists, who it's for, principles, non-goals |
| [ARCHITECTURE.md](ARCHITECTURE.md) | System overview: server, runners, CLI, IR, caching, security |
| [docs/design/](docs/design/) | Detailed designs per area, starting with the [pipeline format](docs/design/pipeline-format.md) and [scheduling](docs/design/scheduling.md) |
| [docs/adr/](docs/adr/) | Numbered decision records |
| [docs/research/](docs/research/) | Prior art: how other CI systems are built |
| [docs/examples/](docs/examples/) | Example Kiln pipelines next to their GitHub Actions equivalents |
