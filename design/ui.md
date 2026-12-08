# Web UI

The app shell is built (UI phase 3, 2026-11-29): `ui/`, served by hod-server with the `ui` feature, signing in through sessions and `hod ui`, the frame, the theme, base components, and the org's projects and latest runs kept live by the event stream. So is the run page (UI phase 4, 2026-11-30): the run's header and actions, its job graph, the selected job's steps, and the log viewer ([logs.md](logs.md), section 8), with the first screen's data and link previews in the page. So are run lists and ⌘K (UI phase 5, 2026-11-30), with the whole UI restyled in the Soot and Clay palette (section 5). What phases 3 to 5 left out is at the end of section 6. Background: [VISION.md](../VISION.md) ("Look and feel"), [ARCHITECTURE.md](../ARCHITECTURE.md) ("Web UI"), [research on live updates](research/live-updates.md), and [research on the stack and product](research/ui.md) (2026-11-29). The log viewer has its own design: [logs.md](logs.md).

## 1. Principles

- A React app rendered in the browser and embedded in the server binary at build time (sections 2 and 3).
- The UI uses only the public API ([rest-api.md](rest-api.md)). There are no private endpoints, so the CLI, scripts and the MCP server can do whatever the UI does (section 3).
- Few moving parts: one renderer per thing, no GPU drawing, no sync engine, no JavaScript server.
- Dense, fast, calm and keyboard-first, with a command palette (⌘K) everywhere. Color only carries state.
- Real-time everywhere: no refresh button, no spinners on pages already visited, nothing stale.
- The footer shows the server's version, its licence (AGPL-3.0-only) and a "Source" link to `ServerInfo.source` (`GET /api/v1/server`). Whoever runs a modified server must offer its users the source (AGPL-3.0, section 13); the link keeps that a one-line change (`SOURCE_REPOSITORY` in hod-server).

## 2. Stack

Chosen 2026-11-29; the options looked at and the reasons are in [the research](research/ui.md).

| Layer | Choice |
|---|---|
| Framework | React 19 with the React Compiler |
| Routing and data | TanStack Router and TanStack Query (section 4). TanStack DB waits for a screen that joins data already in the browser, such as agents and the fleet view (decided 2026-11-30, section 5). No TanStack Start |
| API types | Generated from `api/openapi.json` (`openapi-typescript` and `openapi-fetch`); protobuf-es stays for the TypeScript SDK |
| Styling | Tailwind v4, with tokens exported from the FigCraft mockups (`design/mockups/hod-ui.figcraft`) as `@theme`. No shadcn styles |
| Components | Plain HTML where it's enough (`<dialog>`, `popover`, anchor positioning), and Base UI for menus, popovers, tooltips, tabs, selects and the combobox behind ⌘K, all styled by Hod in its own `ui/` components |
| Tables | TanStack Table v9 (the first that works with the React Compiler) and TanStack Virtual |
| Grids and trees | Hod's own keyboard handling, following the W3C grid and tree patterns; React Aria's `useGridList` and `useTree` hooks if that proves fiddly |
| Job graph | React Flow, laid out by Hod's own code at every size: a column per dependency depth (as GitHub's and GitLab's graphs have) and rows ordered by barycenter sweeps. Not elkjs, whose EPL-2.0 doesn't mix with the AGPL server (decided 2026-11-30). A matrix of more than six instances is one node that expands into a block |
| Log viewer | Its own component ([logs.md](logs.md), section 8) |
| Hod's code in the browser | `hod-pipeline` and `hod-cel` compiled to WebAssembly: the job graph from the real compiler, why a job was skipped, what a diff would run |
| Tooling | Vite, Vitest, Biome, pnpm (with `minimumReleaseAge` and install scripts off), Playwright |

