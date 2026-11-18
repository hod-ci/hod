# 0005. Built-in features instead of setup steps

**Status:** Accepted · **Date:** 2026-11-18

## Context
GitHub's `actions/checkout` and `setup-*` actions do far more than install binaries. They read versions from repo files, cache dependencies, register problem matchers, write registry auth (`.npmrc`, Maven `settings.xml`), import signing keys, and set up QEMU and Buildx. Without GitHub actions ([0004](0004-no-github-actions-compatibility.md)), Kiln needs these capabilities natively.

## Decision
- Checkout is automatic, with a `checkout:` option to configure it or turn it off.
- `tools:` installs toolchains (mise underneath), reading versions from repo files such as `go.mod` and `.nvmrc`. The image wins when it already has a tool. `tools:` is early on the roadmap, not "later".
- Built-ins: `cache:` presets, `annotate:` parsers, `registries:`, `signing:`, `identity:` (OIDC), a native `build:` step (BuildKit, multi-arch), and `docker: true`.

## Consequences
- Pipelines are shorter and have no third-party code in the common path.
- Kiln owns these features, so they cost maintenance (cache presets and annotation parsers per ecosystem).
- Every new ecosystem needs explicit support, or a component ([0006](0006-components.md)).

See [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 6 and 7.
