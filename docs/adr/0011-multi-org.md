# 0011. Every server is multi-org from the start

**Status:** Accepted · **Date:** 2026-11-19

## Context
The data model nests everything under an Org (ARCHITECTURE.md, Core data model): projects, runs, runners, secrets, members, cache entries. Most installations will have one org, but some will want several (business units, or a hosted offering later). Adding an org column to every table after data exists means migrating every table and rewriting every query and index.

## Decision
- Every table that holds org data has an `org_id` column, and every query filters by it. Indexes and unique constraints start with `org_id`.
- Object keys in blob storage ([ADR-0009](0009-blob-storage.md)) start with the org ID.
- Runner pools, registration tokens and credentials belong to one org. A runner never receives another org's jobs.
- The walking skeleton creates one org at startup. Creating and managing more orgs comes later.

## Consequences
- Supporting several orgs later needs no migration.
- Every query carries an extra filter, and forgetting it leaks data between orgs. `kiln-store` makes `org_id` a required parameter of its query functions, so a missing filter doesn't compile.
- Row-level security in Postgres is an option later, as a second safeguard.