**The look:** "pottery", from the FigCraft file's "Brand explorations" collection (chosen 2026-11-30, replacing the first Ember-and-cyan palette): Soot for dark and Clay for light, stone surfaces with warmth only in the accent and status colours, a terracotta accent, celadon for passed, iron red for failed, cobalt for running, brush-drawn status marks, near-matte glazed history bars, and the Hod mark (a brush-drawn hod carrying three terracotta bricks, chosen 2026-12-02 with the rename; `Mark` in the app so it follows the theme, `ui/public/favicon.svg` for the tab with its own light and dark inks). The illustration appears only in empty states, sign-in and errors, never as page decoration. Railway and Buildkite are the references for layout and density. Type is IBM Plex Sans for the interface and IBM Plex Mono for logs and data (chosen 2026-11-29: one family, technical without being the default look; OFL, served from the binary, never from a font CDN). No Inter, though the mockups use it; Buildkite-level density; colour only for state, and always with an icon or text beside it; motion only for state changes, and none when the OS asks for reduced motion.

**Speed** comes from the data layer, not the framework: fetching on hover and focus, cached data shown at once, actions that show their result immediately, virtual lists, and a budget of 100 ms per interaction checked in CI.

## 3. The app and the server

- **Rendered in the browser.** The server serves `index.html` and the built files. There's no JavaScript server and no server rendering ([research](research/ui.md#rendering-in-the-browser-not-on-the-server)).
- **The first screen's data is in the page.** For a run page, `/acme/app/runs/142` or `/acme/app/runs/142/jobs/test`, the server puts the run (as `GET …/runs/142` returns it) and the job (as `GET …/jobs/test` returns it) into `index.html` as `<script type="application/json" id="hod-first">`, and TanStack Query starts with them cached, so the first load needs no second request. A data block isn't run, so the Content-Security-Policy still forbids inline scripts. Only signed-in requests get it.
- **Link previews are generic** (decided 2026-11-30). Run pages carry a `<title>` and Open Graph tags made from the URL alone (`acme/app #142 · Hod`), never from the database: Slack's and other crawlers aren't signed in, and every project is private, so a preview with the status, branch or commit would tell anyone who guesses a URL whether a run failed. GitHub shows nothing for private repositories unless its Slack app is installed; Buildkite unfurls through its Slack app. Rich previews wait for one of those: a Slack app, or signed links to share.
- **Embedded behind a cargo feature.** `ui/` is built by Vite into `ui/dist`, pre-compressed, and embedded by `hod-server` with the `ui` feature. Without it, the server serves a page saying the UI isn't built, so working on the Rust code never needs Node. The Dockerfile, which is how the server is released, builds the UI in a Node stage first (the release archives hold only the CLI and the runner). Hod's own pipeline checks and builds the UI in its `ui` job, but its `build` job compiles the server without it: that job checks the Rust build, and the image is what ships.
- **In development,** Vite's dev server forwards `/api` to `just dev`. `just ui-types` regenerates the API types after `just openapi`, and CI fails when they're stale.
- **Licences:** `ui/` is AGPL-3.0-only, like the server it ships in (decided 2026-11-29). npm packages get a licence check alongside `cargo-deny`, and their notices join the server's.
- **Signing in:** an `HttpOnly` session cookie, never a token kept in the browser (decided 2026-11-29). `hod ui` opens the browser already signed in, through a one-time code; without the CLI, the admin token is pasted once on `/login`. Requests that change something are refused when they come from another site ([rest-api.md](rest-api.md), section 7).
- **Paths:** the UI is served at `/`, so links read `/acme/app/runs/142`. A job is part of the path, as on GitHub: `/acme/app/runs/142/jobs/test#L1284` (decided 2026-11-30), so the server knows which job's data to put in the page and agents can read the URL. `/runs/142` opens its first failed job, else a running one, else the first; `?attempt=2` picks an attempt, and `#L140-L160` a range of rows.
- **Follow mode** (decided 2026-12-01): while a run is live, `?follow` keeps the job shown on its first failed job, else a running one, with the same rules as the opening pick (`run/pick.ts`); while everything is queued or passed it stays put. It moves with `replace`, so history doesn't fill up, and it ends when the run does, after its last move. It starts on when the URL names no job (`/runs/142`, which is also where Rerun goes) and off when it names one, since a shared `/jobs/build` means build. Opening a job by hand (a click, `j`/`k`) turns it off; the Follow button beside the graph turns it back on. The server's own top-level paths (`api`, `assets`, `git`, `oidc`, `blobs`, `login`, `healthz`, `readyz`) and the UI's own pages outside orgs (`account`, `admin`, `cli-login`, `invite`) can't be org names.
- **Public API, with stability marks.** Every endpoint is marked `stable` or `experimental` in the OpenAPI document. Experimental endpoints are public and documented but may change; new UI features start there, and a CI check keeps stable ones from breaking. Endpoints shaped for whole screens (a run with its jobs, steps and failure summary) are public too, because agents want the same data. Field selection and `include=` let the UI and agents fetch a screen in one request.

