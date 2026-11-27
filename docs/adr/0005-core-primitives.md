# 0005. Core primitives, first-party components, data-only shorthands

**Status:** Accepted · **Date:** 2026-11-18

## Context
GitHub's `actions/checkout` and `setup-*` actions do far more than install binaries: they read versions from repo files, cache dependencies, register problem matchers, write registry auth (`.npmrc`, Maven `settings.xml`), import signing keys, and set up QEMU and Buildx. Without GitHub actions ([0004](0004-no-github-actions-compatibility.md)), Kiln needs these capabilities.

An earlier version of this ADR built all of them into the core (`tools:`, `registries:`, `signing:`, a native `build:` step). That would put knowledge of every ecosystem (Go, npm, Maven, ...) in the core and tie every fix to a Kiln release.

## Decision
Three layers:

1. **Core primitives**, only what the engine or runner can provide: automatic checkout, the step cache, the dependency cache, secret and OIDC grants per step, `reports:` (JUnit, `go test -json`, SARIF) with annotations in the UI and on the forge PR, `docker: true`, and the interfaces components need ([0006](0006-components.md)).
2. **First-party components** in a separate `kiln-components` repo for everything that runs code: `kiln/setup-*`, `kiln/npm-auth`, `kiln/maven-settings`, `kiln/gpg-import`, `kiln/oci-login`, `kiln/build-image`, `kiln/aws-credentials`, and so on. Pipelines use them with explicit `uses:`.
3. **Shorthands only for data presets.** `cache: [npm]` expands to cache rules (paths and key files) and `annotate: tsc` to regex patterns applied to the log. Presets are data files published from `kiln-components`, pinned in `kiln.lock`, and shown by `kiln plan --expand`. Until components ship (KIL-96), the cache presets are built into `kiln-pipeline` and there is no `kiln.lock`. Nothing that runs code has a shorthand.

## Consequences
- The core stays small; ecosystem fixes ship from `kiln-components` without a Kiln release.
- The YAML always shows what code runs in a job.
- Pipelines are a little longer (`uses: kiln/setup-go` instead of a `tools:` line). Template components can bundle common setups later.
- Safety moves into the component manifest: declared `needs` (secrets, identity) are checked against the step's grants at compile time, and `post:` cleanup always runs.
- Regex annotations are fragile; SARIF via `reports:` is the preferred path.
- Setup and auth components are needed before almost any real pipeline works, so they are early-roadmap.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 6 and 7.
