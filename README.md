# Kiln

Self-hosted, open-source CI/CD. Pipelines are typed and checked before they run, they run the same on your laptop as on the server, and steps whose inputs didn't change are skipped.

> **Status:** early development, private. "Kiln" is a working name. The `kiln` CLI is ready for early users to try; the server isn't ready for other people yet.

```yaml
# .kiln/pipeline.yaml
version: 0
on:
  push:
    branches: [main]
  pull_request: {}

jobs:
  test:
    image: node:22
    cache: [npm]                       # keep npm's downloads between runs
    steps:
      - run: npm ci && npm test
        cache:
          inputs: [package-lock.json, src/, test/]   # skipped when none of these changed

  build:
    needs: [test]
    if: event.type == "push"           # CEL, type-checked when the pipeline compiles
    image: node:22
    steps:
      - run: npm ci && npm run build
        outputs: [dist/]
```

## Highlights

- **Run it locally.** `kiln run` runs your pipeline in Docker with the same engine as the server, uncommitted changes included.
- **Checked before it runs.** Conditions are [CEL](https://cel.dev) expressions, type-checked at compile time. `kiln validate` reports a typo with its `file:line:col` before any job starts.
- **A step cache.** A step whose inputs didn't change is skipped and its outputs are restored, on your machine and on the server.
- **Explicit data flow.** Each job starts from a fresh copy of the repository. Only declared `outputs` pass between jobs.
- **Docker inside jobs.** `docker: true` gives a job its own Docker daemon.
- **Runners run anywhere.** A runner only calls out to the server, so it needs no open port. It keeps its own identity, and forge credentials never reach it.
- **Forges.** A GitHub App with check runs and "Re-run", and Forgejo/Gitea with webhooks and commit statuses. Private repositories are cloned through the server.

## Install

Linux (x86_64 or arm64). The repository is private for now, so this needs the [GitHub CLI](https://cli.github.com) logged in:

```sh
gh release download -R itayporezky/kiln -p install.sh -O - | sh
```

Then, in a project with a `.kiln/pipeline.yaml`:

```sh
kiln validate   # compile and type-check the pipeline
kiln plan       # what would run for a push to this branch, and why
kiln run        # run it in Docker
```

[Getting started](docs/getting-started.md) walks through a first pipeline, events, caches, outputs, and how GitHub Actions maps to Kiln.

## Self-hosting

```sh
cp .env.example .env          # set KILN_ADMIN_TOKEN and KILN_RUNNER_TOKEN
docker compose up --build     # the server, a runner and Postgres
```

[Self-hosting](docs/self-hosting.md) covers configuration, runners, Forgejo, the GitHub App, TLS and the REST API.

## Documentation

| | |
|---|---|
| [Getting started](docs/getting-started.md) | Install `kiln`, write and run a first pipeline |
| [Self-hosting](docs/self-hosting.md) | Run the server and runners |
| [VISION.md](VISION.md) | Why Kiln exists, who it's for, non-goals |
| [ARCHITECTURE.md](ARCHITECTURE.md) | How the server, runners and CLI fit together; milestones |
| [docs/design/](docs/design/) | Designs per area, starting with the [pipeline format](docs/design/pipeline-format.md) |
| [docs/adr/](docs/adr/) | Decision records |

## Feedback and contributing

Tell us what was hard to express with the **Pipeline format** [issue template](https://github.com/itayporezky/kiln/issues/new/choose). To build Kiln and work on it, see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

The `kiln` CLI is [Apache-2.0](LICENSES/Apache-2.0.txt), and the server is [AGPL-3.0-only](LICENSES/AGPL-3.0-only.txt). [LICENSE](LICENSE) lists which crates are which.
