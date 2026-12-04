# Docs site

Planned 2026-11-30; phases 1 and 2 built 2026-11-30 (branch docs-site-p1). Two phases: the site (phase 1) and a JSON Schema for pipeline files (phase 2). Hosting at `docs.hod.sh` was set up on 2026-12-02 (section 10, "Hosting"); versioned docs wait for the first stable release. The tool choice is [ADR-0021](adr/0021-rspress-docs-site.md).

Before phase 1, Hod's user docs were loose Markdown files, `docs/getting-started.md`, `docs/self-hosting.md` and `docs/reference/`, next to the internal docs (ADRs, design docs, research) in `docs/`, and nothing turned them into a site. This plan gives Hod a docs site built from the repository, keeps the reference generated from the code, and makes every page readable by coding agents as well as people.

## 1. Practice in 2026

- **Docs as code.** The docs live in the repository and change in the same commit as the code. CI checks them.
- **Reference is generated, guides are written.** Anything that can drift from the code is generated from it, and CI fails when the committed copy is stale. Hod already does this for `api/openapi.json` (utoipa) and the CLI and runner references (clap). People write the rest, split by the Diátaxis types: tutorials, how-to guides, reference, explanation.
- **Examples are tested.** An example that isn't run in CI is the most common kind of doc rot.
- **Agents read the docs.** Developer docs now publish `llms.txt` and `llms-full.txt`, and serve each page as Markdown at a `.md` URL or for `Accept: text/markdown`. One count in November 2026 found 17 of 20 agent-framework doc sites with `llms.txt`. Cursor, Claude Code and Copilot look for it. The HTML of a page can cost about 40 times the tokens of its Markdown.
- **Drift checks come in two layers:** mechanical checks in CI, and agents that read a diff and propose a docs change for a person to review.

## 2. Prior art

### Tools

| Tool | Stack | Versioning | Search | Agent output | Notes |
|---|---|---|---|---|---|
| **Rspress 2** (chosen) | Rsbuild/Rspack, React 19 | Built in (`multiVersion`) | Built in, local | `llms.txt`, `llms-full.txt`, a `.md` per page, on by default since 2.1 | MIT, team-maintained (Rstack). Official plugins, no OpenAPI plugin |
| Starlight | Astro | Plugin (`starlight-versions`, pre-1.0) or a site per release | Pagefind, built in | Plugin (`starlight-llms-txt`) | Least JavaScript, larger community |
| Docusaurus | React | Built in, the most mature | Algolia DocSearch | Plugins | The safe default; heavier |
| Blume | Astro + Vite | `blume version` copies the docs; generated API pages not versioned | Orama, built in | Everything, plus an MCP server (needs a server) | One maintainer, launched mid-2026, breaking 2.0 within months. Built-in OpenAPI pages |
| Hugo + Docsy | Go | Good | Built in or Algolia | Not built in | The CNCF default (Kubernetes, OpenTelemetry, gRPC); Go templates, dated look |
| Fumadocs, Nextra | Next.js | Partial | Built in | Built in or plugin | Fit only when the site is a Next.js app |
| mdBook 0.5 | Rust | None | Built in | None | Rust-native and minimal |

Rspress has versioning, search and agent output built in, shares React with Hod's UI, and is maintained by a team. Blume fits Hod's needs better on paper (OpenAPI pages, agent features), but a one-person project is too much risk for something kept for years. Look at it again if it gains maintainers.

### Where projects keep their docs

| Project | Code in one repo | Docs site |
|---|---|---|
| Woodpecker CI | server, agent, CLI, web UI | In the repo (`docs/`, Docusaurus, versioned) |
| Dagger | engine, CLI, SDKs | In the repo (`docs/`, Docusaurus) |
| Grafana | backend, frontend, packages | In the repo (`docs/`) |
| Concourse | server, worker, CLI, web UI | Separate repo |
| Nomad | server, client, CLI, UI | Moved out to HashiCorp's shared docs |
| Gitea | server and web UI | Moved out; `docs/` holds developer notes |
| Temporal | server | Separate repo; `docs/` holds architecture notes |

