# Web UI

The UI isn't built yet. Live log streaming, which it will use, is: Server-Sent Events per job ([rest-api.md](rest-api.md), section 5). Background: [VISION.md](../../VISION.md) ("Look and feel"), [ARCHITECTURE.md](../../ARCHITECTURE.md) ("Web UI"), and [research on live updates](../research/live-updates.md).

## 1. Principles

- React, TanStack Router and Query, Vite and Tailwind, embedded in the server binary at build time.
- The UI uses only the public API ([rest-api.md](rest-api.md)). There are no private endpoints, so the CLI, scripts and the MCP server can do whatever the UI does.
- Dense, fast, calm and keyboard-first, with a command palette (⌘K) everywhere. Color only carries state.
- Real-time everywhere: no refresh button, no spinners on pages already visited, nothing stale.
- The footer shows the server's version, its licence (AGPL-3.0-only) and a "Source" link to `ServerInfo.source` (`GET /api/v1/server`). Whoever runs a modified server must offer its users the source (AGPL-3.0, section 13); the link keeps that a one-line change (`SOURCE_REPOSITORY` in kiln-server).

## 2. Live updates

**Decision: SSE events that hint at changes, row versions to order them, and a refetch after every reconnect. No sync engine and no change log.**

### Why not a sync engine

Linear's sync engine (a local database, an ordered log per workspace, catch-up from a checkpoint) pays off for a large, long-lived graph that users edit and want offline. CI data is short-lived, small and written by the server: a run matters for minutes to hours, then never changes, and users only cancel, rerun or approve. Refetching the current view is cheap, and it avoids a durable log, its retention, snapshots tied to a sequence number, and the commit-order problem of Postgres sequences ([research](../research/live-updates.md#why-ci-is-different)).

What CI needs is push while someone is watching a run that changes constantly.

### How it works

