# Web UI: stack and product research

Research for the web UI, 2026-11-29: what the stack should be and why, what was looked at and dropped, and the product ideas that make the UI feel modern and serve AI agents at scale. The decisions are in [ui.md](../design/ui.md); the log viewer has its own design, [logs.md](../design/logs.md). Earlier research this builds on: [live-updates.md](live-updates.md) (sync engines and push transports) and [ai-agents.md](ai-agents.md) (what agents need from CI).

The aim was a UI that feels instant and low-friction, and that still works when most runs come from agents. The conclusion was that speed comes from the data layer and from a few carefully built views, not from an unusual framework or from the GPU, so the stack stays mainstream and the effort goes into the run page, the log viewer and the agent views.

## Prior art: Buildkite's stack

Buildkite's UI is the closest to what Kiln wants (the step list beside the job, a dense log viewer). Its stack is ordinary:

- A Ruby on Rails monolith on Postgres (Amazon RDS); a current job listing also names React, GraphQL, Redis, Go, Kafka, Terraform and ECS.
- The frontend was React with Relay and GraphQL (`buildkite/frontend`, archived in 2019, so this is a snapshot). Nothing public confirms its current tooling.
- Test Engine's UI lives in the Rails app, but almost all its analytics queries moved to ClickHouse, because Postgres couldn't keep up.
- The agent is Go, and the public API has REST and GraphQL.

What Kiln takes: Buildkite's UI feels fast because of product choices (density, links to log lines, the step list), not its stack. Analytics (test history, DORA metrics) will outgrow Postgres at agent volume too, so those queries should sit behind an interface that can move to another store later.

## Rendering: in the browser, not on the server

Three options were looked at:

- **A JavaScript server rendering React** (Next.js, TanStack Start). It needs Node in production, which breaks the single Rust binary, and it fixes problems Kiln doesn't have: SEO (every page is behind a login) and first paint (only the first, cold visit; after that the app is cached). Linear and Figma render in the browser.
- **Rust rendering HTML**, hypermedia style (Maud or Askama templates with htmx or Datastar, which sends DOM patches over SSE). A single binary and almost no JavaScript, but the screens Kiln wants (live lists, actions that show their result at once, ⌘K, keyboard navigation) are client-side by nature, and HTML is useless to the CLI and agents, so a JSON API would exist anyway: two surfaces instead of one.
- **Rendering in the browser**, with two additions that cover what server rendering would have given: the server puts the first screen's data into `index.html`, so the first load needs no second request, and it adds Open Graph tags for link previews, because Slack's crawler doesn't run JavaScript.

**TanStack Start 1.0** is stable, and was looked at separately. What it adds over TanStack Router is server rendering, server functions (RPC into a JavaScript server, which would be a private API) and a prerendered SPA shell. None of them fits an app embedded in a Rust binary behind a login. Start is built on Router, so moving later is cheap. It may suit a public docs or marketing site.

## The public API only

Kept, with one refinement. GitHub is the warning: its UI used private endpoints, and many UI features still have no API years later. For a product meant to serve agents, "anything the UI can do, the API can do" is the point. Taken strictly, though, every UI need becomes a public contract before it has settled. So endpoints carry a stability mark in the OpenAPI document (`stable`, or `experimental`: public and documented, but may change), new UI features start experimental, and a CI check keeps stable endpoints from breaking. Endpoints shaped for whole screens (a run with its jobs, steps and failure summary) are public too: agents want the same data.

## Framework

| Framework | For Kiln |
|---|---|
| **React 19** with the React Compiler | Every library Kiln wants exists for it, and coding agents write it best. The Compiler removes most hand-written memoisation. **Chosen.** |
| Solid 2.0 (stable 2026-11-16) | Faster in principle: it updates only what changed instead of re-rendering components, and async is now part of its reactive core. But it was weeks old, TanStack's Solid adapters were catching up to 2.0, React Flow and Base UI don't exist for it, agents know Solid 1 better than 2, and SolidStart entered maintenance mode days after its 2.0 |
| Svelte 5, Vue 3 (Vapor mode) | Fine, with nothing that suits Kiln better than React |

The framework matters less than it seems here: the heavy parts (the log body, long lists) are virtualised, and the data lives in TanStack Query and DB.

## Data: TanStack Query and DB, no sync engine

[live-updates.md](live-updates.md) already chose SSE hints with row versions and a refetch after reconnecting, over a sync engine. Re-checked in 2026-11:

- **Zero 1.0** (Rocicorp, June 2026) replicates Postgres into SQLite in its own `zero-cache` service and syncs query results to clients. That's an extra service, a second permissions model and a private data path: against "no extra infrastructure" and "the public API only".
- **ElectricSQL** streams Postgres "shapes" over HTTP. One unconfirmed report says its team joined Databricks and its cloud is winding down.
- **TanStack DB** (1.0 RC1, 2026-10-29) sits on top of TanStack Query: data kept in the browser as collections, live queries (filters, joins, sorting) that update incrementally as events arrive, and optimistic changes as transactions that roll back. That gives the feel of a sync engine with Kiln's existing design underneath, and it's what makes "all agent runs in project X failing with this fingerprint" a live query instead of a request per filter. It's a release candidate; it can be dropped back to Query alone if needed.

