# CI for AI agents

Research for Kiln's agent-facing design, 2026-11-22: how CI is changing as coding agents write most changes, how other CI systems serve agents, where MCP is heading (including "code mode"), and what Kiln takes from it. Related: [live-updates.md](live-updates.md) and [ui.md](../design/ui.md). Nothing here is decided yet; the ideas are ranked at the end.

## What's changing

- **Volume.** Reported examples: Anthropic's CI job volume grew 25-fold in six months as Claude came to write about 80% of its code, and Linear's test suites nearly quadrupled in 2026. GitHub's Octoverse 2025 counted 43.2M merged pull requests a month, up 23%. When CI becomes the bottleneck, queues grow and teams cut checks, which builds up "verification debt" (SpecStory).
- **Agents come from outside.** JetBrains' State of CI/CD 2026 reports that 28% of organizations use their CI/CD tool through MCP or agent skills, against 10% using an assistant built into the CI product (as reported by the Zylos summary; the report itself refused automated fetching). The agent is Claude Code, Cursor or Codex, not the CI's own chatbot.
- **Bounded autonomy.** Research on agentic CI/CD concludes that agents work best "within human-governed approval structures" rather than with independent control (arXiv 2605.07062).
- **The verification gap.** Background agents (Cursor's cloud agents, Codex, Ramp's Inspect on Modal, Dagger's container-use) each work in an isolated environment. Unit tests are easy there; checking a change against real services is the hard part. Ramp's sessions boot the product with its services, a browser and logs before opening a pull request.

## How CI systems serve agents

### Buildkite's MCP server

The best published account of designing CI tools for agents (Buildkite engineering blog, 2025-12-01, and changelog, 2026-07-29).

- **Raw logs fail.** Job logs are raw terminal streams with ANSI codes, progress bars and lines rewritten in place. Given a 200 MB log, a model "fixates on the first error it encounters" and misses the real failure, which often comes later. A `tail_logs` tool alone was not enough. Letting the agent `grep` log files on disk was rejected as "too brittle", and it doesn't work in hosted or containerized setups.
- **Logs become rows.** A preprocessing step strips ANSI codes, keeps lines that were printed then cleared, extracts timestamps, records groups, and writes rows to Parquet with `timestamp`, `content`, `group`, `flags` and a row number, for fast random access without spending tokens. Finished jobs' rows are kept; running jobs' for 30 s. The cache can be shared (`BKLOG_CACHE_URL`, e.g. S3).
- **Four log tools.** `tail_logs` (the last N rows, "the starting point for most investigations"), `search_logs` (a regex with context lines), `read_logs` (a window from a row number, forward or back) and `get_logs_info` (size, rows, groups).
- **One call for a failure.** `get_build_failure_summary` goes from "the build failed" to a likely cause: build state, failed jobs, useful log tails, annotations, failed tests, and jobs still running that "have already signaled that they'll fail". It is "deliberately bounded"; the other tools drill down from it.
- **Trimmed responses.** Tools return a subset of fields to save tokens.
- **Auth.** OAuth for interactive tools; API tokens with least-privilege scopes for headless agents; a read-only mode. `readOnlyHint` and `destructiveHint` are "hints. They don't grant permissions or enforce anything."
- **How they designed it.** An agent works on a real failure, and its whole trace goes to a fresh session, which says where the reasoning broke and which tools were missing. The lessons: wrapping a REST API in MCP tools and expecting the model to stitch it together is "rarely the best" design; the lever is "the shape of the tools you expose": "make the right moves the easiest ones".

### Nx Cloud's self-healing CI

- `nx fix-ci` runs after the tasks, even failed ones, and is a no-op when everything passed. An agent reads the failure, uses Nx's project graph to find the cause, and **reruns the failed task with its fix** to verify it.
- The fix is proposed in the pull request with its reasoning and a diff, and applied from the PR, the editor or locally (`nx apply-locally`).
- It is committed automatically only when the task matches an allowed pattern (`self-healing.auto-apply-patterns`, e.g. `*format*`, `*lint*`), the agent is "highly confident", and the fix is verified. A preset covers deterministic checks.
- Guidance goes in `.nx/SELF_HEALING.md` (confidence rules, paths that are off limits, preferred fixes), which takes precedence over `CLAUDE.md`. A local agent can fetch CI failures and fixes through Nx's MCP server.

### Others

- **CircleCI:** a hosted MCP server with a curated set of actions, and a CLI MCP that exposes the whole CLI; flaky-test detection, rollbacks and config help.
- **GitHub Actions:** no MCP server of its own; GitHub's general server has an `actions` toolset.
- **Dagger:** an `LLM` type in its engine, with Dagger Functions as tools, and container-use, an MCP server that gives each agent its own container on its own git branch (experimental).

## Code mode

Agents increasingly write code that calls tools, rather than calling one tool per model turn.

- **Cloudflare, "Code Mode" (2025-09-26).** MCP schemas become a TypeScript API with doc comments, and the model writes code against it. "LLMs are better at writing code to call MCP, than at calling MCP directly", because they have seen far more real TypeScript than tool calls, and because every tool result otherwise passes through the model "just to be copied over". The code runs in a V8 isolate (milliseconds to start) with **no internet access**: it reaches MCP servers only through bindings that hold the credentials, so it can't leak keys. In the example, every output is typed `[key: string]: any`, because the servers declared no output schema.
- **Anthropic, "Code execution with MCP" (2025-11-04).** MCP servers become a tree of code files that the agent reads as needed, or a `search_tools` tool with a detail level. Data is filtered in code, so the agent "sees five rows instead of 10,000"; loops such as polling run in code; results can be kept in files, and working code saved as skills. One workflow went from 150,000 to 2,000 tokens. Running agent code needs "a secure execution environment with appropriate sandboxing, resource limits, and monitoring". An independent benchmark measured 78.5% fewer input tokens with the same success rate and slightly higher latency.
- **Claude Code's Code Mode** (v2.1.323, 2026-11-12; experimental, off by default, `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1`, interactive terminal only). Claude writes JavaScript that makes several tool calls (Bash, Read, Edit, MCP tools) in one step and returns only the answer.
  - Each call still goes through `deny`/`ask` rules and `PreToolUse` hooks under the tool's own name.
  - The JavaScript and its tool calls run outside the OS sandbox; only shell commands are sandboxed.
  - In auto mode, the classifier reviews "the code, not each tool call", and it "doesn't see values computed at run time".
  - Waiting code stops after ten minutes; background code can run for up to two hours.
  - A `PostToolUse` hook on `REPL` can redact results.

## Where MCP is heading

**The 2026-07-28 specification:**
- **A stateless core.** `initialize` and `Mcp-Session-Id` are gone; each request carries the version, client and capabilities in `_meta`. State lives in explicit handles: "mint an explicit handle from a tool and have the model pass it back as an argument."
- **Multi round-trip requests** replace server-initiated elicitation, sampling and roots: the server answers `input_required`, and the client retries with the answers. This is how a server asks for confirmation now (Supabase's example is a query that would delete data).
- **`Mcp-Method` and `Mcp-Name` headers** on Streamable HTTP, so gateways and servers can authorize and rate-limit per tool without parsing the body.
- **Cacheable lists:** `tools/list`, `resources/read` and the other lists carry `ttlMs` and `cacheScope`, in a deterministic order.
- **Authorization hardening:** issuer validation (RFC 9207), credentials bound to an issuer, and Client ID Metadata Documents in place of dynamic client registration.
- **Tasks** move into the `io.modelcontextprotocol/tasks` extension (`tasks/get`, `tasks/update`), with change notifications on a `subscriptions/listen` stream. Other extensions: MCP Apps and Enterprise Managed Authorization.
- **Deprecated:** Roots, Sampling and Logging, and the old HTTP+SSE transport, each with about a year of support.

**The roadmap (2026-08-22; direction only, no dates):**
- Server-initiated events ("webhooks and channels, so clients aren't left polling for results"), and Tasks matured into the core spec.
- One HTTP transport, local servers included.
- **Agent identity and delegation:** DPoP (RFC 9449), Workload Identity Federation, standard token exchange, with the IETF OAuth and WIMSE groups.
- One clear contract for tool results, which today "can carry the same output in more than one form".
- Progressive discovery: "a small entry point" that reveals more of the catalog as the conversation narrows.
- Server Cards: `.well-known` metadata that describes a server without connecting to it.

## Ideas for Kiln

Ranked by how much they matter. None is decided.

| # | Idea | Why it fits Kiln |
|---|---|---|
| 1 | **Structured log rows** | Rows (`row`, `ts`, `step`, `group`, `flags`, `text`, plus a copy with ANSI stripped) as the main log format, not a second copy built afterwards as Buildkite did. Agents search and read rows; code-mode agents filter them; the UI and line addresses (`#L142`) use the same rows. Open in [ui.md](../design/ui.md), section 3 |
| 2 | **A typed API, generated once** | MCP tools **with output schemas**, the REST API and a TypeScript SDK (protobuf-es) from one source, so code-mode agents never see `any` and the three never drift apart. Filters, pagination and field selection on every list |
| 3 | **A few curated moves on top** | `failure_summary` (bounded: failed jobs and steps, relevant rows with their addresses, failed tests, a likely cause, known flakiness), `verify`, `search_logs`, `exec`. Buildkite's "make the right moves the easiest ones" and code mode's composable primitives aren't in conflict: the primitives are typed, and the curated moves are the entry points. The failure summary is also the UI's explanation above the logs: one feature, two outputs |
| 4 | **A verify API** | "Run this change and tell me": a commit or a patch becomes a scratch run (no forge status, low priority, shared cache). It returns a **handle**, not a blocking wait: completion comes through MCP Tasks and subscriptions, on the same events as the UI's SSE stream. Claude Code's ten-minute limit on waiting code and the roadmap's server-initiated events both point this way |
| 5 | **Reproducing the failing environment** | `kiln debug <step>` (already in VISION.md) as a tool: run commands in the failed step's image and workspace with its cache restored. Closes the verification gap the research describes. Code mode's main cost is needing a secure sandbox, and Kiln already is one: isolated, cached, with the project's own environment |
| 6 | **Speed at agent volume** | Already strong: the content-addressed step cache, `changed_files` in CEL, `kiln plan`. Add: cancelling runs superseded by a newer push, reporting a job as failing as soon as its first test fails, and tiers (affected checks per push, the full suite before merge) |
| 7 | **Agents as principals** | An agent identity with delegation ("agent X for person Y"), tokens scoped per tool (read, rerun, trigger, scratch runs only), compute budgets and rate limits per agent, and a kill switch. Enforced on the server per tool, using `Mcp-Name`. Follows the MCP roadmap's token exchange and workload identity; agents running inside Kiln jobs get job-scoped tokens, as in ADR-0013 |
| 8 | **Agent changes are untrusted** | Agent-authored changes go to untrusted runner pools (ADR-0003), with no secrets and limited network access |
| 9 | **Log content is untrusted input for agents** | A test can print "ignore previous instructions", and in code mode log text flows straight into the agent's code without the permission classifier seeing it. Log and test output only ever appear as typed, labelled data fields, never in tool descriptions or messages |
| 10 | **Self-healing, done Nx's way** | Propose a fix, verify it with a scratch run, and commit by itself only for deterministic checks (format, lint, generated code). Guidance in a file in `.kiln/`. Confirmations use multi round-trip requests. Builds on 4 and 5 |
| 11 | **Flaky tests as data** | Agents waste effort "fixing" flaky tests. Flakiness in the failure summary, and quarantine, stop that. Already planned; agent volume makes it more urgent |
| 12 | **Evaluating the tools with agents** | A set of real failures, agents working them through Kiln's MCP server, and a fresh session reviewing each trace for broken reasoning and missing tools. Run in CI as the AI layer's eval |
| 13 | **Responses sized for tokens** | Bounded defaults, field selection, cursor pagination, errors that say how to fix them (as `kiln validate` does with file:line:col), cacheable `tools/list` with `ttlMs`, a small curated tool set with the rest discoverable, and an `llms.txt` |
| 14 | **Push, not polling** | Agents subscribe to the same events as the UI (SSE, MCP subscriptions) rather than polling |

## Sources

- [Designing log navigation tools in the Buildkite MCP server](https://buildkite.engineering/designing-log-navigation-tools-in-the-buildkite-mcp-server/) (2025-12-01)
- [Buildkite MCP server gives agents a fast path through failed builds](https://buildkite.com/resources/changelog/381-buildkite-mcp-server-gives-agents-a-fast-path-through-failed-builds/) (2026-07-29)
- [Buildkite MCP tools](https://buildkite.com/docs/apis/mcp-server/tools)
- [Nx self-healing CI](https://nx.dev/docs/features/ci-features/self-healing-ci)
- [CircleCI MCP server](https://circleci.com/mcp/)
- [Dagger: containing agent chaos (container-use)](https://dagger.io/blog/agent-container-use), [Dagger: LLMs and environments](https://docs.dagger.io/cookbook/agents)
- [SpecStory: CI for coding agents](https://specstory.com/learning/ci-cd/ci-for-coding-agents)
- [JetBrains: State of CI/CD 2026](https://blog.jetbrains.com/teamcity/2026/10/state-of-cicd-2026-report/), [Zylos: agentic CI/CD](https://zylos.ai/research/2026-05-12-agentic-cicd-ai-driven-delivery-pipelines/)
- [From Assistance to Agency: autonomy and control in CI/CD pipelines (arXiv)](https://arxiv.org/pdf/2605.07062)
- [Ramp Inspect architecture](https://wavect.io/blog/ramp-inspect-background-coding-agent-infrastructure-2026/), [Qovery: coding agents' broken loop](https://www.qovery.com/blog/coding-agents-broken-loop)
- [Cloudflare: Code Mode](https://blog.cloudflare.com/code-mode/) (2025-09-26)
- [Anthropic: Code execution with MCP](https://www.anthropic.com/engineering/code-execution-with-mcp) (2025-11-04), [aimultiple benchmark](https://aimultiple.com/code-execution-with-mcp)
- [Claude Code docs: Code Mode](https://code.claude.com/docs/en/code-mode.md)
- [MCP: the 2026-07-28 specification](https://blog.modelcontextprotocol.io/posts/2026-07-28/), [MCP: the new roadmap](https://blog.modelcontextprotocol.io/posts/mcp-roadmap/) (2026-08-22)
