# Live updates: sync engines and push transports

Research for the web UI, 2026-11-22. It covers how Linear's sync engine works, why most of it doesn't fit CI, which push transports exist in 2026 (mainstream and niche), and what Kiln takes from them. The decisions are in [ui.md](../design/ui.md), section 4.

## Linear's sync engine

Sources: Linear's post on its delta read path (August 2026), the "Scaling the Linear Sync Engine" talk (2023; its post is an introduction only), and wzhudev's reverse-engineering study (third party, of an unknown version).

- **Data model.** The client keeps the workspace's models (issues, teams, comments) in an object pool in memory, backed by IndexedDB (one database per workspace). Models declare how they load: instantly, lazily, partially, or on request. A schema hash forces a full bootstrap when the model changes.
- **Sync actions.** "Each workspace has its own immutable ordered sync action log", above Postgres's WAL. An action holds an ordered ID, the model, the type of change, routing metadata and the data to apply. Sync groups encode access, and sync subscriptions narrow it further to what the client needs.
- **Bootstrap.** Full, partial (by sync group) or local (from IndexedDB, then catch up). Returning clients only catch up.
- **Catch-up.** A client sends a checkpoint (the last action it applied) and gets only what's newer. Delta packets go to every connected client, including the one that made the change, and can carry more than the original transaction, because the server adds side effects such as history records.
- **Writes.** A change updates the in-memory model at once and becomes a transaction, which is queued, batched into GraphQL mutations, and kept in IndexedDB to resend after a reconnect. Local tables are only written when the server's delta confirms the change. Conflicts are last-writer-wins per update. The study's author argues CRDTs "often fall short" once you have partial sync and permissions.
- **Scale and the read path.** The largest workspaces produce close to a million sync actions a day, and a client offline for a few hours can be hundreds of thousands behind; there are more than 20 TB of sync actions in total. Serving catch-up from a second Postgres table gave unpredictable tail latency: replicas didn't help with intersecting sync groups, and a GIN index cost too much to write. Linear moved the read path to turbopuffer:
  - CDC copies committed actions from a Postgres publication, with about 1 s lag at p50.
  - Each sync group and each subscription has a list of its action IDs. A query takes the union of the user's lists, intersects it with the ID range, applies the remaining filters, and only then loads payloads from Postgres ("late enrichment").
  - Postgres serves the newest slice and is the fallback. The two ranges overlap and are deduplicated by ID.
  - They ran the old and new paths side by side on every request (shadow mode) and compared the IDs before switching.
  - The lesson: "storing a change log and serving a change log are different problems." Postgres remains the place to commit and keep the log.

## Why CI is different

Linear syncs a large, long-lived graph that users edit: thousands of issues, months old, changed by many people and wanted offline. Replaying a log beats downloading it again.

CI data is the opposite:
- **Short-lived.** A run matters for minutes to hours, then it's history that never changes.
- **Small working set.** People look at recent runs and one run's DAG: a few kilobytes.
- **Written by the server.** Users only cancel, rerun, approve or quarantine.

So refetching the current view after being away is cheap, and simpler than keeping a durable, ordered change log with retention windows, snapshots tied to a sequence number, and the ordering problem that comes with it (Postgres sequences are handed out in start order, not commit order, so a reader can skip a row committed late). What CI does need is live push while someone is watching a run that changes constantly.

A gap-free log of every event earns its place only for features that need one, such as an audit log or outbound webhooks to other systems. Those are better built on their own than as UI plumbing.

## Sync engines in 2026

| Engine | Model | Status |
|---|---|---|
| Zero (Rocicorp) | `zero-client` in the app, a `zero-cache` service holding a read-only replica of Postgres; ZQL queries run against the local cache first | 1.0 in June 2026 |
| ElectricSQL ("Postgres Sync") | Read-path sync of Postgres "shapes" over HTTP; writes go through your own API. The 2023 design (SQLite, CRDTs) was dropped in 2024; 1.0 in March 2025 | Reportedly the team joined Databricks and Electric Cloud shut down on 2026-09-28; the open-source core can still be self-hosted |
| PowerSync, LiveStore, Replicache, Convex | Various local-first and reactive backends | Each adds a service or a hosted backend |