## Styling: Tailwind v4

The generic "AI-made" look comes from the defaults people stack on Tailwind (shadcn's components, the zinc palette, Inter, soft rounded cards), not from Tailwind itself. Options looked at:

| Option | Notes |
|---|---|
| **Tailwind v4** | Configured in CSS, fast, the largest community, and what agents write most fluently. The FigCraft file exports its tokens as Tailwind v4 `@theme`. **Chosen.** |
| Plain modern CSS + CSS Modules | CSS now has nesting, `@layer`, `@scope` (in every browser since Firefox 146), container queries, `:has()`, `oklch()`, `light-dark()` and anchor positioning. The most modern and least generic, but tokens aren't type-checked |
| StyleX (Meta) | Typed tokens and themes, atomic CSS; Vite through `@stylexjs/unplugin`, which changed recently |
| Panda CSS | Typed tokens and recipes, with a code-generation step |

What keeps Kiln from looking generic: tokens from the FigCraft file, no shadcn styles, no Inter, a distinctive monospace for logs, Buildkite-level density, colour only for state, and motion only for state changes.

## Components: Base UI and TanStack Table

Kiln needs behaviour, not looks: menus, dialogs, popovers, tooltips, tabs, selects, a combobox for ⌘K, and, hardest, keyboard-first tables and trees (runs, jobs, steps, log groups, agents).

| Library | Notes |
|---|---|
| **Base UI** | From the people behind Radix, Floating UI and Material UI; stable v1; now shadcn's default layer. Modern and simple. No table, grid or tree. **Chosen** for the interactive pieces |
| React Aria Components (Adobe) | The most thorough accessibility, and the only one with Table, GridList and Tree with keyboard navigation and virtualisation. More code per component. Its hooks (`useGridList`, `useTree`) are the fallback for grids and trees |
| Radix | The old standard; releases have slowed and momentum moved to Base UI |
| Ark UI (Zag.js) | One core for React, Solid, Vue and Svelte; its advantage was keeping Solid possible |
| Headless UI | Too few components |
| shadcn/ui, MUI, Mantine, Chakra | Styled: the generic look |

**TanStack Table v9** handles table logic (columns, sorting, filtering, selection state) and **TanStack Virtual** draws only the visible rows. Neither has keyboard behaviour, so arrow keys, range selection, Home/End and keeping the focused row mounted while virtualised are Kiln's own code, following the W3C grid and tree patterns. v9 is the first TanStack Table that works with the React Compiler; the Compiler's `incompatible-library` lint still flags TanStack Virtual's `useVirtualizer`, so components using it aren't compiled, which is harmless.

What goes wrong in hand-built tables and trees, and has to be tested: arrow keys that don't work (Tab through every row instead), focus jumping to the top after a refresh, focus lost when virtualisation removes the focused row, menus that trap focus, range selection picking the wrong rows, trees missing → / ← / Home / End / type-ahead, rows a screen reader reads as a pile of text, and status changes nobody announces.

## Drawing on the GPU: looked at and dropped

GPU rendering was looked at in depth for the dense views (a fleet view of thousands of agent runs, a run timeline, very large job graphs, the log minimap) and then dropped as more complexity than it's worth. What was found, in case it comes back:

- WebGL2 reaches about 98% of browsers but only about 84% on Linux (web3dsurvey), which is where Kiln's users are, and about 8% of reports run WebGL in software. Chrome is removing its automatic software fallback (SwiftShader) for WebGL, so GPU-less VMs and remote desktops get no WebGL at all.
- WebGPU: Chrome on Linux rolls out per GPU (Intel Gen12+ from Chrome 144, NVIDIA on Wayland from 147–148), and Firefox on Linux is still behind a flag. A WebGL2 path would have been mandatory.
- Patterns: Figma redesigned its renderer around WebGPU's explicit model with WebGL kept underneath; work moves to compute shaders; drawing happens in a worker on an OffscreenCanvas; instancing matters more than the API (three.js's WebGPU renderer is often slower than its WebGL one). Libraries: PixiJS v8 (WebGPU renderer experimental), TypeGPU (typed shaders in TypeScript, 0.x), ChartGPU (new in 2026).
- Why dropped: every GPU view needed a plain fallback anyway, the counts involved (thousands of items) are easy for the DOM with virtualisation, and the log text, where most of the reading happens, has to stay HTML for selection, find and screen readers.

