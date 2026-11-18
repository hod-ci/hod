# Kiln

Self-hosted, open-source CI/CD that feels like Linear, configures like Terraform, runs like Buildkite, and comes with an AI agent that understands your pipelines.

> **Status:** early development, private. "Kiln" is a working name.

## Develop

Needs Go 1.27+ and [just](https://github.com/casey/just). Everything else (buf, protoc plugins) is pinned in `tools/go.mod`.

```
just          # list recipes
just check    # generate, lint, test, build; run before committing
```

Try the compiler on Kiln's own pipeline (`.kiln/pipeline.yaml`):

```
go run ./cmd/kiln validate
go run ./cmd/kiln plan                                   # push to the current branch
go run ./cmd/kiln plan --event pull_request --base master --changed proto/kiln/v1/event.proto
go run ./cmd/kiln plan --event tag --ref v1.2.0
```

v0 supports `on` (push, pull_request), `vars`, and jobs with `needs`, `runs-on`, `image`, `env`, `if` and steps (`run`, `dir`, `env`, `if`, `cache.inputs`, `outputs`). Other keys from the design are rejected with "not supported in v0 yet".

## Docs

| Doc | What's in it |
|---|---|
| [VISION.md](VISION.md) | Why Kiln exists, who it's for, principles, non-goals |
| [ARCHITECTURE.md](ARCHITECTURE.md) | System overview: server, runners, CLI, IR, caching, security |
| [docs/design/](docs/design/) | Detailed designs per area, starting with the [pipeline format](docs/design/pipeline-format.md) and [scheduling](docs/design/scheduling.md) |
| [docs/adr/](docs/adr/) | Numbered decision records |
| [docs/research/](docs/research/) | Prior art: how other CI systems are built |
| [docs/examples/](docs/examples/) | Example Kiln pipelines next to their GitHub Actions equivalents |