Each would add a service to Kiln's single-binary setup, for a problem Kiln doesn't have.

## Push transports

| Transport | What it is | Status 2026 | Fit |
|---|---|---|---|
| **Server-Sent Events** over HTTP/2 or HTTP/3 | One-way server push over plain HTTP; resumes with `Last-Event-ID` | Universal; proxies, load balancers and CDNs handle it | Best fit for hints from server to client |
| WebSockets | Two-way messages | Universal | Not needed: Kiln's few actions are REST calls. Harder behind corporate proxies |
| **WebTransport** | HTTP/3 over QUIC: many independent streams with no head-of-line blocking, plus datagrams | Supported by every major browser since Safari 26.4 (March 2026); MDN marks it Baseline 2026 | Needs UDP 443 (often blocked in companies, so a fallback is required), HTTP/3 on the server, and young tooling. Gains show mostly on pages with many log streams |
| Connect server streaming | Protobuf over `fetch` | Mature; Kiln already uses connect-rust and protobuf-es | Typed events from one IDL, but ADR-0001 keeps the public API REST/JSON |
| Streaming `fetch` (NDJSON) | A response body read as it arrives | Universal | SSE with full control over headers |
| gRPC-Web, MQTT, WebRTC data channels | — | Mature | gRPC-Web has no real streaming from the browser without a proxy; MQTT is for IoT and needs a WebSocket bridge; WebRTC is peer-to-peer |

### Less common approaches

| Approach | What it is | Status | What Kiln takes |
|---|---|---|---|
| **Durable Streams** (Electric, December 2025) | Plain HTTP streams that resume from an opaque offset: read from any offset, then follow live by long-poll or SSE; responses can be cached by CDNs | Young: TypeScript client 0.2.x, an Elixir server (Streamkeeper), a Cloudflare backend | Almost exactly Kiln's log read API (offset, next offset, complete). Studied before the log streaming API is finalized: see below |
| **Mercure** | SSE plus a hub: topics, JWT authorization per topic, reconnection, replay and presence; actions go over ordinary HTTP | Mature; an IETF draft that the HTTP working group didn't take up | A reference design for authorizing topics and replaying over SSE. Not its hub: another service |
| **Braid-HTTP** | HTTP extensions for versions, patches, merge types and a `Subscribe:` header on GET, so a resource pushes its own updates | Individual IETF drafts (up to -04); older revisions expired | A clean idea, too unusual to rely on |
| **Media over QUIC (MoQ)** | Pub/sub over QUIC or WebTransport through relays; "media agnostic" despite the name | IETF drafts, at -23 in November 2026 | The likely long-term successor for large fan-out. Years too early |
| **Datastar** | SSE carries DOM patches and state from the server; a 14.5 KiB client, SDKs in Rust and ten other languages | Active | A server-driven UI, the opposite of Kiln's React + TanStack choice. A contrast only |
| HTTP "Incremental" header | An HTTP working-group draft asking intermediaries not to buffer a response | Not confirmed by this research | If it exists as remembered, send it with SSE, next to `X-Accel-Buffering: no` |

## What Kiln takes

- No sync engine and no change log for the UI: SSE hints with row versions, and refetch on reconnect ([ui.md](../design/ui.md), section 4).
- Linear's write pattern, scaled down: optimistic actions that the server confirms, with an ID so that resending is safe.
- Mercure's per-topic authorization model for SSE subscriptions.
- The transport behind one small client interface, so WebTransport can be added later.
- Durable Streams as the model for log streaming: its semantics at least, and perhaps its wire format (below).

## Durable Streams

