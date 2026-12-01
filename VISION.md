# Hod — Vision

> A hod is the trough a builder carries bricks up the ladder in: Hod carries your code up to where it gets built.

## One line

Self-hosted, open-source CI/CD that feels like Linear, configures like Terraform, runs like Buildkite, and comes with an AI agent that understands your pipelines.

## The problem

Jenkins won because it could run anything, anywhere, and you owned it. It lost on taste:

- Plugin sprawl: a bad plugin can break the controller, and upgrades are risky.
- Groovy pipelines you can't run or test locally.
- Long-lived, stateful controllers and agents that drift into snowflakes.
- A dated UI, weak defaults on security and supply chain, and no first-class observability.

Hosted options (GitHub Actions, CircleCI, Buildkite) fixed parts of this. They are not fully self-hostable, they are expensive at scale, or they tie you to one forge. No open-source tool combines modern DevOps defaults, a great UI and real AI assistance in something you can run yourself.

## Who it's for

**Primary (assumed, to confirm):** platform and product teams of 5–200 engineers leaving GitHub Actions or Jenkins because of cost, privacy, compliance, or frustration, who want to own their CI without owning a mess.

**Secondary:** enterprises migrating off Jenkins. They are high value but slow to sell to. The migration tooling we build for them doubles as a growth engine.

## Principles

1. **Pipelines are code, and they run locally.** Every pipeline compiles to one typed intermediate representation (IR). `hod local run` on a laptop behaves the same as in CI.
2. **Every run is ephemeral and isolated.** Steps run in containers (microVMs later; macOS VMs for macOS, where containers don't exist). Runners keep no state between jobs.
3. **Caching is built in, not configured.** Steps are content-addressed by their inputs. Same inputs means the step is skipped.
4. **Extensions can't break the core.** Extensions are sandboxed with declared permissions. There is no in-process plugin model.
5. **No long-lived secrets.** OIDC federation to clouds and Vault by default. Every run has its own identity.
6. **Secure supply chain by default.** Provenance (SLSA), SBOMs and signing come with no setup.
7. **The CI's own config lives in Git.** Org settings, runners, policies and permissions are declared in a repo. The UI is for reading and operating.
8. **Observability is native.** Every run is an OpenTelemetry trace.
9. **Start in 60 seconds, scale to a fleet.** `docker compose up` (Hod and Postgres) to start. Managed Postgres, object storage and Kubernetes for production.
10. **The AI is grounded and accountable.** It reasons over data only CI has (logs, diffs, history, test stats), cites its evidence, states its confidence, and acts only with approval.

## What "AI native" means here

- **Failure triage.** Every failed run gets a likely cause, the commit that introduced it, the evidence lines, and a suggested fix you can open as a PR in one click.
- **Flaky-test intelligence.** Statistical flakiness detection, automatic quarantine, and issues filed with evidence.
- **Migration.** Converts Jenkinsfiles into Hod pipelines. GitHub Actions workflows are not converted; the pipeline format is deliberately familiar, so porting by hand is quick.
- **Optimization.** Suggests parallelism and catches cache-busting mistakes.
- **Agent-facing API and MCP server.** Coding agents can trigger runs, read structured failures and iterate. CI becomes the verification loop for agents.
- **Bring your own model.** Works with local models (Ollama, vLLM) and any API provider. It can be fully disabled.

## Look and feel

- Dense, fast, calm, keyboard-first. Command palette (⌘K) everywhere.
- Color only carries state: pass, fail, flaky, running. One accent color.
- The run page is the product: a live DAG on top and structured, searchable, streaming logs below. On a failed run, the explanation sits above the logs.
- Real-time everywhere, so there is no refresh button.
- The CLI is as good as the UI: `hod logs -f`, `hod run rerun`, `hod debug <step>` (a shell in the failed step's exact environment).

## Non-goals (v1)

- A hosted marketplace or in-process plugins. Reuse is through components distributed as OCI artifacts from any registry.
- Running GitHub actions or converting GitHub Actions workflows.
- Editing pipelines in the UI.
- Windows and macOS runner builds (Linux first; macOS later). The host executor already runs jobs without containers, but only Linux binaries are built.
- Being a deployment or release orchestration platform. We trigger deploys and gate them; we don't replace Argo or Flux.
- Competing with Bazel as a build system. We cache steps, not build graphs inside a step.
- A hosted SaaS before the self-hosted product is good. When one comes, it runs the same code as self-hosted installs ([ADR-0011](design/adr/0011-multi-org.md#self-hosted-and-saas)).

## Success looks like

- **v0.1:** Hod builds itself with itself.
- **v0.5:** A team can rewrite a real repo's GitHub Actions CI as a Hod pipeline by hand in under an hour and see faster builds from caching.
- **v1.0:** Teams run Hod in production on Kubernetes, and the AI explanation is accepted as correct in most failed runs (we measure this).

## Open decisions

| Decision | Options | Leaning |
|---|---|---|
| Name | Hod, Relay, Anvil, Foreman, … | Hod, used in code from 2026-11-18; rename before v0.1 if at all |
| License | Apache-2.0 / BSD-3-Clause / AGPL-3.0 + commercial | Decided 2026-11-23: the `hod` CLI, `hod-runner` and the crates they are built from under Apache-2.0, the server (`hod-server`, `hod-store`, `hod-forge`) under AGPL-3.0-only (LICENSE) |
| Wedge user | GHA leavers / Jenkins refugees | GHA leavers |
| First forge integration | GitHub / Forgejo / GitLab | Decided and built: Forgejo first, for the dev environment and offline tests, then the GitHub App and GitLab (2026-11-23 to 2026-11-25) |
