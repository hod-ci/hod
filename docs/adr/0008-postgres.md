# 0008. Postgres is the only database

**Status:** Accepted · **Date:** 2026-11-19

## Context
The server keeps all run state in a database: Runs, Jobs and Steps move through state machines in transactions, and there is no in-memory queue ([prior art](../research/prior-art.md)). The scheduler design relies on three Postgres features: `SELECT … FOR UPDATE SKIP LOCKED` so several servers can hand out jobs, advisory locks so each background loop runs on one server, and `LISTEN/NOTIFY` to fan live logs out across servers.

VISION.md promised SQLite for single-node setups. Supporting SQLite and Postgres would mean two sets of queries (sqlx checks each query against one database at compile time), two sets of migrations, a test matrix, and a second, single-writer version of every scheduler loop.

## Decision
- Postgres is the only database Kiln talks to, through `sqlx`. All queries live in one crate (`kiln-store`).
- `kiln-server` started without `DATABASE_URL` runs an embedded Postgres as a child process, with its data next to Kiln's (the `postgresql_embedded` crate with its `bundled` feature). This is for evaluation and small teams; it keeps "one binary, start in 60 seconds".
- High availability is the database's job: managed Postgres (RDS, Cloud SQL, …) or an operator such as CloudNativePG. Several `kiln-server` instances share one Postgres.

## Consequences
- One dialect, one set of migrations, and the scheduler is written once.
- No single-file database to copy around.
- We own the embedded Postgres: its binary size, and upgrades across major versions (`pg_upgrade`) for users who stay on it.
- YugabyteDB speaks the Postgres protocol and could become a target later. We don't promise it.

Alternatives considered (2026-11):

| Option | Why not |
|---|---|
| SQLite (alone or alongside Postgres) | Single writer, so one server only; with Postgres, every query and scheduler loop twice. |
| rqlite, dqlite, LiteFS | Replicated SQLite with one writer underneath. rqlite has no interactive transactions; dqlite is a C library for Go programs; LiteFS is single-writer and FUSE-based. |
| Turso (SQLite in Rust) | Concurrent writes come from an MVCC mode that is still beta (no indexes, whole database in memory). |
| CockroachDB | Proprietary licence since 24.3 (free tier only under $10M revenue, telemetry can't be turned off); no session advisory locks or `LISTEN/NOTIFY`. |
| YugabyteDB | Open source and Postgres-compatible, but a cluster of master and tablet servers is harder to run than Postgres; `LISTEN/NOTIFY` is early access. |
| FoundationDB, OpenRaft + redb | Ordered key-value stores: we would build queries, indexes and queues ourselves, i.e. a database. |
| SurrealDB, Restate | Business Source License. |
| NATS JetStream KV, etcd | No SQL for history and UI queries; etcd's 1 MB object limit (Argo). |
