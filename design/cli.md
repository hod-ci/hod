# CLI experience

Planned 2026-11-23. Phase A was built on 2026-11-23, and its command tree reshaped on 2026-11-30; phases B and C aren't started. The one open choice is the dashboard's name (phase C).

Before phase A, the CLI was a flat list of 14 commands parsed with clap derive. It did its job, but it missed conventions people now expect: it couldn't tell which repository you're in, had no login, no machine-readable output, no shell completion, and no live views. This plan fixes that in three phases. Each one ends with something people can use.

## 1. Who the CLI is for

| User | What they do | Model to follow |
|---|---|---|
| Developer, local loop | `validate` → `plan` → `run` on their machine | cargo, Docker Buildx: fast, live progress, precise errors |
| Developer, remote CI | Did my push pass? Why not? Rerun it | `gh run` (`list`, `view`, `watch`, `rerun`) |
| Developer with many repos and agents | Watch everything they're responsible for, jump to whatever fails | k9s, gh-dash: a live, keyboard-driven dashboard |
| Operator | Start runners, connect GitHub, issue tokens | flyctl, Railway: guided setup, then quiet |
| Scripts and AI agents | Trigger, poll, read logs and results | kubectl's `-o json`; the agent ideas in [ai-agents.md](research/ai-agents.md) (#13) |

## 2. Prior art

**Go's CLI libraries.** Cobra (about 44k stars: kubectl, gh, Helm, Hugo, Docker) is the default for large command trees. urfave/cli (about 24k) defines commands as data and suits small tools. Kong (about 3k) uses struct tags, and the people who use it like it. Charm's Fang wraps Cobra to give styled help and errors, `--version`, completions and man pages; Bubble Tea, Lip Gloss and Huh do full-screen views, styling and prompts.

