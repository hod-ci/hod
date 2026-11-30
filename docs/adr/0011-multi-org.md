# 0011. Every server is multi-org from the start

**Status:** Accepted · **Date:** 2026-11-19 · **Updated:** 2026-11-24 (self-hosted and SaaS)

## Context
The data model nests everything under an Org (ARCHITECTURE.md, Core data model): projects, runs, runners, secrets, members, cache entries. Most installations will have one org, but some will want several (business units, or a hosted offering later). Adding an org column to every table after data exists means migrating every table and rewriting every query and index.

Kiln is self-hosted first, and a hosted SaaS may come later (VISION.md: not before the self-hosted product is good). The projects that do both from open source (Sentry, PostHog, GitLab, Grafana, Plausible) run one codebase: the hosted service runs the same code it ships. None of them keeps a "community" and a "cloud" edition that drift apart.

## Decision
- Every table that holds org data has an `org_id` column, and every query filters by it. Indexes and unique constraints start with `org_id`.
- Object keys in blob storage ([ADR-0009](0009-blob-storage.md)) start with the org ID.
- Runner pools, registration tokens and credentials belong to one org. A runner never receives another org's jobs.
- The server finds the org of each request from the request: the `/orgs/{org}/…` path, or the caller's token. It never uses a server-wide "current org".
- The walking skeleton creates one org at startup (`KILN_ORG`). Creating and managing more orgs comes later.

### Self-hosted and SaaS
- **One codebase and one binary.** A SaaS is the biggest install of the same server. No CI feature exists in only one of them.
- **Self-hosted stays simple:** one config file or environment variables, one org, runners the user brings, and no service beyond Postgres.
- **Per-org data and credentials live in Postgres, under an org.** The server's config may create them at startup, so a self-hosted install still needs only its config file, but the code reads them per org. Forge connections will follow this (forges.md §1, KIL-44); today they come from the server's config. Webhook endpoints are already per org.
- **What only a business needs** (signup, billing, quotas, abuse handling) goes behind traits in the core whose defaults do nothing: unlimited, admin-created users. A private `kiln-cloud` crate implements them and builds the hosted binary. The core never depends on it, as the CLI never depends on the server crates. Nothing of this is built before a SaaS is real.
- **A hosted service starts like Buildkite:** Kiln hosts the server, and customers run their own runners. Hosted runners run strangers' code, so they need microVMs first (ARCHITECTURE.md, Security model).
- **Licences stay as they are** (LICENSE): the server is AGPL-3.0-only. A private `kiln-cloud` linked with it needs the right to license all of the server under other terms, so contributions are under a CLA ([CLA.md](../../CLA.md)): the Harmony agreement with outbound option five. Contributors keep their copyright and grant a licence that allows other terms, and their work stays available under the licence it was submitted under.

For a new feature: data or credentials per org go in Postgres with an `org_id`; anything about running a business goes behind a trait; and if self-hosting it would need another service or more setup steps, rethink it.

## Consequences
- Supporting several orgs later needs no migration.
- Every query carries an extra filter, and forgetting it leaks data between orgs. `kiln-store` makes `org_id` a required parameter of its query functions, so a missing filter doesn't compile.
- Row-level security in Postgres comes as a second safeguard before a SaaS goes live (KIL-47).
- Callers other than runners and jobs aren't scoped to an org yet: the admin token can act on every org. Users, memberships and org-scoped tokens fix that (KIL-46, [ADR-0020](0020-users-and-roles.md)).
- From the first release, migrations only go forward and must work when users skip versions (KIL-43). Self-hosters upgrade across releases, and a SaaS deploys from `main`.
- Leftover of the single-org server: one GitHub webhook URL per org (KIL-45).