Projects move docs out when separate teams own them, when many people contribute only to the docs or translations, or when release schedules differ. None applies to Hod, so the site stays in this repository.

### Docs licences

Woodpecker and GitLab: CC-BY-SA-4.0. Kubernetes: CC-BY-4.0. Rust and Astro: the code's licence. Hod uses **CC-BY-4.0** for the prose, so anyone can reuse it with attribution, and **Apache-2.0** for code samples, so they can be pasted into anything.

Sources: [Rspress 2.0](https://rspress.rs/blog/rspress-v2), [Rspress 2.1](https://rspress.rs/blog/rspress-v2-1), [Rspress multi-version](https://rspress.rs/guide/basic/multi-version), [Rspress SSG-MD](https://rspress.rs/guide/basic/ssg-md), [Rspress AI](https://rspress.rs/guide/start/ai), [Blume](https://useblume.dev/docs/content/versioning), [InfoQ on Blume](https://www.infoq.com/news/2026/09/blume-docs-ai/), [PkgPulse: docs frameworks 2026](https://www.pkgpulse.com/guides/best-documentation-frameworks-2026), [CNCF: project website tools](https://www.cncf.io/blog/2023/01/19/fast-and-effective-tools-for-cncf-and-open-source-project-websites/), [Vercel: serving docs to agents](https://vercel.com/kb/guide/how-to-serve-documentation-for-agents), [Cloudflare: Markdown for agents](https://developers.cloudflare.com/fundamentals/reference/markdown-for-agents), [DEV: llms.txt in agent framework docs](https://dev.to/sarathkavuru/ai-agent-framework-docs-compared-17-of-20-publish-llmstxt-but-the-overview-page-costs-41x-more-4lpa), [AgentPatterns: continuous documentation](https://www.agentpatterns.ai/workflows/continuous-documentation/). Repository layouts were read from GitHub on 2026-11-30.

## 3. Layout

`docs/` becomes the site. The internal docs move out to a new top-level `design/`.

```
docs/                          the Rspress project (published)
  package.json, pnpm-lock.yaml
  pnpm-workspace.yaml          supply-chain settings copied from ui/
  rspress.config.ts            root: 'content'
  theme/                       Hod's colours and fonts
  content/                     the pages
    public/                    static files; openapi.json copied in at build
    _meta.json                 one sidebar: Get started, Writing pipelines, Self-hosting, Reference
    index.md                   Install, the site's first page
    start/                     Get started: the other first pages
    pipelines/                 Writing pipelines: one page per part of the format
    self-hosting/              running Hod for a team; forges/ is a collapsible sub-folder
    reference/
      pipeline.md              every key, in tables (hand-written)
      expressions.md           CEL, event fields and the variables Hod sets
      cli.md, runner.md        generated (just cli-docs)
      lock.md, licences.md
      api.mdx                  Scalar over openapi.json
  examples/                    pipeline examples, compiled by the tests

design/                        internal, not published
  *.md                         design docs (from docs/design/)
  adr/                         from docs/adr/
  research/                    from docs/research/
  mockups/
```

- **Pages live in `docs/content/`,** so `node_modules`, configuration and theme code never mix with pages.
- **`docs/examples/` stays where it is.** `crates/hod-pipeline/tests/it/compile.rs`, `templates.rs` and the fuzz seeds read it, and pages include examples from it.
- **`docs/pnpm-workspace.yaml` copies the UI's settings:** `minimumReleaseAge: 4320`, `strictDepBuilds`, `blockExoticSubdeps`, `allowBuilds` (only vue-demi, inside Scalar, is named, and denied). The docs are their own pnpm project, not a workspace shared with `ui/`. They have different dependencies and are checked by different jobs.
- **Moving the internal docs** rewrites about 460 references (`docs/design` alone appeared 412 times in 231 files, mostly code comments; migration comments too, so a database that applied them needs a reset). The move is one commit made with `git mv` and a script. Afterwards `git grep -E 'docs/(design|adr|research)'` finds only this doc's history.

## 4. Pages

One sidebar for the whole site, in four groups, and no section links in the top bar: **Get started**, **Writing pipelines**, **Self-hosting** and **Reference**. There is no home page: "/" is Install, the way most docs sites open on their first page. The pitch (what Hod is, its features) is the landing page's job, on `hod.sh`.

How the sidebar is shaped follows docs sites people point to as good ones (read 2026-12-03: uv, Bun, Deno, Tailwind, Docker Compose, Buildkite, Dagger, Fly.io, Biome; and for CI, Drone and Woodpecker, which put usage, administration and reference in one sidebar):

- **A few groups, two levels.** Biome has six groups of 3 to 10 pages; uv and Deno nest a third level only in a few places. Here each group is a folder, a `dir` entry in the root `_meta.json`: open when a page loads, and collapsible for a reader who wants the sidebar shorter (Rspress's `section-header` can't collapse). The one sub-group, the three forges, is a collapsible folder inside Self-hosting. Install lives at the root, so Get started links to it with a `custom-link` to `/`.
- **Short task pages, one topic each.** Dagger's pages have an H2 per task; Buildkite has a page per step type. Writing pipelines has a page per part of the format (events and conditions, jobs and steps, files and outputs, caching, matrix, services, secrets and identity, concurrency, failures, job groups, components), and A first pipeline is only a tutorial that links to them. Long pages have H2s, so the on-page outline works.
- **The reference is regular.** Biome's and Bun's configuration references are one long page with a heading or row per key, its type and its default. The pipeline reference is tables of keys, each linking to the page that explains it, with no explanation of its own to keep in step. The CLI reference stays one page, as uv's is (Deno has a page per command), grouped like `hod --help` (`SECTIONS` in `crates/hod/src/help.rs`): an H2 per group and an H3 per command, so the on-page outline is the command list.
- **Pipelines come before hosting** because most readers write pipelines, and `hod local run` needs no server; Woodpecker, GitLab and Dagger do the same. **Self-hosting** is named for its reader, as Dagger names it, so people on a hosted Hod know to skip it. Its server pages (Quick start, Configuration, Database, TLS, Runners, Upgrading) and org pages (forges, users, secrets, OIDC, components) may split into Self-hosting and Administration when a hosted Hod exists.

Before 2026-12-03 the top bar had Get started, Self-hosting and Reference, each with its own sidebar, under a marketing home page from when the docs were to be Hod's only public page; A first pipeline held most of the format, and the pipeline reference the rest. `llms.txt` is grouped like the sidebar (`rspress.config.ts`), since Rspress groups it by top-bar item and leaves out the root page.

| Group | Pages |
|---|---|
| Get started (`start/`, and Install at the root) | Install · A first pipeline · Running locally · Editor support · Coming from GitHub Actions · Troubleshooting |
| Writing pipelines (`pipelines/`) | Events and conditions · Jobs and steps · Files and outputs · Caching · Matrix · Services · Secrets and cloud identity · Concurrency · Timeouts, retries and failures · Job groups · Components |
| Self-hosting (`self-hosting/`) | Quick start · Configuration · Database · TLS · Runners · Forges (GitHub, GitLab, Forgejo and Gitea) · Users and roles · Web UI · Secrets · OIDC identity · Components · Upgrading and stopping |
| Reference (`reference/`) | Pipeline · Expressions and values · CLI · Runner · `hod.lock` · REST API · Licences |

Explanation pages (how the engine schedules, why CEL, how secrets are masked) aren't in phase 1. When they come, they are written for users from the design docs and ADRs, not published copies of them.

## 5. Generated content

The rule: **generated files are committed, and a check fails when a fresh copy differs.** That's how `api/openapi.json` and the CLI reference work today.

- **CLI and runner reference.** `just cli-docs` writes `docs/content/reference/cli.md` and `runner.md`. The up-to-date tests change their paths: `crates/hod/src/help.rs` and `crates/hod-runner/src/main.rs`. The `__docs` commands write Rspress frontmatter (`title`, `description`) and no HTML comment, which MDX can't parse.
- **REST API reference.** The site's build copies `api/openapi.json` to `docs/content/public/openapi.json` (Rspress serves `public/` from the pages' root) (gitignored: it's a build input, and `api/openapi.json` stays the one committed copy). `reference/api.mdx` renders it with Scalar (`@scalar/api-reference-react`, MIT) inside `<BrowserOnly>`, since Rspress renders every page on the server to produce its Markdown. The Markdown copy of that page links to `/openapi.json`, which agents read directly; that link is excluded from the dead-link check. Scalar's toolbar, telemetry, hosted AI and MCP are turned off.
- **Pipeline reference** is hand-written in phase 1. A test fails when it doesn't name a key of the pipeline JSON Schema (phase 2).
- **Pipeline JSON Schema** (phase 2) is the exception to the rule: written by hand, like Woodpecker's, Buildkite's and GitLab's, because the protos describe the compiled IR, which has none of the YAML's shorthands (`cache: [npm]`, `retry: 3`, `redis: redis:7`). Tests stand in for generation instead (section 10).

## 6. Agent-readable output

Rspress's defaults, kept on:
- `llms.txt` and `llms-full.txt` at the root;
- a `.md` copy of every page, linked from the HTML;
- the "Copy Markdown" button;
- WebMCP tools in the browser.

Serving Markdown for `Accept: text/markdown` needs a little Worker code in front of the files, so it isn't built yet (section 10). `llms.txt` gets a short custom header (`llms.llmsTxt`): what Hod is, and where the pipeline reference and the OpenAPI document are.

## 7. Look

The site uses the web UI's tokens ([ui.md](ui.md)): Ember `#FF7A45` dark and `#DE5A1F` light as the accent, IBM Plex Sans and Mono, dark and light themes. They're set through Rspress's CSS variables in `docs/theme/`; the components are Rspress's own. No ejected components in phase 1.

## 8. Checks

- **just recipes:**
  - `docs-install`;
  - `docs-dev` (live reload);
  - `docs-build`: copies `openapi.json`, then `rspress build`;
  - `docs-check`: biome, then the build.
- **A `docs` job in `.hod/pipeline.yaml`**, built like the `ui` job:
  - `node:24-slim`, with a pnpm store cache keyed on `docs/pnpm-lock.yaml`;
  - `pnpm install --frozen-lockfile`, biome, `pnpm licences`, `rspress build`;
  - it runs when `changed("docs/**", "api/openapi.json", ".hod/pipeline.yaml")`.
- **A nightly `links` job** runs lychee (`lycheeverse/lychee:0.24.2-alpine`) over the pages and the README.
- **Broken links fail the build.** Rspress 2.1 checks internal links and anchors by default (`markdown.link.checkAnchors`). External links are checked by lychee, on a schedule rather than on every pull request, since other sites' outages shouldn't fail a build. No prose linter: Vale needs rules someone keeps up, and with one author it costs more than it saves.
- **Examples are compiled by the tests.** Every `version: 0` pipeline in the README and in any page is compiled by `doc_pipelines_validate` (`crates/hod/tests/it/cli.rs`), and the example files in `docs/examples/` by the pipeline tests. A page shows an example file by including it (```` ```yaml file="<root>/examples/…" ````, where `<root>` is `docs/`), never by copying it.
- **Generated references** are checked by the existing Rust tests and the OpenAPI job.

## 9. Licence

- `docs/content/` is under **CC-BY-4.0**, and the code samples in it under **Apache-2.0**. `LICENSE` gains this as a third part, and `LICENSES/CC-BY-4.0.txt` is added.
- The site's own code (`rspress.config.ts`, `theme/`) and `docs/examples/` are Apache-2.0, like everything else not listed as AGPL.
- The CLA already covers the whole repository.
- `pnpm licences` checks the site's dependencies the way the UI's are checked.

## 10. Phases

### Phase 1: the site
Built 2026-11-30 as five commits: the move, the Rspress setup, the pages and references, the API page, the pipeline reference.

- [x] Move `docs/design`, `docs/adr` and `docs/research` to `design/`, `design/adr/` and `design/research/`, and rewrite every reference. The gitignored `docs/design/mockups/` and `docs/research/ci-migration/` move by hand in each checkout. Then that `git grep` finds only this doc, and every relative link resolves.
- [x] Scaffold Rspress 2.1 in `docs/` (`package.json`, lockfile, `pnpm-workspace.yaml`, `rspress.config.ts` with `root: 'content'`, `.gitignore` for `content/public/openapi.json` and `doc_build/`).
- [x] Theme tokens (section 7), just recipes and the `docs` pipeline job, with lychee on a schedule (section 8), and the licence (section 9).
- [x] Split getting-started.md and self-hosting.md into pages (section 4), with sidebar order in `_meta.json` and a top nav in `_nav.json`; Stopping went to the Upgrading page. README, ARCHITECTURE, the Dockerfile, Compose, install.sh, the release notes and the server's quick-start hint point to the new places.
- [x] Move the references to `docs/content/reference/`, point `just cli-docs` and the up-to-date tests at them, and add frontmatter.
- [x] The REST API page with Scalar.
- [x] The pipeline reference, hand-written from [pipeline-format.md](pipeline-format.md) and the compiler's key lists: every key, its type, its default, and an example. Every example is a whole pipeline, compiled by `doc_pipelines_validate`; the component examples are included from `docs/examples/`.

### Phase 2: JSON Schema
Built 2026-11-30 as four commits.

- [x] **The schema:** `crates/hod-pipeline/schema/pipeline.json`, draft-07 (what the YAML language server and JetBrains support best), written by hand, as `hod_pipeline::PIPELINE_SCHEMA`. Every mapping refuses unknown keys, including the ones v0 doesn't support yet. The compiler's key lists moved into `hod_pipeline::keys` so tests can read them.
- [x] **Tests** (`crates/hod-pipeline/tests/it/schema.rs`, with the `jsonschema` crate): each mapping's keys equal the compiler's, and the enums its values; Hod's own pipeline, the examples and every pipeline in the README and the docs pass; near-misses the compiler refuses fail; the pipeline reference names every key.
- [x] **Where editors get it:** `hod schema pipeline` prints the one matching the CLI, and the site serves `/schema/pipeline.json` and `/schema/jobs.json` (copied in by `docs/scripts/public.mjs`). Each schema's `$id` is its URL there.
- [x] **The schema URLs never move:** `https://docs.hod.sh/schema/pipeline.json` and `https://docs.hod.sh/schema/jobs.json` are what SchemaStore's catalog and people's `$schema=` lines point to, so they stay where they are, also once versioned docs arrive: that path keeps serving the latest schema, and versioned copies go beside it. They are on `docs.hod.sh` because the schemas live in the public repo, while `hod.sh` is built from the private `hod-ci/infra`. Not on a server either: self-hosters have no one host, and editors shouldn't depend on production being up. Each server serving its own version's schema is KIL-219. The [Editor support](../docs/content/start/editor.md) page explains the `# yaml-language-server: $schema=` line; Hod's own pipeline and the examples use it.
- [ ] A schema for `component.yaml`, when component authors need it.

### Hosting
Set up 2026-12-02. The site is served at `docs.hod.sh` by a Cloudflare Worker with static assets, not Pages: Cloudflare puts new features into Workers, and a Worker can run code in front of the files later (the `Accept: text/markdown` item below). `hod.sh` is the landing page and `app.hod.sh` the Hod server; the docs are on their own subdomain so they never share cookies with the app.

- **`docs/wrangler.jsonc`** is an assets-only Worker named `hod-docs` that serves `doc_build/`:
  - `html_handling: auto-trailing-slash` matches Rspress's clean URLs. `/editor` serves `editor.html`, `/self-hosting/` serves `self-hosting/index.html`, and the `.html` and wrong-slash forms get a 307 to them.
  - `not_found_handling: 404-page` serves Rspress's `404.html` with status 404.
  - `.md`, `llms.txt`, `openapi.json`, `schema/pipeline.json` and `schema/jobs.json` are served as they are, as `text/markdown`, `text/plain` and `application/json`.
  - No `workers.dev` URL and no preview URLs.
  - `docs.hod.sh` is a Custom Domain: Cloudflare creates its DNS record and certificate, so `hod-ci/infra` must not add a record for it.
- **`docs/scripts/headers.mjs`** runs after `rspress build` and writes `doc_build/_headers`:
  - HSTS for a year, with no `includeSubDomains` or `preload`. Those are set once, on `hod.sh`.
  - A CSP that allows only the site's own files, plus the inline theme script by its hash, computed from the built pages so an Rspress upgrade can't break it unnoticed. Scalar needs `style-src 'unsafe-inline'`.
  - `nosniff` and `Referrer-Policy`.
  - A year's immutable caching for the content-hashed `/static/` files.
  - `/schema/*`: `Access-Control-Allow-Origin: *`, so vscode.dev and Monaco can fetch the schemas, and an hour's caching, not immutable, so a fixed schema reaches editors.
- **wrangler** is a pinned devDependency of `docs/`. Its esbuild and workerd install scripts are denied (`allowBuilds`), since the platform binaries come as optional dependencies.
- **`just docs-serve`** builds the site and serves it with `wrangler dev`, the way Cloudflare will. No login is needed.
- **Deploying by hand**, until Hod's pipeline does it: in a checkout of `main` with no local changes, run `cd docs && pnpm exec wrangler login` once, then `just docs-deploy`. The recipe refuses other branches, local changes and a `main` that differs from `origin/main`, then builds and runs `wrangler deploy --strict` (which refuses if the Worker was changed in the dashboard), tagging the version with the commit's short hash and subject. The free plan's limits (20,000 files, 25 MiB a file) are far above the site's size (about 230 files, 9 MB).
- **From a pipeline later:** `cd docs && pnpm build && pnpm exec wrangler deploy` with `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`. Routine deploys can use a token with Workers Editor on this one Worker. The first deploy and any route change need Workers Admin plus Workers Routes on the `hod.sh` zone, because per-Worker roles don't cover Custom Domains yet, as with `registry.hod.sh`.

### When the repo goes public
- [x] Choose the host and domain: a Cloudflare Worker with static assets at `docs.hod.sh`, deployed by hand for now (2026-12-02, "Hosting" above).
- [ ] Deploy from Hod's own pipeline, with a preview per pull request.
- [ ] Serve Markdown for `Accept: text/markdown`.
- [ ] Add both schemas to SchemaStore, so editors find them with no `$schema=` comment in the file: Red Hat's YAML extension for VS Code (`yaml.schemaStore.enable` is on by default; VS Code itself ignores the catalog), JetBrains (remote JSON Schemas, also used for YAML) and Neovim (SchemaStore.nvim). The catalog points at our URLs and the schemas stay here, as GitLab CI, Buildkite, Woodpecker, Dagger and Renovate do. The entries for `src/api/json/catalog.json`, in alphabetical order, with simple globs only (SchemaStore turns down broad ones; Hod reads only `.yaml`):
  ```json
  { "name": "Hod pipeline", "description": "Hod CI pipeline (.hod/pipeline.yaml)", "fileMatch": ["**/.hod/pipeline.yaml"], "url": "https://docs.hod.sh/schema/pipeline.json" }
  { "name": "Hod job group", "description": "Hod job group file (.hod/jobs/)", "fileMatch": ["**/.hod/jobs/*.yaml", "**/.hod/jobs/**/*.yaml"], "url": "https://docs.hod.sh/schema/jobs.json" }
  ```
  - **Strictness:** SchemaStore advises against blanket `additionalProperties: false`, but that rule binds only the schemas they host. Ours refuses unknown keys on purpose, to match `hod validate`. Since the URL serves the latest schema, an editor may accept a key an older `hod` refuses; `hod validate` decides.
  - **`versions`:** added to the catalog entries only once pipeline format `version: 1` exists, for example `/schema/v0/pipeline.json`. Until then, `hod schema pipeline` plus the `$schema=` comment is how to pin the schema to a `hod` version.
  - **Order:** deploy `docs.hod.sh`, check that both URLs return JSON with the `/schema/*` headers, open the SchemaStore pull request (public: only with the user's go-ahead), then rewrite the Editor support page: no setup in those editors, with the `$schema=` comment kept for pinning.

### At the first stable release
- [ ] Turn on `multiVersion`. Each release copies `docs/content` and the current `openapi.json` into its version's folder, so an old version's API page shows that version's API.

## 11. Left open

- When to start keeping versions: the first stable release is the plan, but alphas might need it if early users run old versions.