## 4. Live updates

**Decision: SSE events that hint at changes, row versions to order them, and a refetch after every reconnect. No sync engine and no change log.** Built 2026-11-29 as `GET /orgs/{org}/events` ([rest-api.md](rest-api.md), section 6): topics are the org, a project or a run, and hints carry the version plus the fields a list shows.

### Why not a sync engine

Linear's sync engine (a local database, an ordered log per workspace, catch-up from a checkpoint) pays off for a large, long-lived graph that users edit and want offline. CI data is short-lived, small and written by the server: a run matters for minutes to hours, then never changes, and users only cancel, rerun or approve. Refetching the current view is cheap, and it avoids a durable log, its retention, snapshots tied to a sequence number, and the commit-order problem of Postgres sequences ([research](research/live-updates.md#why-ci-is-different)).

What CI needs is push while someone is watching a run that changes constantly.

### How it works

- **Transport:** Server-Sent Events over HTTP/2 (or HTTP/3), fanned out across servers with the `LISTEN/NOTIFY` Hod already uses for dispatch, webhooks and statuses (logs deliberately don't use it per chunk: walking-skeleton.md, phase 8).
- **Events are hints.** An event names what changed and its new `version`, for example "run `app#142` is at version 9" or "job `test` is at version 4". Runs and jobs already have a `version` that every update increments ([server-state.md](server-state.md), section 1). An event may carry the changed fields so the client can apply them without a request, but the client never depends on getting every event.
- **Order:** the client keeps the version of each row it holds and drops any event older than that.
- **Reconnect:** after a dropped connection or a sleeping laptop, the client refetches what's on screen, then subscribes again. A missed event costs one refetch, never lost data.
- **Topics:** a client subscribes to what it shows: an org's runs, a project's runs, or one run with its jobs. The server checks each subscription against the viewer's access, as Mercure does with per-topic authorization.
- **Logs are separate.** Log text never goes through this stream. It has its own reads and live stream: bytes by offset today ([rest-api.md](rest-api.md), section 5), and rows by line number as proposed in [logs.md](logs.md).

### On the client

- **Cache:** TanStack Query shows the cached result at once and refreshes it in the background. Events update or invalidate cached queries. Run lists are filtered on the server, because a project has thousands of runs and lists page by cursor; events patch the cached pages in place (section 5). There is no IndexedDB store; an old run opens after one request, then stays cached for the session.
- **Optimistic actions:** cancel, rerun, approve and quarantine update the screen at once. Each request carries an action ID, so the server applies a resent action only once. When the server rejects one, the screen rolls back and says why. The server's next event confirms the result, as in Linear.
- **Transport interface:** the store reads events through one small interface, so that WebTransport can be added later for pages with many live logs without touching the rest of the UI.

### SSE details

- Browsers' `EventSource` can't send an `Authorization` header. The UI reads the stream with `fetch` and parses SSE itself, so the same bearer tokens work for the UI, the CLI and the MCP server.
- Responses send `X-Accel-Buffering: no` and `Cache-Control: no-store`, and a comment every 15 s keeps proxies and load balancers from closing an idle stream.
- HTTP/2 must be on end to end. On HTTP/1.1, each browser allows only six connections per host, and a few tabs would use them up.

### When to revisit

- **A change log** (ordered, gap-free, kept for a while) becomes worth it once Hod needs an audit log or outbound webhooks to other systems. It would be built for them, not for the UI.
- **WebTransport** once log-heavy pages show that SSE is the bottleneck, and with an SSE fallback, since UDP 443 is often blocked in companies.
- **A local database** only if Hod ever needs to work offline, which no CI use case calls for today.

## 5. Run lists and ⌘K (phase 5)

Decided 2026-11-30, from the FigCraft frames "Org home", "Project runs", "Command palette" and the Soot and Clay tiles.

### Screens

- **Run row,** shared by every list: a status mark, the run's title (the pull request's title, else the head commit's subject), and a line with the project (on org-wide lists), `#n`, the branch (⎇) or tag (◇), the short SHA, and "push by maya", "pull request #418" or "schedule nightly" (or what a waiting run waits for). On the right: one pill per job, the duration (counting up while running, from the server's clock) and when it started. Rows group by day ("Today · 6 runs · 2 failed").
- **Project page** (`/acme/app`): a compact header (name, repository, default branch; "Open on GitHub ↗", "Rerun failed" for the default branch's latest failed run, "Run pipeline" on the default branch), the run list, and beside it a history card for the default branch's last 24 runs. A filter bar above the list: text (number, SHA prefix, branch or title), Status, Branch (including "any but `renovate/*`"), Trigger and Mine. Filters live in the URL, so a filtered list can be shared.
- **Org home** (`/acme`): a header with the org's counts and its runners (online and busy, for org members), a card per project (status pill, history bars, latest run) and the latest runs. "All runs" (`/acme/runs`) is the same list as a project's, across projects, with a project filter.
- **History bars:** one bar per run, its height from the duration, in the status colours, near-matte. The shelf under them turns red under the current failing stretch, the newest run has an ember glow and a dot, and a run that passed only on a retry is green with a red base (Hod doesn't detect flakiness; this shows retries, nothing more). Above them: the share passing, the median duration and the slowest job.
- **Which page you're on** (decided 2026-12-01, FigCraft frames "… · proposal"): the org's and a project's name each have a marker and a chip saying what they are (the org's initial on the accent and "Organization"; a repository icon and "Project"). Org pages share one header with tabs for the pages that exist, Overview (`/acme`) and Runs (`/acme/runs`); the current one is underlined in the accent. The top bar starts with the Hod mark alone, then `acme / app / #142`, so the product's name never reads as a level above the org.
- **Add repository** (built 2026-12-09, [connect-repository.md](connect-repository.md), section 5): a dialog on the org page at `/{org}?add`, opened by a button in the org header and the "No projects yet" empty state (owners only) and by ⌘K. It lists what the GitHub App can see, archived repositories left out, with Add, a "Public" checkbox, a refresh button and "Choose repositories on GitHub"; for GitLab and Forgejo it shows the webhook, each value with a copy button, and the `hod project add` command. A `project` event refetches the project list.
- **Not connected** (built 2026-12-09, [connect-repository.md](connect-repository.md), section 6): a project whose repository the GitHub App lost has a "Not connected" badge on its card on the org page, whose tooltip names the repository and why, and a notice above its runs on its page, with a link to the App's install page for owners.
- **A project with no runs** (built 2026-12-09, [connect-repository.md](connect-repository.md), section 8): signed in, its page shows a checklist where the run list would say "No runs yet": a starter `.hod/pipeline.yaml` with a copy button (`ui/src/lib/starter-pipeline.yaml`, which hod-pipeline's tests compile), `hod secret set DEPLOY_TOKEN --project <name>` with a copy button, "Pull requests will wait: no online runner takes unprotected jobs." when no online unprotected runner is listed (only for people with an org role; a refused runner list shows nothing), and "Waiting for the first run…". The run list takes its place when the event stream brings the first run. Signed out, and on a Not connected project, it says "No runs yet".
- **Branches, pull requests and schedules tabs** come later (KIL-168). The project's tab row exists since auth phase A4, with Runs and Settings, and shows only to those who manage the project: tabs appear only for pages that exist.
- **People and settings** (auth phase A4, [auth.md](auth.md)): the org's Settings tab (owners) holds General (default project role, token lifetime, the role rule with "Try with my sign-in"), Members (roles, invite links shown once, and "Join as owner" for a server admin who isn't a member), everyone's Tokens, and the Audit log (filters in the URL, one sentence per event). A project's Settings (manage) hold its visibility, confirmed in a dialog, and the people with a role of their own. `/account` lists your identities, orgs and personal tokens in every org, and makes tokens; `/admin/users` lets server admins disable users and make admins; `/invite#hod_inv_…` joins an org. What a role can never use is hidden; run actions it can't take stay visible, disabled, with the role they need in a tooltip (`Button`'s `disabledReason`, `aria-disabled` so hover and focus still work), and ⌘K leaves them out. Signed out, `/` opens the server's org, an org's pages show its public projects with a Sign in button, and a project the list doesn't have sends to `/login`.