Sources: Electric's announcement (2025-12-09), the repository's `PROTOCOL.md` ("DRAFT … Version 1.0"; the repository says Beta; MIT), and the TypeScript client's README. Sections 11–13 of the spec and the subscription sections were only skimmed.

### The protocol

A stream is any URL; the protocol is the methods, query parameters and headers on it.

| Operation | Request | Response |
|---|---|---|
| Create | `PUT`, with `Content-Type` and optionally `Stream-TTL` or `Stream-Expires-At` | `201`, or `200` when it already exists with the same settings, `409` when they differ |
| Append | `POST`; optional `Stream-Seq` (must increase) or idempotent producers (`Producer-Id`, `Producer-Epoch`, `Producer-Seq`) | `204` with `Stream-Next-Offset`; `409` when closed or out of sequence |
| Close | `POST` with `Stream-Closed: true`, with or without a final body | `204`; closing is durable, and data stays readable |
| Metadata | `HEAD` | `Stream-Next-Offset`, `Stream-Closed`, not cacheable |
| Catch-up read | `GET ?offset=` | The bytes (or a JSON array) from that offset |
| Long-poll | `GET ?offset=&live=long-poll&cursor=` | `200` with data, or `204` on timeout with `Stream-Up-To-Date: true` |
| SSE | `GET ?offset=&live=sse` | `event: data` batches, each followed by `event: control` with `streamNextOffset`, `streamCursor`, `upToDate` and `streamClosed`. Servers should close the connection about every 60 s; clients resume from the last `streamNextOffset` |
| Delete | `DELETE` | `204` |

- **Offsets** are opaque strings that sort lexicographically, never contain `,&=?/`, and that clients must not interpret. `-1` means the start and `now` the end. Every response returns `Stream-Next-Offset`.
- **The end of the data and the end of the stream are separate.** `Stream-Up-To-Date: true` means "everything that exists right now", never sent on a partial chunk. `Stream-Closed: true` means the stream is closed and the reader has reached its last offset. A reader that catches up just before the close learns of it with one more request, which comes back empty with `Stream-Closed: true`.
- **Caching:** catch-up and long-poll responses should send `Cache-Control: public, max-age=60, stale-while-revalidate=300`, or `private` for streams that belong to a user. ETags are `{stream}:{start}:{end}` and change when the stream closes; `If-None-Match` gets a `304`. Long-poll cursors are 20-second time buckets with jitter, so CDNs collapse requests without looping on empty responses.
- **Content types:** byte streams (`text/plain`, NDJSON, protobuf) leave framing to the writer. JSON streams keep message boundaries. In SSE, data that isn't `text/*` or JSON is base64-encoded (`stream-sse-data-encoding: base64`).
- **Retention:** sliding (`Stream-TTL`) or absolute (`Stream-Expires-At`) expiry. Reading before the oldest retained data gets `410 Gone`.
- **Implementations:** a Node.js reference server and a Caddy plugin; clients in TypeScript, Python, Go, Elixir, .NET, Swift, PHP, Java, **Rust** and Ruby; conformance test suites for servers and clients. No Rust server.

### How it maps onto Kiln's log API

Kiln's log read ([rest-api.md](../design/rest-api.md), section 5) is already the catch-up read of Durable Streams under other names. Only the read side matters: runners write logs through the runner protocol, never through public HTTP.

| Kiln today | Durable Streams | Note |
|---|---|---|
| `GET …/jobs/{job}/log?offset=N&attempt=` | `GET {stream}?offset=` | One stream per attempt, for example `…/jobs/{job}/attempts/{n}/log` |
| `kiln-log-next-offset` | `Stream-Next-Offset` | Same meaning |
| `kiln-log-complete: true` | `Stream-Closed: true` | Same meaning |
| (nothing) | `Stream-Up-To-Date: true` | New. Lets a viewer show "live" once it has caught up |
| `kiln logs -f` polls | `live=long-poll` | Replaces the polling with waiting on the server |
| Live streaming planned as SSE | `live=sse` with data and control events | Gives the SSE format for logs, which Kiln hasn't designed yet |
| Byte offsets as integers | Opaque strings that sort as text | Byte offsets padded with zeros to a fixed width (`0000000000004096`) meet the rules. Kiln's own clients can keep reading them as bytes; other clients treat them as opaque |
| Expired logs | `410 Gone` | Fits a log retention policy |
| Append, create, delete | `405`/`501` | The spec allows read-only servers |