Without the GPU: the job graph is React Flow at every size (big matrices collapse; laid out by Kiln's own code since 2026-11-30, as elkjs's EPL-2.0 doesn't mix with the AGPL server), the timeline is HTML bars in a virtual list, the fleet view is a virtual grid, and the log minimap is a Canvas2D strip.

## Kiln's own code in the browser

`kiln-pipeline` and `kiln-cel` compiled to WebAssembly would let the UI draw the job graph with the real compiler, explain "why was this job skipped?" by evaluating its `if:` with the run's values, and show "what would run for this diff?" before a push. Nobody else can do this, because nobody else's pipeline compiler is a library.

## Product ideas

Not decided; ideas to pick from when planning phases. ★ marks the ones that came up as most worth doing.

**Feels instant**
- ★ Fetching on hover and focus, cached data shown at once, actions that show their result immediately and roll back on refusal, and a budget of 100 ms per interaction checked in CI.
- Page changes with the View Transitions API.

**Low friction**
- ★ A failed run opens on its cause: the failure summary on top, the log at the first error, and "what changed since the last green run" (the diff, dependency changes, image digest, runner, cache hits that became misses).
- ★ ⌘K for navigation and actions; pasting a forge URL jumps to its run.
- ★ `kiln run --share`: a laptop run streamed to the server, with a link.
- `kiln debug` in the browser: a terminal in the failed step's image and workspace.
- `kiln ui` opens the browser already signed in.
- Two runs side by side; a timeline of each run (queue, cache, steps, services).

**For agents at scale**
- ★ Agent sessions as the unit: an agent's 30 scratch runs for one change shown as one chain (fail → fail → pass) with what changed between attempts, and kept out of people's default views.
- ★ A fleet view: every agent, what it's running, its budget, its success rate, a kill switch; flags for stuck agents (the same failure five times) and duplicated work (14 sessions on one failure).
- ★ Failure fingerprints: failures normalised and grouped across runs, projects and agents. The same fingerprints drive the log minimap's "new lines" mode and flaky-test detection.
- An inbox for the humans in the loop: approvals, questions agents ask, proposed fixes.
- "Copy as agent context", and UI URLs that the MCP server accepts.
- MCP Apps: the run view and log viewer inside Claude and other MCP clients, built from the same components.
- Compute minutes per person, agent and project, with budgets.

## Sources

- Buildkite: [Senior Engineer (Pipelines) listing](https://builtin.com/job/senior-engineer-pipelines/7957371), [ClickHouse case study](https://clickhouse.com/blog/buildkite-test-analytics), [buildkite/frontend](https://www.github.com/buildkite/frontend), [StackShare](https://stackshare.io/buildkite/buildkite).
- TanStack: [DB 1.0 RC1](https://tanstack.com/blog/tanstack-db-1.0-rc1-going-all-in-on-oracles), [Start 1.0](https://tanstack.com/blog/tanstack-start-1-0), [Start SPA mode](https://tanstack.com/start/latest/docs/framework/react/guide/spa-mode), [Table v9 and the React Compiler](https://tanstack.com/table/v9/docs/framework/react/guide/react-compiler).
- Sync engines: [InfoQ: Zero 1.0](https://infoq.com/news/2026/06/zero-version-1), [choosing a sync engine in 2026](https://johnny-sh.pages.dev/blog/choosing-a-sync-engine-in-2026), [RxDB on ElectricSQL](https://rxdb.info/articles/alternatives/electricsql-alternative.html).
- Solid: [Solid 2.0 stable](https://alternativeto.net/news/2026/11/solid-2-0-reaches-stable-after-five-years-rebuilding-async-into-its-reactive-core/), [InfoQ: SolidStart v2](https://www.infoq.com/news/2026/09/solid-start-v2/).
- Styling: [The New Stack: StyleX vs Tailwind](https://thenewstack.io/stylex-vs-tailwind-metas-take-on-css-in-js-maintainability/), [Panda CSS vs StyleX](https://blog.openreplay.com/panda-css-vs-stylex/), [web.dev: new on the web platform](https://web.dev/blog/web-platform-12-2025).
- Components: [Base UI vs React Aria](https://www.untitledui.com/blog/base-ui-vs-react-aria), [Base UI vs Radix vs Ark UI](https://www.pkgpulse.com/guides/base-ui-vs-radix-ui-vs-ark-ui-guide-for-headless-react-components-2026), [React: `incompatible-library`](https://react.dev/reference/eslint-plugin-react-hooks/lints/incompatible-library).
- GPU: [web3dsurvey: WebGL2](https://web3dsurvey.com/webgl2), [Intent to Remove: SwiftShader fallback](https://groups.google.com/a/chromium.org/g/blink-dev/c/yhFguWS_3pM), [WebGPU implementation status](https://github.com/gpuweb/gpuweb/wiki/Implementation-Status), [New in WebGPU 144](https://developer.chrome.com/blog/new-in-webgpu-144), [Figma: rendering powered by WebGPU](https://www.figma.com/blog/figma-rendering-powered-by-webgpu/), [PixiJS renderers](https://pixijs.com/8.x/guides/components/renderers.md), [TypeGPU](https://docs.swmansion.com/TypeGPU/), [ChartGPU](https://github.com/ngripon/ChartGPU).