### Keys

`j`/`k` move through a list, `↵` opens, `r` reruns the selected run's failed jobs, `/` focuses the filter, `N` runs the pipeline. ⌘K (Ctrl+K) opens the palette anywhere.

### ⌘K

A combobox in a dialog. Results come from `GET /orgs/{org}/search` (runs, failed jobs of those runs, projects), scoped to the current project until ⌫ removes the scope, and filtered by what the caller may see. Actions (rerun failed, run pipeline, go to, theme, sign out) are matched in the browser; `>` shows only actions. `↵` opens, `⌘↵` opens in a new tab; with no query, it shows recent items. Searching logs across runs comes later (KIL-169); today a log is searched inside its job.

### Data

- **Filters run on the server** (`status`, `trigger`, `mine`, `q`, `branch_not`, on both run lists), and the UI pages with `useInfiniteQuery`. Run hints patch cached pages in place by run id; a new run invalidates the lists, at most once a second, since only the server knows which filters it matches.
- **No TanStack DB** for now (decided 2026-11-30): it would filter what the browser holds, but a list holds a page of thousands of runs. It waits for a screen that joins loaded data, such as the fleet view.
- Runs carry `title` and `actor`, and list responses carry job summaries for the pills. Project lists take `history=N` for the default branch's last runs. A trigger may name only a branch; the server resolves its head.

