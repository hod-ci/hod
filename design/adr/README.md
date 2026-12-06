# Architecture Decision Records

One file per decision, numbered. Longer reasoning lives in [`design/`](../).

**While Hod is in MVP, ADRs are mutable.** When a decision changes, rewrite the ADR in place, or delete it, and update this index. Git history is the record. Once Hod is past MVP, ADRs become immutable and changes are made by writing a new ADR that supersedes the old one.

| # | Decision | Status | Last changed |
|---|---|---|---|
| [0001](0001-protobuf-ir.md) | Protobuf for the IR and the runner protocol; REST for the public API | Accepted | 2026-11-19 |
| [0002](0002-cel-expressions.md) | CEL is the expression language | Accepted | 2026-11-18 |
| [0003](0003-explicit-environments-and-runner-pools.md) | Explicit environments; runner pools choose the executor | Accepted | 2026-11-18 |
| [0004](0004-no-github-actions-compatibility.md) | No GitHub Actions compatibility or converter | Accepted | 2026-11-18 |
| [0005](0005-core-primitives.md) | Core primitives, first-party components, data-only shorthands | Accepted | 2026-11-18 |
| [0006](0006-components.md) | Components are the reuse mechanism | Accepted | 2026-11-18 |
| [0007](0007-rust.md) | Rust is the implementation language | Accepted | 2026-11-26 |
| [0008](0008-postgres.md) | Postgres is the only database, and it runs outside Hod | Accepted | 2026-11-24 |
| [0009](0009-blob-storage.md) | Blob storage: HTTP for runners, native backends on the server | Accepted | 2026-11-19 |
| [0010](0010-sync-engine-async-edges.md) | The engine stays on threads; async lives at the network edges | Accepted | 2026-11-19 |
| [0011](0011-multi-org.md) | Every server is multi-org from the start | Accepted | 2026-11-24 |
| [0012](0012-docker-in-jobs.md) | Docker in jobs: a daemon per job | Accepted | 2026-11-21 |
| [0013](0013-runner-identity-and-job-tokens.md) | Runner identity is a key pair; jobs get tokens of their own | Accepted | 2026-11-22 |
| [0014](0014-git-through-the-server.md) | Git goes through the server; pushes need a step grant | Accepted | 2026-11-22 |
| [0015](0015-github-app.md) | GitHub through an App: check runs, tokens in memory, setup from the CLI | Accepted | 2026-11-23 |
| [0016](0016-services-share-the-jobs-network.md) | Services share the job's network namespace | Accepted | 2026-11-24 |
| [0017](0017-schedules-live-on-the-server.md) | Schedules live on the server, not in the pipeline | Accepted | 2026-11-25 |
| [0018](0018-secrets-storage.md) | Secrets are encrypted in the server, with a key per value | Accepted | 2026-11-26 |
| [0019](0019-oidc-issuer.md) | Hod is an OIDC issuer, one per org, and steps get refreshed token files | Accepted | 2026-11-27 |
| [0020](0020-users-and-roles.md) | Users sign in through their provider, and Hod's own roles decide access | Accepted | 2026-11-30 |
| [0021](0021-rspress-docs-site.md) | The docs site is built with Rspress, from this repository | Accepted | 2026-11-30 |
| [0022](0022-job-groups.md) | A pipeline splits into job groups with `from:` | Accepted | 2026-12-02 |
| [0023](0023-repository-identity.md) | A project is its forge repository's ID, not a URL | Accepted | 2026-12-07 |

## Template

```markdown
# NNNN. Title

**Status:** Proposed | Accepted · **Date:** YYYY-MM-DD (last changed)

## Context
What forces us to decide, in a few sentences.

## Decision
What we chose.

## Consequences
What gets easier, what gets harder, what we gave up.
```
