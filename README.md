# Hod

Self-hosted, open-source CI/CD. Pipelines are typed and checked before they run, they run the same on your laptop as on the server, and steps whose inputs didn't change are skipped.

A hod is the trough a builder carries bricks up the ladder in: Hod carries your code up to where it gets built.

> **Status:** early development, private. The `hod` CLI is ready for early users to try; the server isn't ready for other people yet.

```yaml
# .hod/pipeline.yaml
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
        files: [dist/]
```

## Highlights

- **Run it locally.** `hod local run` runs your pipeline in Docker with the same engine as the server, uncommitted changes included.
- **Checked before it runs.** Conditions are [CEL](https://cel.dev) expressions, type-checked at compile time. `hod validate` reports a typo with its `file:line:col` before any job starts.
- **A step cache.** A step whose inputs didn't change is skipped and its files are restored, on your machine and on the server.
- **Explicit data flow.** Each job starts from a fresh copy of the repository. Only declared `files` pass between jobs.
- **Docker inside jobs.** `docker: true` gives a job its own Docker daemon, and `services:` runs databases and the like beside it.
- **Secrets and cloud identity.** Steps get only the secrets they are granted, as files, masked in the log. Steps granted `identity:` get short-lived OIDC tokens to log in to AWS, GCP, Azure or Vault without stored keys.
- **The rest of a CI.** Build matrices, concurrency groups that cancel superseded runs, timeouts, retry rules, typed job outputs, and schedules on the server.
- **Runners run anywhere.** A runner only calls out to the server, so it needs no open port. It keeps its own identity, and forge credentials never reach it.
- **Forges.** A GitHub App with check runs and "Re-run", GitLab, and Forgejo/Gitea, with webhooks and commit statuses. Private repositories are cloned through the server.

## Install

Linux (x86_64 or arm64). The repository is private for now, so this needs the [GitHub CLI](https://cli.github.com) logged in:

```sh
gh release download -R hod-ci/hod -p install.sh -O - | sh
```

Then, in a project with a `.hod/pipeline.yaml`:

```sh
hod validate   # compile and type-check the pipeline
hod plan       # what would run for a push to this branch, and why
hod local run  # run it in Docker
```

[Install](docs/content/index.md) and [A first pipeline](docs/content/start/first-pipeline.md) get you started; [Writing pipelines](docs/content/pipelines/events.md) covers events, caches, files and the rest of the format, and [Coming from GitHub Actions](docs/content/start/from-github-actions.md) maps GitHub Actions to Hod.

## Self-hosting

```sh
cp .env.example .env          # set HOD_ADMIN_TOKEN, HOD_RUNNER_TOKEN and HOD_RUNNER_TOKEN_UNPROTECTED
docker compose up --build     # the server, two runners and Postgres
```

[Self-hosting](docs/content/self-hosting/index.md) covers configuration, the database, runners, Forgejo, the GitHub App, GitLab, TLS, secrets, OIDC identity and the REST API.

## Documentation

The user docs in `docs/content/` are also a site: `just docs-dev` serves it locally.

| | |
|---|---|
| [Install](docs/content/index.md) | Install `hod`, write and run a first pipeline |
| [Writing pipelines](docs/content/pipelines/events.md) | One page per part of the pipeline format |
| [Self-hosting](docs/content/self-hosting/index.md) | Run the server and runners |
| [Reference](docs/content/reference/) | The pipeline format, the CLI, the runner, `hod.lock` and the REST API |
| [VISION.md](VISION.md) | Why Hod exists, who it's for, non-goals |
| [ARCHITECTURE.md](ARCHITECTURE.md) | How the server, runners and CLI fit together; milestones |
| [design/](design/) | Designs per area, starting with the [pipeline format](design/pipeline-format.md) |
| [design/adr/](design/adr/) | Decision records |

## Feedback and contributing

Tell us what was hard to express with the **Pipeline format** [issue template](https://github.com/hod-ci/hod/issues/new/choose). To build Hod and work on it, see [CONTRIBUTING.md](CONTRIBUTING.md). To report a vulnerability, see [SECURITY.md](SECURITY.md); please don't open a public issue.

## License

The `hod` CLI and `hod-runner` are [Apache-2.0](LICENSES/Apache-2.0.txt), and the server is [AGPL-3.0-only](LICENSES/AGPL-3.0-only.txt). The documentation is [CC-BY-4.0](LICENSES/CC-BY-4.0.txt), with code samples under Apache-2.0. [LICENSE](LICENSE) lists which parts are which.