### As built (2026-11-30)

- The palette is Hod's own listbox (`aria-activedescendant`) inside Base UI's dialog, not Base UI's combobox: results come in sections from two sources, and the keys (`⌫` for the scope, `⌘↵`) are its own.
- A failed job in ⌘K shows its `reason`, not its first error line: log marks hold row numbers, and reading the row would cost a log read per result.
- `/acme/runs` is the org's list, so a project named `runs` is reachable only by its runs' own paths; the server doesn't reserve the name.
- Runs from before `title` existed have none and show as "Run #n".
- The brush marks are the mockups' vector paths with round caps, not their ink brush, which SVG can't draw.

## 6. Open questions

### Logs

Designed in [logs.md](logs.md): the server's log hub turns terminal output into rows with stable line numbers, served next to the raw bytes, and the viewer draws them. Its choices (wrapping, the size limit, the model's scope) are in its section 11.

### Live updates at scale

- **`NOTIFY` limits.** Payloads are capped at 8 KB, and one queue serves the whole database. Notifications carry IDs and versions, never data, and are batched, as for logs.
- **Many viewers on one run** (an incident, a release). One `LISTEN` per server and fan-out in memory, never a query per viewer.
- **Slow clients.** When a client's queue backs up, drop its events and send it a "refetch" event. One slow tab never holds up the stream.
- **Tokens expiring on long-lived streams.** Built: the server ends a stream when its session ends (sign-out, or its end or idle limit) or access in its org changes, and the client reconnects, getting a 401 and going to /login if signed out (auth.md, section 4).

### In the browser

- **One connection for all tabs.** A SharedWorker or `BroadcastChannel` shares one SSE stream, so ten tabs aren't ten connections.
- **Hidden tabs.** Pause or slow down streams while `document.hidden`, and catch up on focus with the usual refetch.
- **Running durations.** The server sends its time, so "running for 3m12s" counts up in the browser without depending on the browser's clock.
- **Notifications.** A browser notification when your run finishes or fails; Web Push later.

