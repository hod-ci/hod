# Kiln

Self-hosted, open-source CI/CD that feels like Linear, configures like Terraform, runs like Buildkite, and comes with an AI agent that understands your pipelines.

> **Status:** early development, private. "Kiln" is a working name.

## Develop

Kiln is written in Rust ([ADR-0007](docs/adr/0007-rust.md)). The first Go prototype (pipeline compiler and `kiln plan`) was removed. Its last version is commit `1ebe3ee`, and the Rust port is in progress, so there is no runnable code yet.

Needs Rust, Go 1.27+ (a build tool only: it runs buf and builds the CEL checker module) and [just](https://github.com/casey/just). buf is pinned in `tools/go.mod`.

```
just          # list recipes
just check    # lint protos and build the descriptor image; run before committing
```

## Docs

| Doc | What's in it |
|---|---|
| [VISION.md](VISION.md) | Why Kiln exists, who it's for, principles, non-goals |
| [ARCHITECTURE.md](ARCHITECTURE.md) | System overview: server, runners, CLI, IR, caching, security |
| [docs/design/](docs/design/) | Detailed designs per area, starting with the [pipeline format](docs/design/pipeline-format.md) and [scheduling](docs/design/scheduling.md) |
| [docs/adr/](docs/adr/) | Numbered decision records |
| [docs/research/](docs/research/) | Prior art: how other CI systems are built |
| [docs/examples/](docs/examples/) | Example Kiln pipelines next to their GitHub Actions equivalents |
