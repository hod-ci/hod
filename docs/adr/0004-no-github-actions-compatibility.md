# 0004. No GitHub Actions compatibility or converter

**Status:** Accepted · **Date:** 2026-11-18

## Context
The GitHub Actions marketplace is GitHub's main lock-in, and the earlier plan included a "GHA workflow (compat)" input and a GHA migrator. Gitea and Forgejo run actions by embedding a fork of `act` and reimplementing GitHub's cache, artifact and OIDC services. Even so, Forgejo describes itself as "familiar, not compatible."

## Decision
Kiln does not run GitHub actions, has no GitHub Actions compatibility mode, and has no converter (`kiln import` or AI-assisted) from GitHub workflows to Kiln pipelines. Teams port by hand, helped by a deliberately familiar format.

## Consequences
- Every step stays inside Kiln's model: cacheable, explicit images, typed, forge-neutral.
- No permanent cost of tracking GitHub's runtime protocols, and no supply-chain exposure to third-party actions.
- Switching costs more. The v0.5 goal is now "rewrite a real repo's GitHub Actions CI by hand in under an hour."
- The ecosystem gap must be filled by core primitives and first-party components ([0005](0005-core-primitives-and-first-party-components.md)), built on the component system ([0006](0006-components.md)).
- Jenkinsfile migration is not affected by this decision.

See [docs/design/pipeline-format.md](../design/pipeline-format.md), section 9.