### Other

- ~~The UI's authentication: cookies with CSRF protection, or bearer tokens kept in the browser.~~ Decided 2026-11-29: a session cookie, checked against cross-site requests by `Sec-Fetch-Site` (section 3). Until accounts exist (KIL-46), `hod ui` signs the browser in with a one-time code, or the admin token is pasted; sign-in through OIDC providers and the GitHub App ([auth.md](auth.md), phase A2) will create the same sessions, bound to a user.
- ~~Where the UI sits in the milestones.~~ Decided 2026-11-29: in milestone 3, after components and before failure triage, whose results the UI shows ([ARCHITECTURE.md](../ARCHITECTURE.md), milestones).
- **Left out of phase 3** (Linear, Hod-app): the first screen's data and Open Graph tags in `index.html`, with the run page (KIL-156, done in phase 4); TanStack DB, with phase 5's lists (then deferred again, section 5); Playwright in Hod's own pipeline, which needs Postgres and a browser in one job (KIL-157); one stream shared by all tabs, and slower streams in hidden tabs (KIL-158); the 100 ms interaction budget in CI (KIL-159); closing open streams when their session ends (KIL-161); the web fonts' non-Latin subsets and `.woff` copies, embedded but rarely used (KIL-160).
- **Left out of phase 4** (Linear, Hod-app): rich link previews, through a Slack app or signed share links (KIL-162); the log viewer's leftovers, such as an errors-only filter, attempts side by side, copy for an agent and rows as a list for screen readers (KIL-163); the commit's title and a run-wide steps summary in the API, for the header (KIL-164); the job graph from the real compiler in WebAssembly, and run pages following their run's topic rather than the org's (KIL-165). The "Why it failed" card in the mockups waits for triage.
- ~~The order of the first phases.~~ Decided 2026-11-29, backend first so each UI phase has its data: (1) run and job events over SSE (section 4); (2) log rows ([logs.md](logs.md), done 2026-11-29); (3) the app shell: `ui/`, the `ui` cargo feature, API types, sessions and `hod ui`, tokens, fonts and base components, the layout, and the org's projects kept live by the event stream (the first screen's data and link previews wait for the run page); (4) the run page: job graph, job list, log viewer; (5) run lists and ⌘K. Agent sessions and the fleet view follow.
- ~~The event format: hints only, or hints with the changed fields.~~ Decided 2026-11-29: hints with the fields a list shows (status, result, attempt, times), so run lists stay live without a request; anything more is fetched.
- ~~Live log streaming: Durable Streams' protocol, or Hod's own headers?~~ Decided in phase 8 (2026-11-23): Hod's own headers and SSE events with Durable Streams' semantics (byte offsets, `Last-Event-ID` resumes), and log text as JSON so a bare `\r` survives ([rest-api.md](rest-api.md), section 5; [research](research/live-updates.md#durable-streams)).

## 7. Later

Tracked in Linear (team Hod-app) until a phase picks them up.

- **Trace view.** Runs are planned as OpenTelemetry traces, so a waterfall of jobs and steps comes almost free and shows the critical path.
- **Status badges and embeds.** An SVG badge per project or branch, and preview images for links (the Open Graph tags are in section 3).
- **The product ideas** in [the research](research/ui.md#product-ideas): agent sessions, the fleet view, failure fingerprints, an inbox, `hod local run --share`, runs side by side, MCP Apps.
- **Tests for live updates.** An end-to-end test that drops connections mid-stream, (Hod didn't adopt the Durable Streams protocol, so its conformance suite doesn't apply).
- **Accessibility.** A live log viewer and a DAG are both hard for screen readers; design for them from the start. The graph's jobs are links named with their status, and the log viewer's rows and groups ([logs.md](logs.md), section 8; not built yet, KIL-163) are where screen readers and keyboards get the same information (a separate job list beside the graph was removed 2026-12-06); the failure cases to test are listed in [the research](research/ui.md#components-base-ui-and-tanstack-table).