### Questions to settle

- **Carriage returns over SSE.** SSE treats `\r` as a line ending, and CI logs are full of `\r` from progress bars. The spec sends `text/*` streams as text, without base64. Check how it keeps `\r`, or declare logs a byte type so SSE base64-encodes them.
- **Clients interpreting offsets.** Line links (`#L142`), `Range` requests and "jump to the end" need offsets Kiln understands. They'd stay Kiln extensions next to the protocol.
- **A draft that may change.** The spec is a beta with a placeholder date. Adopting it means following its changes, or pinning one version.
- **Authorization** is left to the server, so it's the same bearer token as the rest of the API, and responses are `private`.

### Assessment

The protocol matches Kiln's log API almost header for header and fills in the parts Kiln hasn't designed: the long-poll and SSE formats, up-to-date versus closed, ETags and caching, retention. In return, any of its clients (Rust and nine other languages) could follow a Kiln log, and its server conformance tests could check Kiln's endpoints. Kiln would implement the read side only (catch-up, long-poll, SSE, `HEAD`) and answer writes with `405`.

The alternative is to keep Kiln's own headers and copy the semantics, without depending on a beta spec. Decided in phase 8: Kiln's own headers ([ui.md](../design/ui.md), section 5).

## Sources

- [Rebuilding Linear's delta sync read path](https://linear.app/blog/rebuilding-delta-sync-read-path) (2026-08-18)
- [Scaling the Linear Sync Engine](https://linear.app/blog/scaling-the-linear-sync-engine) (2023-06-29)
- [reverse-linear-sync-engine](https://github.com/wzhudev/reverse-linear-sync-engine)
- [Zero version 1 (InfoQ)](https://infoq.com/news/2026/06/zero-version-1)
- [ElectricSQL alternatives (RxDB)](https://rxdb.info/articles/alternatives/electricsql-alternative.html)
- [ElectricSQL vs PowerSync](https://powersync.com/blog/electricsql-vs-powersync)
- [WebTransport is now Baseline (webrtc.ventures)](https://webrtc.ventures/2026/04/webtransport-is-now-baseline-what-it-means-for-real-time-media/)
- [caniuse: WebTransport](https://caniuse.com/mdn-api_webtransport), [MDN: WebTransport API](https://developer.mozilla.org/docs/Web/API/WebTransport_API)
- [WebSocket vs HTTP, SSE, MQTT, WebRTC & more (2026)](https://websocket.org/comparisons/)
- [Announcing Durable Streams (Electric)](https://electric-sql.com/blog/2025/12/09/announcing-durable-streams)
- [Mercure FAQ](https://mercure.rocks/docs/spec/faq), [IETF httpbis: publication of the Mercure protocol](https://mailarchive.ietf.org/arch/msg/httpbisa/KgcCE7rVysO52UgXQpCGOUxVIuc/)
- [Braid-HTTP draft-04](https://datatracker.ietf.org/doc/html/draft-toomim-httpbis-braid-http-04)
- [MoQ transport draft-23](https://datatracker.ietf.org/doc/html/draft-ietf-moq-transport-23), [MoQ overview](https://datatracker.ietf.org/doc/html/draft-westerlund-moq-overview-02)
- [Datastar (Haskell SDK docs)](https://hackage-content-origin.haskell.org/package/datastar-hs-0.1.0.2/candidate/docs/Hypermedia-Datastar.html)
