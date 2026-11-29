# 0009. Blob storage: HTTP for runners, native backends on the server

**Status:** Accepted · **Date:** 2026-11-19

## Context
Logs, job files (`files:`) and step-cache entries are blobs; typed job `outputs:` are small values kept in Postgres. They don't belong in Postgres ([ADR-0008](0008-postgres.md); Concourse's logs in Postgres are the cautionary example in [prior art](../research/prior-art.md)). The exception is short-lived: a running attempt's log chunks wait in a Postgres table until the attempt ends, as GitLab's trace chunks and Forgejo's running logs do, so they survive a restart; then they become one blob ([server-state.md](../design/server-state.md)). The single-node setup has only a local disk, while production setups use S3, GCS, Azure Blob or something S3-compatible (R2, Ceph, SeaweedFS). Other CI systems support several native backends behind one interface (GitLab: S3, GCS, Azure, local; Buildkite: S3, GCS, Azure, Artifactory; Argo: S3, GCS, Azure, OSS, HDFS, HTTP), and runners increasingly upload straight to storage instead of through the server. MinIO, the usual bundled S3 server, stopped active development in December 2025.

## Decision
- **Runners only do HTTP `GET` and `PUT` on short-lived URLs the server hands out** (docs/design/runner-protocol.md). They never hold storage credentials and can't tell which backend is behind a URL.
- **The server reaches storage through the `object_store` crate**, configured by URL: `file:///var/lib/kiln`, `s3://bucket/prefix` (also R2, Ceph, SeaweedFS), `gs://…`, `az://…`, and in-memory for tests. Each backend uses its native API.
- **Cloud backends** hand out their own presigned URLs (`object_store`'s `Signer`). **The local backend** gets URLs signed by the server itself (HMAC with an expiry) for a `/blobs/…` endpoint that streams to and from disk.
- **An upload URL accepts exactly one content,** the size and SHA-256 the runner declared: the local backend signs both and checks them as the bytes arrive, and S3 URLs sign `x-amz-checksum-sha256`, which the store checks. A runner (or anyone a URL leaks to) can't fill the storage with one URL ([server-hardening.md](../research/server-hardening.md), finding 3).
- **Switching backends has no side effects:**
  - the database stores object keys, never URLs or file paths;
  - every backend uses the same key layout;
  - blobs are content-addressed and immutable, so a copy tool (planned: `kiln-server storage copy --to <url>`) can copy them while Kiln runs, followed by a config change;
  - retention and garbage collection are Kiln's own loops, not backend lifecycle rules.
- **Key layout:** `<org_id>/<kind>/<name>`, for example `<org_id>/outputs/<job_id>/<uuid>.tar.gz` or `<org_id>/cache/<job_id>/<uuid>.tar.gz`. A blob sits under the job that uploaded it, so the server can check that a job only ever commits its own uploads; cache scopes and keys live in the database. Segments use only `[A-Za-z0-9._-]`, so a key can't leave its org or the storage directory.
- Kiln doesn't bundle an object storage server.

## Consequences
- Runners and the protocol are identical for every backend, and the backend can be swapped without touching runners.
- A local directory belongs to one machine, so `file://` storage means one server (or a shared filesystem mounted on every server). That matches the single-node setup of ADR-0008. Several servers need real object storage.
- In local mode, blob traffic goes through the server. That's fine at single-node scale.
- Later, the step cache could also speak Bazel's remote cache API, so build tools inside steps share Kiln's cache.
