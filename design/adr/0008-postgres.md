# 0008. Postgres is the only database, and it runs outside Kiln

**Status:** Accepted · **Date:** 2026-11-19 (last changed 2026-11-24: Postgres 18)

## Context
The server keeps all run state in a database: Runs, Jobs and Steps move through state machines in transactions, and there is no in-memory queue ([prior art](../research/prior-art.md)). The scheduler design relies on three Postgres features:
- `SELECT … FOR UPDATE SKIP LOCKED`, so several servers can hand out jobs;
- advisory locks, so each background loop runs on one server;
- `LISTEN/NOTIFY`, for batched wake-ups across servers (jobs, webhooks, statuses, and live logs in milestone 4), never one per log chunk.

VISION.md first promised SQLite for single-node setups, then an embedded Postgres. Supporting SQLite as well would mean two sets of queries (sqlx checks each query against one database at compile time), two sets of migrations, a test matrix, and a second, single-writer version of every scheduler loop.

Embedding Postgres has its own problems:
- `initdb` refuses to run as root, which containers and CI images often do.
- Kiln would own major Postgres upgrades. Products that bundle Postgres struggle exactly there: Sourcegraph's single container has no automatic Postgres upgrades before 7.0, and Baserow had to retire its embedded Postgres 11.
- The Postgres binaries would come from a third-party project.

No CI system we studied embeds Postgres in its binary. Concourse, whose design is closest to ours, requires an external Postgres and offers a docker-compose quick start. GitLab ships Postgres only as a separately managed service, with its own upgrade tooling.

## Decision
- Postgres is the only database Kiln talks to, through `sqlx`. All queries live in one crate (`kiln-store`).
- Postgres always runs outside Kiln. `kiln-server` needs `DATABASE_URL` and won't start without it. Postgres 18 and newer are supported, and the server refuses older ones at startup. The schema uses what 18 brought: `RETURNING old.*` and `new.*` (a renewal learns whether it started the job), `uuidv7()` defaults, and `ON DELETE SET NULL (column)` on composite keys (from 15).
- **Quick start:** `docker compose up` with the repository's `compose.yaml` (Kiln and the official `postgres` image).
- **Production:** managed Postgres (RDS, Cloud SQL, …) or an operator such as CloudNativePG. High availability is the database's job, and several `kiln-server` instances share one Postgres.
- Tests use a throwaway Postgres container, or `KILN_TEST_DATABASE_URL`.

## Consequences
- One dialect, one set of migrations, and the scheduler is written once.
- Postgres upgrades use Postgres's own tooling and images; Kiln doesn't own them.
- Trying Kiln needs Docker Compose, not a single binary. `kiln local run` still needs no server or database at all.
- YugabyteDB speaks the Postgres protocol and could become a target later. We don't promise it.

Alternatives considered (2026-11):

| Option | Why not |
|---|---|
| SQLite (alone or alongside Postgres) | Single writer, so one server only; with Postgres, every query and scheduler loop twice. |
| Embedded Postgres (`postgresql_embedded`) | Refuses to run as root; Kiln would own major upgrades; third-party binaries; no CI system does it. |
| rqlite, dqlite, LiteFS | Replicated SQLite with one writer underneath. rqlite has no interactive transactions; dqlite is a C library for Go programs; LiteFS is single-writer and FUSE-based. |
| Turso (SQLite in Rust) | Concurrent writes come from an MVCC mode that is still beta (no indexes, whole database in memory). |
| CockroachDB | Proprietary licence since 24.3 (free tier only under $10M revenue, telemetry can't be turned off); no session advisory locks or `LISTEN/NOTIFY`. |
| YugabyteDB | Open source and Postgres-compatible, but a cluster of master and tablet servers is harder to run than Postgres; `LISTEN/NOTIFY` is early access. |
| FoundationDB, OpenRaft + redb | Ordered key-value stores: we would build queries, indexes and queues ourselves, i.e. a database. |
| SurrealDB, Restate | Business Source License. |
| NATS JetStream KV, etcd | No SQL for history and UI queries; etcd's 1 MB object limit (Argo). |