**What carries over is conventions, not the library.** clap derive works like Kong, and clap with `clap_complete` and `clap_mangen` covers what Cobra and Fang add. The conventions those CLIs made standard:
- Noun then verb (`gh run list`), help split into sections, "did you mean" suggestions.
- Global flags, and saved contexts (kubectl contexts, gh's `hosts.yml`).
- Dynamic shell completion: real run IDs and branch names, not only flag names.
- Man pages and a Markdown reference generated from the command tree.

**What the best CLIs do beyond that** (gh, flyctl, Railway, Vercel, cargo, Buildx, Dagger):
- **Work out context instead of asking for it.** gh finds the repository from the git remote.
- **Log in once,** in the browser. Environment variables override for CI.
- **Two output modes, both treated as products:** a live, compact view on a terminal, and stable plain lines or `--json` (gh adds `--jq` and `--template`) for pipes.
- **Errors that say how to fix them.**
- **Never stuck on a prompt:** pickers only on a terminal, a flag for everything ([clig.dev](https://clig.dev)).
- **Full-screen views as separate, opt-in tools.** k9s sits next to kubectl, and gh-dash is a gh extension; neither replaces the plain commands.

Sources: [dev.to: Go CLI frameworks in 2026](https://dev.to/dmaxdev/go-cli-frameworks-in-2026-cobra-vs-urfavecli-vs-bubble-tea-529c), [LibHunt: cobra vs urfave/cli](https://www.libhunt.com/compare-cobra-vs-urfave--cli), [go.dev: CLIs](https://go.dev/solutions/clis), [charmbracelet/fang](https://github.com/charmbracelet/fang), [gh help formatting](https://cli.github.com/manual/gh_help_formatting), [Scripting with GitHub CLI](https://github.blog/engineering/principles/scripting-with-github-cli), [Primer: CLI foundations](https://primer.style/native/cli/foundations).

## 3. Rules for every phase

- **Interactive only when both stdin and stdout are a terminal.** Pickers, live redraws and full-screen views fall back to plain output otherwise, and `CI` set means non-interactive.
- **Every interactive path has a form that needs no prompts:** flags and arguments only. Agents and scripts never get stuck on a prompt.
- **Data goes to stdout and chatter to stderr.** Respect `NO_COLOR`.
- **`-o json` and `-o yaml` are a contract.** Their fields are the REST API's types (`kiln-api`), so they're versioned with the API.
- **Exit codes mean something:** 0 for success; 1 when a command fails, including `watch` or `local run` on a run that didn't succeed; 2 for usage errors (clap's default).
- **Errors end with the fix:** `401 → run kiln login`, `no project for github.com/x/y → kiln run trigger starts one`.
- **Plain output is the reference behaviour,** and the snapshot tests keep testing it. Live views are layered on top.

## 4. Phases

### Phase A: Foundations

The conventions in section 2, without any full-screen UI. No server changes except, possibly, a query for a project by repository URL.

- [x] **Command tree** (decided 2026-11-23, reshaped 2026-11-30). Server commands are noun then verb, with singular nouns as in gh. What runs on this machine is under `kiln local`, so the command says where it runs, and `kiln run` is the server's runs. Help shows the commands in sections. `[RUN]` is optional: in a checkout it means the newest run on this branch, and on a terminal with nothing to infer it opens a picker.

  ```
  kiln
  ├── Pipelines, on this machine
  │   ├── validate [-o json]            -o json prints the compiled pipeline
  │   ├── plan
  │   ├── local run                     runs the pipeline in Docker
  │   └── component init|test|publish|update   update writes kiln.lock
  ├── Runs on a server
  │   ├── login <url> / logout / ui
  │   ├── run                           bare: help, pointing to kiln local run
  │   │   ├── list                      this repo; --all for the org
  │   │   ├── view   [RUN]
  │   │   ├── watch  [RUN]
  │   │   ├── logs   [RUN] [-f] [--job]
  │   │   ├── trigger                   repo, sha and ref from git
  │   │   ├── rerun  [RUN] [--all]
  │   │   └── cancel [RUN]
  │   ├── view / watch / logs           short for run view / watch / logs
  │   ├── schedule list|view|create|edit|delete|pause|resume|run|history
  │   ├── secret list|set|edit|delete
  │   └── dash                          (phase C)
  ├── Server admin
  │   ├── runner
  │   │   ├── start                     runs kiln-runner start
  │   │   ├── install                   installs the server's kiln-runner
  │   │   └── tokens create|list|revoke
  │   ├── github setup
  │   └── webhook deliveries
  ├── completion <shell>
  └── version
  ```

  Only `view`, `watch` and `logs` get short forms, since they're typed many times a day; they take `kiln run …`'s help, so the two can't drift. Local and server commands are kept apart by name, not by a `--local` flag. CircleCI does the same (`circleci local execute`). A local run's flags given to `kiln run` (`kiln run --job test`) get a pointer to `kiln local run`. Nothing is released yet, so old names go without deprecation aliases. Since 2026-11-26 the runner is a binary of its own, `kiln-runner` ([ADR-0007](adr/0007-rust.md)): `kiln runner start` hands over to it with the server and TLS settings resolved here, installing the server's build first when there's none on `PATH` (asking on a terminal; scripts run `kiln runner install` first).
- [x] **Server options where a server is used.** `--server`, `--org`, `--ca-cert` and `--insecure-http` are on every command that talks to a server, and global within a server group (`kiln run list --server …` works), but not on local commands, which refuse them. The commands that compile a pipeline still reach the saved or `KILN_SERVER` server for published components, from the environment alone. "(needs KILN_TOKEN)" isn't in each command's help.
- [x] **`kiln login` / `kiln logout`.** `login <url>` checks the token against the server and saves the server and token in `~/.config/kiln/hosts.yaml` (mode 0600, one entry per server, as gh's `hosts.yml`; decided 2026-11-23, no OS keyring). The flags and `KILN_SERVER` / `KILN_TOKEN` still win, so CI doesn't change. Since auth phase A3 (2026-11-30), `kiln login` gets a personal `kiln_pat_` token through the browser by default (the loopback flow, [auth.md](auth.md), section 6), and `hosts.yaml` keeps one per org on a server, as Buildkite's `bk` does; `--with-token` still takes one on stdin. `kiln logout` revokes the tokens it saved, and `kiln token create/list/revoke` manages them.
- [x] **Git as context.** Inside a checkout, the `origin` remote picks the project, and the branch and HEAD fill the rest. `trigger` needs no flags; `run list` shows this project's runs (`--all` for the whole org); `logs`, `view`, `rerun` and `cancel` with no run use the newest run on this branch. The server matches the remote's URL to a project, whatever its form (`GET /orgs/{org}/projects?repo=`, decided 2026-11-23), and filters runs by `ref` and `sha`.
- [x] **`kiln view [RUN]`:** a run's jobs, their states and durations, and, for a failed job, its failing step and the command that shows its log.
- [x] **`kiln watch [RUN]`:** redraws a run's jobs in place until it ends, then leaves a summary and exits with its result, so `git push && kiln watch && deploy` works. With no run it follows the run of HEAD on this branch, and waits up to 30 s for the server to create it, since the push's webhook may not have arrived yet (decided 2026-11-23; gh, glab and bk take the newest run instead, which can be the previous push's). Piped, it prints a line per job change instead of redrawing.
- [x] **Pickers.** On a terminal, a command that needs a run and can't infer one shows an arrow-key list of recent runs (`inquire` or `dialoguer`).
- [x] **`-o, --output <table|json|yaml>`** (decided 2026-11-23, in kubectl's style) on every command that reads data: `validate` (the compiled pipeline), `run list`, `run view`, `run trigger`, `view`, `runner tokens list`, `webhook deliveries`, every `schedule` command, and `secret list`, `set` and `edit`. `table` is the default. YAML is emitted with `yaml-rust2`, which the workspace already has, from the same `serde_json::Value` as JSON, so no new dependency. More formats (`name`, `wide`, a jq filter) can come later behind the same flag.
- [x] **Shell completion** with `clap_complete`'s `CompleteEnv`: commands and flags, plus projects, run numbers and job names fetched from the server. Its dynamic engine is still behind `unstable-dynamic` (clap_complete 4.6.12), so the version is pinned exactly, as jj does (decided 2026-11-23). Users add `source <(COMPLETE=bash kiln)`, which `kiln completion bash` prints; it regenerates the glue on every shell start, so upgrades can't leave it stale. Values come from `KILN_SERVER` or the saved server within a second, else none.
- [x] **Help and docs.** An Examples section in the main commands' help, help styled with the Ember accent and grouped into sections (clap has no subcommand groups, so `help.rs` lays out the root help), man pages (`clap_mangen`), and a generated Markdown command reference, [docs/content/reference/cli.md](../docs/content/reference/cli.md) (`just cli-docs`; a test fails when it's stale).
- [x] **Fix:** `kiln trigger --help` shows two defaults for `--ref`.

**Done when:** in a checkout of a repository the server builds, `git push && kiln watch` follows the new run with no flags; `kiln run list -o json | jq` works; completion offers real run numbers; and none of the commands prompts when piped.

### Phase B: A live view for `kiln local run`

A local run has no web UI, so the terminal is its only interface. Today the logs of parallel jobs interleave in one stream. Phase B gives `kiln local run` a live view in the style of Dagger and Buildx, built with `ratatui`, and it proves the widgets Phase C reuses. No server changes.

- [ ] **Inline** (decided 2026-11-23): the view uses only the lines it needs, as Buildx does, not an alternate screen, so the terminal's scrollback stays.
- [ ] A list of jobs with their state, current step and duration, updating live; cached steps marked.
- [ ] Arrow keys select a job, and Enter expands its log; the rest stay one line each.
- [ ] A failed job opens on its own, scrolled to the failing step.
- [ ] Keys: `c` cancels the run (as Ctrl-C does), `q` leaves the view while the run goes on in plain mode, `/` searches the open log.
- [ ] When the run ends, the view is replaced by the usual summary, which stays in scrollback, and the logs stay where they are today.
- [ ] Not on a terminal, or with `CI` set or `--plain`: today's job-prefixed lines, unchanged.
- [ ] Tests: ratatui's `TestBackend` with insta snapshots, fed recorded `RunEvent`s.

**Done when:** `kiln local run` on Kiln's own pipeline shows the live view on a terminal, a failing job opens on its own, and the plain output and its snapshots are unchanged.

### Phase C: `kiln dash`, everything you're responsible for

**Comes after the web UI** (decided 2026-11-23): it reuses the web UI's change stream and its "my runs" queries, and stays a narrower terminal companion to it.

A developer who owns many repositories, with agents pushing to all of them, gets a live view across all of them in the terminal they're already working in. It's a separate command; `kiln run list` stays a plain list. It's narrow on purpose: watch, triage, act. Anything richer opens in the browser.

```
┌ kiln · acme ────────────── mine ▾ · 3 running · 2 failed ─┐
│ ● api        #412  main      test ✗        agent:claude 2m │
│ ◐ web        #88   feat/x    build ▸ 61%   itay        40s │
│ ● billing    #37   agent/fix lint ✓ test ✗ agent:codex  5m │
│ ✓ infra      #120  main      ✓ 3/3                   12m   │
├────────────────────────────────────────────────────────────┤
│ api#412 › test  (exit 101)                                 │
│   thread 'auth::expiry' panicked at src/auth.rs:88 …       │
└ ↑↓ move  ⏎ open  / filter  tab repos/agents  l logs  r rerun  c cancel  o browser ┘
```

Server prerequisites:
- [x] **The org-wide change stream** from [ui.md](ui.md), section 4: SSE events that hint at changes, with the same bearer tokens for the UI, the CLI and the MCP server. `kiln dash` is one more client of it, not a new backend. Built 2026-11-29 (`GET /orgs/{org}/events`, [rest-api.md](rest-api.md), section 6); `kiln watch` already follows its run with it.
- [ ] **Agents as principals** ([ai-agents.md](research/ai-agents.md), #7). Agents matter to Kiln (2026-11-23), so this is the full identity, not only a name on each run: an agent identity with delegation ("agent X for person Y"), scoped tokens, budgets and a kill switch. It gets a plan of its own before this phase. What the dashboard needs from it: each run's actor (person or agent) and who that agent acts for. Today `Run` has `trigger` and no actor.
- [ ] **"My runs" across projects:** runs filtered by actor and by projects the user cares about.

The CLI:
- [ ] A live list across projects, failed runs first; `/` filters; Tab groups by repository, by person or agent, or by branch.
- [ ] Opening a failed run lands on the failing step's log, scrolled to the error, using Phase B's widgets.
- [ ] Keys act on the selection: `r` rerun, `c` cancel, `o` open in the browser, `y` copy the link; later `d` for `kiln debug <step>` (VISION.md).
- [ ] Reconnects and refetches as the web UI does; never shows stale state without saying so.
- [ ] Tests: `TestBackend` snapshots, fed by a fake event stream.

Open choices:
- **The name:** `kiln dash`, `kiln top`, or `kiln ui`.

**Done when:** with runs going on in several projects, `kiln dash` shows them live; a failure gets you from the list to the failing log line in two keys; and a rerun from the dashboard starts the next attempt.

## 5. Not planned

- **A full-screen view as the default for any command.** It breaks scripts and agents, and it surprises people who expect a list they can scroll back through.
- **A plugin or extension system** (like gh's): not before 1.0.
- **Changing CLI library.** clap stays ([ADR-0007](adr/0007-rust.md)); the CLI must never link server crates (Apache-2.0 vs AGPL).