- **Transport:** Server-Sent Events over HTTP/2 (or HTTP/3), fanned out across servers with the `LISTEN/NOTIFY` Kiln already uses for dispatch, webhooks and statuses (logs deliberately don't use it per chunk: walking-skeleton.md, phase 8).
- **Events are hints.** An event names what changed and its new `version`, for example "run `app#142` is at version 9" or "job `test` is at version 4". Runs and jobs already have a `version` that every update increments ([server-state.md](server-state.md), section 1). An event may carry the changed fields so the client can apply them without a request, but the client never depends on getting every event.
- **Order:** the client keeps the version of each row it holds and drops any event older than that.
- **Reconnect:** after a dropped connection or a sleeping laptop, the client refetches what's on screen, then subscribes again. A missed event costs one refetch, never lost data.
- **Topics:** a client subscribes to what it shows: an org's runs, a project's runs, or one run with its jobs. The server checks each subscription against the viewer's access, as Mercure does with per-topic authorization.
- **Logs are separate.** Log bytes never go through this stream. They have their own reads by offset ([rest-api.md](rest-api.md), section 5), and their own live stream (rest-api.md, section 5).

### On the client

- **Cache:** TanStack Query shows the cached result at once and refreshes it in the background. Events update or invalidate cached queries. There is no IndexedDB store; an old run opens after one request, then stays cached for the session.
- **Optimistic actions:** cancel, rerun, approve and quarantine update the screen at once. Each request carries an action ID, so the server applies a resent action only once. When the server rejects one, the screen rolls back and says why. The server's next event confirms the result, as in Linear.
- **Transport interface:** the store reads events through one small interface, so that WebTransport can be added later for pages with many live logs without touching the rest of the UI.

### SSE details

- Browsers' `EventSource` can't send an `Authorization` header. The UI reads the stream with `fetch` and parses SSE itself, so the same bearer tokens work for the UI, the CLI and the MCP server.
- Responses send `X-Accel-Buffering: no` and `Cache-Control: no-store`, and a comment every 15 s keeps proxies and load balancers from closing an idle stream.
- HTTP/2 must be on end to end. On HTTP/1.1, each browser allows only six connections per host, and a few tabs would use them up.

### When to revisit

- **A change log** (ordered, gap-free, kept for a while) becomes worth it once Kiln needs an audit log or outbound webhooks to other systems. It would be built for them, not for the UI.
- **WebTransport** once log-heavy pages show that SSE is the bottleneck, and with an SSE fallback, since UDP 443 is often blocked in companies.
- **A local database** only if Kiln ever needs to work offline, which no CI use case calls for today.

## 3. Open questions

### Logs

These shape the log read API. The transport is settled (below); the row format isn't.

- **Bytes or structured rows. Recommended: rows.** Each row is something like `{row, ts, step, group, stream, flags, text}`, where `stream` is stdout or stderr, plus a copy of the text with ANSI codes stripped. The reasons:
  - ARCHITECTURE.md promises a timestamp per line, which plain bytes can't carry.
  - Agents need rows they can address. Buildkite found raw logs make a model fixate on the first error, and had to build row-addressed copies of logs afterwards ([ai-agents.md](../research/ai-agents.md#buildkites-mcp-server)). Code-mode agents filter typed rows in code.
  - Durable Streams' JSON mode keeps one message per row, and over SSE it sends JSON, which also solves carriage returns.
  - Line addresses, search and the failure summary all work on the same rows.

  The cost: the runner protocol sends log chunks as bytes today, so rows reach back into it, either built on the runner or by the server's log hub. This is the first question to decide.
- **Very large logs** (100 MB and more). Most people want the failure at the bottom, so the viewer opens at the end and scrolls back, with only the visible lines rendered. That needs reads from the end, or by a range of lines, not only from an offset forward.
- **Line addresses** (`run/job/step#L142`). Decide what counts as a line when `\r` rewrites one in place, as progress bars do. Deep links and AI citations need numbers that never change.
- **Reading compressed segments.** Finished logs are compressed segments in blob storage. Jumping to an offset in the middle needs an index from offsets to segments, or segments compressed independently.
- **Search inside a log.** In the browser over what's loaded, or on the server over the whole log. Failure triage and ⌘K both want it.

### Live updates at scale

- **`NOTIFY` limits.** Payloads are capped at 8 KB, and one queue serves the whole database. Notifications carry IDs and versions, never data, and are batched, as for logs.
- **Many viewers on one run** (an incident, a release). One `LISTEN` per server and fan-out in memory, never a query per viewer.
- **Slow clients.** When a client's queue backs up, drop its events and send it a "refetch" event. One slow tab never holds up the stream.
- **Tokens expiring on long-lived streams.** The server closes a stream when its token expires or is revoked, and the client reconnects with a fresh one.

### In the browser

- **One connection for all tabs.** A SharedWorker or `BroadcastChannel` shares one SSE stream, so ten tabs aren't ten connections.
- **Hidden tabs.** Pause or slow down streams while `document.hidden`, and catch up on focus with the usual refetch.
- **Running durations.** The server sends its time, so "running for 3m12s" counts up in the browser without depending on the browser's clock.
- **Notifications.** A browser notification when your run finishes or fails; Web Push later.

### Other

- The UI's authentication: cookies with CSRF protection, or bearer tokens kept in the browser. It's tied to logins ([forges.md](forges.md); logins aren't designed yet).
- The event format: hints only, or hints with the changed fields.
- ~~Live log streaming: Durable Streams' protocol, or Kiln's own headers?~~ Decided in phase 8 (2026-11-23): Kiln's own headers and SSE events with Durable Streams' semantics (byte offsets, `Last-Event-ID` resumes), and log text as JSON so a bare `\r` survives ([rest-api.md](rest-api.md), section 5; [research](../research/live-updates.md#durable-streams)).

## 4. Later

Tracked in Linear (team Kiln-app) until a phase picks them up.

- **Trace view.** Runs are planned as OpenTelemetry traces, so a waterfall of jobs and steps comes almost free and shows the critical path.
- **Status badges and embeds.** An SVG badge per project or branch, and link previews for Slack and similar tools.
- **Tests for live updates.** An end-to-end test that drops connections mid-stream, (Kiln didn't adopt the Durable Streams protocol, so its conformance suite doesn't apply).
- **Accessibility.** A live log viewer and a DAG are both hard for screen readers; design for them from the start.
