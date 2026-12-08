# REST API

The public API of `hod-server`: what the `hod` CLI, the web UI, scripts and integrations call. It is REST and JSON over HTTP, as in the CI systems people script against (GitHub, GitLab, Buildkite) and in Rust infrastructure projects (Qdrant, Quickwit, Meilisearch, Restate). Protobuf stays where machines talk to machines: the pipeline IR and event (CEL type-checks against them) and the runner protocol ([runner-protocol.md](runner-protocol.md)). See [ADR-0001](adr/0001-protobuf-ir.md).

- **Types:** `crates/hod-api`, shared by the server and the CLI.
- **Handlers:** `crates/hod-server/src/api.rs` (routes, errors, extractors) and `api/`, one file per resource, on axum.
- **Contract:** [`api/openapi.json`](../api/openapi.json) (OpenAPI 3.1).
  - It is generated from the handlers' `#[utoipa::path]` annotations and the `hod-api` types (utoipa), served at `/api/v1/openapi.json`, and committed.
  - `just openapi` rewrites it; a test fails when the committed file is out of date.
  - `just breaking` and Hod's own pipeline check it for breaking changes with `oasdiff`, as `buf breaking` does for protos.

## 1. Conventions

- **Base path and versioning:** everything is under `/api/v1`. Additive changes (new fields, endpoints, enum values) stay in v1, so clients must ignore fields they don't know.
  - **Until Hod 0.1, v1 may break.** Nothing outside this repository calls the API yet, so a breaking change changes v1 in place, and `just breaking` is expected to flag it once.
  - From 0.1, a breaking change means `/api/v2`, served alongside v1 for a while.
- **Resources are named by people's names, not IDs:** `/orgs/{org}/projects/{project}/runs/{number}`, as Buildkite does. Runs still have UUIDs (`id`), but URLs use the project's run number. Org and project names are `[A-Za-z0-9._-]`, so they appear in paths unescaped.
- **Auth:** `Authorization: Bearer <token>`, or, from the web UI, a session cookie (section 7). Every route checks the caller's roles ([auth.md](auth.md), sections 2 and 3): the admin token, and sessions it signed in, may do anything; a user's session gets their org and project roles; and anyone may read a public project's runs, logs and files without a token (those `GET` operations list an empty security requirement in the OpenAPI document). A caller who can't see a project gets 404, one who can but lacks the role 403 (`needs the run role on the project`), and one who isn't signed in 401. People sign in through identity providers (phase A2), and the CLI acts with personal `hod_pat_` tokens: their user's roles, capped at the token's role, in the token's one org (phase A3, [auth.md](auth.md), section 6). Some changes made through a session need a recent sign-in (step-up): 401 with the problem code `reauth` (section 2). `/healthz`, `/readyz`, `/api/v1/openapi.json`, the runner downloads, signed blob URLs and each org's OIDC issuer (`/oidc/{org}/.well-known/openid-configuration` and `/oidc/{org}/jwks`, outside `/api/v1`, [ADR-0019](adr/0019-oidc-issuer.md)) need no token. Forge webhooks (`POST /orgs/{org}/webhooks/{forgejo,github,gitlab}`) carry no token either: the forge signs their body with the webhook secret instead ([forges.md](forges.md)). The git proxy (`/git/{job}/…`) takes job and push tokens ([ADR-0014](adr/0014-git-through-the-server.md)).
- **JSON:** snake_case field names; timestamps are RFC 3339 strings in UTC, `null` when unset; statuses are lowercase strings from a fixed set. Request bodies reject unknown fields, so typos fail loudly.
- **Actions** that aren't plain create, read, update or delete are `POST` to a verb under the resource: `POST …/runs/{number}/cancel`, `POST …/runs/{number}/rerun`.
- **Status and result:** a run's and a job's `status` says where it is (`queued`, `waiting`, `running`, `canceling`, `ended`, ...); once `ended`, `result` says how it ended (`null` until then), and a job's `reason_code` why it didn't succeed ([server-state.md](server-state.md), section 3). `reason` is the same for people. Clients check `status == "ended"`, not a list of final statuses.
- **Creating** returns `201 Created`, a `Location` header with the new resource's path, and the resource.

## 2. Errors

Errors are [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) problem details, `Content-Type: application/problem+json`:

```json
{"type": "about:blank", "title": "Not Found", "status": 404, "detail": "no run app#9"}
```

| Status | When |
|---|---|
| 400 | Malformed request: bad JSON, unknown or missing fields, bad values (SHA, ref, URL scheme, limit, cursor), a pipeline that doesn't compile |
| 401 | No token (with `WWW-Authenticate: Bearer`); an expired, revoked or mistyped personal token; a session that ended, or whose sign-in is too old for this change (`code: reauth`) |
| 403 | Wrong token |
| 404 | Unknown org, project, run, job, attempt or route |
| 409 | The resource's state doesn't allow it: rerunning a run that hasn't ended, a schedule name that's taken, a secret that kept changing while it was set |
| 422 | A well-formed request the server can't carry out: the repository, commit or pipeline file can't be fetched; a rerun with nothing to rerun |
| 503 | The server can't do it as configured: storing a secret without a secrets key (`HOD_SECRETS_KEY_FILE`) |
| 500 | A server failure. The detail is generic, and the cause is in the server log |

`type` stays `about:blank` until clients need to tell problems apart beyond the status; then we add problem type URIs. Meanwhile an optional `code` names the few problems a program acts on: `reauth`, a 401 for a session whose sign-in is older than 10 minutes, on a change that needs a recent one ([auth.md](auth.md), section 6). The web UI signs in again through the session's provider, then comes back.

## 3. Pagination

Lists are paginated from the start, because adding pagination later breaks clients.

- `?limit=` (default 50, at most 500) and `?cursor=`.
- The response is `{"runs": [...], "next_cursor": "…"}`. `next_cursor` is `null` on the last page.
- Cursors are opaque: clients pass them back unchanged. Today a cursor is the last run's ID (UUIDv7, so newest first is the ID order); that can change.

## 4. Endpoints (v1)

| Method and path | Does |
|---|---|
| `GET /server` | No token. `{version, source, org}`: the server's version, where its source is (AGPL-3.0, section 13) and its default org. Open to everyone since A4, so the web UI's footer links to the source for signed-out readers of public projects too |
| `GET /runner-downloads` | No token. `{version, downloads: [{target, sha256, size}]}`: the hod-runner builds the server hands out (`HOD_RUNNER_DOWNLOADS`), for `hod runner start` to install ([ADR-0007](adr/0007-rust.md)) |
| `GET /runner-downloads/{target}` | No token. One build, `application/octet-stream`; 404 for a target it has none for |
| `POST /orgs/{org}/projects` | Add a repository as a project before its first run: `{repo_url, public?}` → 201 with `{project, created: true}`, or 200 with `created: false` and the project as it is when the repository has one; `webhook_url` for Forgejo and GitLab, and `install_url` for a public GitHub repository the App isn't installed on. Looked up as a trigger's URL is. Org `owner`. 422 when the repository can't be read; for a GitHub repository the App can't see, `code` is `not_installed` and `install_url` is the App's install page ([connect-repository.md](connect-repository.md)) |
| `GET /orgs/{org}/forges` | Experimental. Owners. The forges the server has, and how a repository on each is connected: `github` `{app_slug, install_url, webhook_url}` (without `app_slug` and `install_url` when GitHub's `GET /app` fails, and with `note` saying why), `gitlab` `{url, webhook_url, events, auth}` (`auth`: `signing_token`, `secret_token` or both), `forgejo` `{url, webhook_url, events}`; a forge not configured is left out ([connect-repository.md](connect-repository.md), section 4) |
| `GET /orgs/{org}/forges/github/repositories?refresh=` | Experimental. Owners. The repositories of every installation of the GitHub App, sorted by name: `{repositories: [{id, full_name, url, private, archived, project?}], failed?: [{account, reason}]}`, `project` naming the org's project for it, if any, and `failed` the installations that couldn't be listed. Kept a minute; `refresh=true` asks GitHub again. 404 without a GitHub App, 502 when nothing could be listed ([forges.md](forges.md), section 8) |
| `POST /orgs/{org}/runs` | Trigger a manual run: `{repo_url | project, sha?, ref?}` → 201 with the run and its jobs. Without `sha`, the server reads the head of `ref` (default: the project's default branch) from the repository; 400 when the branch doesn't exist. A URL on a configured forge is looked up there (400 when the forge doesn't have it), so every URL of a repository is one project ([ADR-0023](adr/0023-repository-identity.md)); `project` runs a project's repository wherever it is now. The project is created on the first trigger for a repository, which needs the org's `member` role; later runs need the project's `run` role |
| `GET /orgs/{org}/projects?repo=&history=` | The org's projects, by name, each with `my_role`: the caller's role on it (`read`, `run` or `manage`; `read` for anyone on a public project), so a UI shows only what the caller may do. `history=N` (at most 50) adds each project's last N runs on its default branch, newest first (`number`, `status`, `result`, `attempt`, `started_at`, `finished_at`), and `slowest_job` over them (`{name, seconds}`), for the UI's history bars. `repo` finds the project for a repository whatever URL names it (`git@github.com:acme/app.git` matches `https://github.com/acme/app`): host and path are compared without case, scheme, user, port or `.git` (`hod_api::repo_key`). This is how the CLI finds the project of a checkout. Each project shows `forge` (`{kind, repo, repo_id}`) when its repository is on a configured forge, and `connected`: `false` when the GitHub App lost its repository, with `disconnected_reason` and `disconnected_at` ([connect-repository.md](connect-repository.md), section 7) |
| `GET /orgs/{org}/runs?project=&ref=&sha=&status=&trigger=&mine=&q=&branch_not=&limit=&cursor=` | The org's runs, newest first, each with its jobs' summaries (`name`, `status`, `result`, `attempt`). `ref` is a branch name or a full ref; `sha` a full commit SHA. `status` (repeatable) is `waiting`, `running`, `passed`, `failed` or `cancelled`; `trigger` is `push`, `pull_request`, `tag`, `schedule` or `manual`; `mine=true` keeps runs the caller started; `branch_not` is a glob of branches to leave out (`renovate/*`); `q` matches `#n` or a number, a SHA prefix (4 hex digits or more), or a substring of the branch or the title, ignoring case. A run has a `title` (the pull request's title, else the head commit's subject) and an `actor` (the forge login or Hod user who started it), either may be `null` |
| `GET /orgs/{org}/projects/{project}/runs?…` | One project's runs, with the same filters except `project` |
| `GET /orgs/{org}/search?q=&project=&limit=` | Experimental. For ⌘K: `{projects, runs, jobs}` matching `q`: projects by name or repository, runs as the `q` filter matches them, and the failed jobs of those runs. Only what the caller may read; `limit` (default 10, at most 50) applies to each list |
| `GET /orgs/{org}/projects/{project}/runs/{number}` | A run with its jobs. A queued job that no online runner can take says so in its `reason`; a succeeded job with outputs lists them in `outputs`, by name, as JSON (`{"version": "1.2.0", "publish": true}`) |
| `POST /orgs/{org}/projects/{project}/runs/{number}/cancel` | Cancel. Idempotent; returns the run, `canceling` until its runners have stopped its jobs |
| `POST /orgs/{org}/projects/{project}/runs/{number}/rerun` | Rerun an ended run as its next `attempt`: `{"jobs": "failed"}` (the default; an empty body works too) reruns the jobs that ended with `failure`, `error`, `cancelled` or `timed_out` and every job that needs them, keeping the others' results and files; `{"jobs": "all"}` reruns every job. Returns the run; 409 while it is still going, 422 when nothing failed |
| `GET /orgs/{org}/projects/{project}/runs/{number}/jobs/{job}` | A job with its `outputs`, as in the run, and its `attempts`: one per assignment, with its runner, `started_at` (`null` if the runner never confirmed it), result and reason code, its `steps` with their outcomes (`success`, `failure`, `skipped`, `cached`, `cancelled`, `timed_out`), and, for a job with a gateway guard, `guard`: its `origin`, `mode` (`audit` or `block`) and `hosts`, each with the `step` it happened during (0: outside the steps), `name`, `address`, `port`, `protocol`, `verdict` (`allowed` or `blocked`) and `count` |
| `GET /orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log?offset=&attempt=` | The job's log from a byte offset; the latest attempt's unless `attempt` names another |
| `GET /orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log/stream?offset=&attempt=` | The same log as Server-Sent Events, live until the attempt ends (section 5) |
| `POST /sessions/codes` | Experimental. A one-time code for signing a browser in: `{code, expires_at}`, good once, for 60 s. `hod ui` opens `/login?code=…` with it (section 7) |
| `POST /sessions` | Experimental, no token. Sign a browser in with `{code}` or `{token}` (the admin token): 204 with the session cookie; 403 for a code or token that isn't valid |
| `DELETE /sessions/current` | Experimental. Sign out: deletes the session and clears its cookie. 204 |
| `POST /orgs/{org}/tokens` | Members, from a browser session signed in under 10 minutes ago; never a token. Mint a personal token for yourself: `{name, role?, days?}` → 201 `{token, info}`. `role` (`read`, `run`, `manage`, `owner`) is at most what your org role allows, and the default; `days` is 30 by default, at most the org's `token_max_days` |
| `GET /orgs/{org}/tokens?all=` | Your tokens in the org, newest first, never their secrets; `all=true` (owners) everyone's |
| `DELETE /orgs/{org}/tokens/{id}` | Revoke your own token, or as an owner anyone's: 204. A token may revoke itself (`hod logout`). Its open streams end |
| `GET /tokens` | Your personal tokens in every org you belong to, newest first, never their secrets. Only from a browser session: a token works in one org and doesn't see the others (403 for a token or the admin token) |
| `GET /tokens/current` | The personal token the request was sent with: `{id, org, name, role, user, user_name, created_at, expires_at, last_used_at}`; 404 for anything else |
| `POST /orgs/{org}/tokens/cli-codes` | As `POST /orgs/{org}/tokens`. Approve a token `hod login` asked for: `{port, state, code_challenge, name, role?, days?}` → 201 `{redirect}`, `http://127.0.0.1:<port>/callback?code=hod_cli_…&state=…` (the port is 1024 to 65535; the host is always 127.0.0.1) |
| `POST /tokens/exchange` | No token. Trade `{code, code_verifier}` for the token (201 `{token, info}`): the code works once, within a minute, and only with the verifier whose base64url SHA-256 was the challenge (RFC 7636 S256). A wrong verifier uses the code up |
| `GET /orgs/{org}/events?project=&run=` | Experimental. Changes to runs and jobs as Server-Sent Events that hint at them: the org's, one project's, or one run's (`run` is a number and needs `project`) (section 6) |
| `POST /orgs/{org}/webhooks/forgejo` | A Forgejo webhook, signed (`X-Forgejo-Signature`) instead of the admin token. Stored and answered at once: 202 with the delivery (`pending`, or `ignored` with its `reason`); 200 with the stored one for a redelivery; 401 for a bad signature; 404 when no Forgejo is configured. Pushes and pull requests become runs in the background ([forges.md](forges.md)) |
| `POST /orgs/{org}/webhooks/github` | A GitHub App's webhook, signed with the App's webhook secret (`X-Hub-Signature-256`). As Forgejo's; "Re-run" on a check run or suite reruns jobs, a redelivery of a failed delivery is processed again, and the check events Hod's own check runs cause are answered 204 without being stored ([forges.md](forges.md), section 8) |
| `POST /orgs/{org}/webhooks/gitlab` | A GitLab webhook, signed with `HOD_GITLAB_SIGNING_TOKEN` (`webhook-signature`, GitLab 19.0 and later) or checked against `HOD_GITLAB_WEBHOOK_SECRET` (`X-Gitlab-Token`). As Forgejo's; "Resend Request" keeps the delivery's ID, so it starts nothing new ([forges.md](forges.md), section 9) |
| `GET /orgs/{org}/webhooks/deliveries?limit=` | Webhook deliveries, newest first: `status` (`pending`, `done`, `ignored`, `failed`), `reason`, and the `run` (`project#number`) a delivery started. A GitHub installation event that changed projects is `done` without a run |
| `GET /orgs/{org}/schedules?project=` | The org's schedules ([scheduling.md](scheduling.md)), by project and name: each with its next three fire times (none while paused) and its `last_fire` |
| `POST /orgs/{org}/projects/{project}/schedules` | Create a schedule: `{name, cron, timezone?, branch?, overlap?, catch_up?, only_if_changed?}` (`UTC`, the default branch, `skip`, 3600 s, `false`). The cron, time zone and catch-up (60 s to a week) are checked, and the branch must exist: 400 otherwise. The pipeline at the branch's head is compiled; if it doesn't compile, or the repository can't be read now, the schedule is still created, with `warnings`. 201; 409 when the project has a schedule with that name |
| `GET`, `PATCH`, `DELETE /orgs/{org}/projects/{project}/schedules/{name}` | A schedule; change it (absent fields stay; a new cron or time zone moves the next fire time); delete it with its fires (204). Its runs stay |
| `POST /orgs/{org}/projects/{project}/schedules/{name}/pause`, `…/resume` | Pause; resume from the next slot after now, without catching up. Idempotent; return the schedule |
| `POST /orgs/{org}/projects/{project}/schedules/{name}/run` | Run it now, paused or not, whatever `only_if_changed` says: 202 with the pending fire. The run starts in the background |
| `GET /orgs/{org}/projects/{project}/schedules/{name}/fires?limit=` | Its fires, newest first: `scheduled_for`, `manual`, `status` (`pending`, `done`, `skipped`, `failed`), `reason`, and the `run` (`project#number`) |
| `POST /orgs/{org}/runner-tokens` | Create a registration token: `pool` (default `default`), `one_time`, `expires_in` (seconds). The response holds the secret (`token`, `hod_reg_…`), the only time it is shown. 201 |
| `GET /orgs/{org}/runner-tokens` | Registration tokens, newest first, without secrets; the server's configured token is listed as `configured` |
| `DELETE /orgs/{org}/runner-tokens/{id}` | Delete a token created through the API; runners that used it keep running. 204 |
| `GET /orgs/{org}/runners` | The org's runners: online and draining, then offline (not seen for 10 minutes), then those gone in the last day. `busy` is how many jobs each holds a lease on |
| `DELETE /orgs/{org}/runners/{id}` | Deregister a runner: its access tokens stop working and its key is refused, so it must register again. Its running jobs' leases stop renewing and their job tokens stop working at once (no more secrets, identities or pushes); the jobs are requeued when their leases expire. 204 |
| `GET`, `POST /users` | Server admins. Users, oldest first, with `identities` (`[{provider, login}]`, the provider by its configured name) and `last_sign_in_at`; `POST {name, email?, server_admin?}` creates one (201). Sign-in (auth.md, section 5) makes users too |
| `PATCH /users/{user}` | Server admins (+ step-up). `{disabled?, server_admin?}`: a disabled user is signed out everywhere, their sessions and tokens stop working and their streams end. 409 for disabling yourself, dropping your own admin, or changing a server admin named in config |
| `GET`, `PATCH /orgs/{org}` | `{name, default_project_role, role_rule, token_max_days, my_role}`: the project role every member gets (`read`, `run` or `manage`), the role rule (auth.md, section 5), the longest a personal token may last, and the caller's own role (`owner` for server admins). `PATCH` needs the `owner` role |
| `POST /orgs/{org}/role-rule/try` | Owners. `{rule}` → `{role, claims}`: what the rule gives the caller, tried on the claims of the sign-in that made their browser session, without saving it. 400 for a rule that doesn't check, and `no_claims` for a session that didn't come from a provider |
| `GET /orgs/{org}/members` | Owners. `{members: [{user, name, role, source, rule_role, email, identities, last_sign_in_at, created_at}]}`, by name. `rule_role` is the role rule's, beside a manual grant that beats it |
| `GET`, `POST /orgs/{org}/invites` | Owners (+ step-up to create). Invite links, newest first: `{id, role, max_uses, uses, state, expires_at, created_by, created_by_name, created_at}`, `state` being `live`, `used_up`, `expired` or `revoked`. `POST {role, max_uses?, days?}` (1 and 7 by default; at most 1000 and 30) → 201 `{info, url}`, the link `…/invite#hod_inv_…` shown this once |
| `DELETE /orgs/{org}/invites/{id}` | Owners (+ step-up). Revoke an invite link: nobody else joins with it (204) |
| `POST /invites/accept` | A user's browser session, never a token or the admin token. `{token}` joins the invite's org → `{org, role}`. A member keeps a higher role they had. One answer, 404 `invite_invalid`, for a secret that's unknown, used up, expired or revoked, and for a disabled user |
| `PUT`, `DELETE /orgs/{org}/members/{user}` | Owners. `PUT {role}` gives a user `viewer`, `member` or `owner` (204); `DELETE` removes them and their project roles. 409 when it would leave the org without an owner |
| `PATCH /orgs/{org}/projects/{project}` | The project's `manage` role. `{public}`: let anyone read its runs, logs and files. Returns the project |
| `GET /orgs/{org}/projects/{project}/members` | The project's `manage` role. Members' own roles on the project, with their `identities` |
| `PUT`, `DELETE /orgs/{org}/projects/{project}/members/{user}` | The project's `manage` role. `PUT {role}` gives an org member `read`, `run` or `manage` on the project, on top of what the org gives them (204); 422 for someone outside the org |
| `GET /orgs/{org}/audit?limit=&cursor=&actor=&action=&target=&after=&before=` | Owners. Who changed what, newest first: `{events: [{id, at, actor, actor_name, action, target, details}], next_cursor}`. `actor` is a user ID or `admin`; `action` a comma-separated list of action names (`OrgMembers,Runners`); `target` a prefix (`app/`); `after` and `before` RFC 3339 times |
| `GET /orgs/{org}/secrets?project=` | Secrets, never with values ([secrets.md](secrets.md)): the org's, or with `project`, what that project's runs see (its own, and the org-wide ones it doesn't override) |
| `GET`, `PUT`, `PATCH`, `DELETE /orgs/{org}/secrets/{name}` | An org-wide secret. `PUT {value, rule?}` creates it (201) or replaces its value (200): at least 8 bytes, at most 48 KiB; `rule` is a CEL bool over `event`, checked when set (400 otherwise). `PATCH {rule}` changes only the rule. `DELETE` (204) keeps its releases. 409 when it kept changing while being set, 503 without a secrets key |
| `GET`, `PUT`, `PATCH`, `DELETE /orgs/{org}/projects/{project}/secrets/{name}` | A project's secret, the same way. It wins over an org-wide secret of the same name |

## 5. Logs

`{job}` is the job's name, percent-encoded: a matrix instance's has spaces and may have `/` (`test%20%28linux%2C%201.22%29`). Jobs in responses carry `matrix_of`, the job key of a matrix instance. Runs and jobs in a concurrency group carry `concurrency_group` ([pipeline-format.md](pipeline-format.md), section 12); a `waiting` run's `reason`, and a waiting job's, say what holds the group: `waiting for concurrency group prod (web run #12 holds it)`.

`GET …/jobs/{job}/log?offset=N` returns the log's bytes from `N` as `text/plain`, with ANSI codes kept, plus two headers:
- `hod-log-next-offset`: the offset to ask for next;
- `hod-log-complete`: `true` once the attempt has ended and the response reaches the end of its log.

Each attempt has its own log; `?attempt=` reads an earlier one.

This is GitLab's job trace model. HTTP `Range` requests can be added for tools that expect them.

`GET …/jobs/{job}/log/stream` follows an attempt live as Server-Sent Events:
- It starts at `Last-Event-ID` if the client sends one (a reconnect), otherwise at `?offset=` (default 0). The attempt is fixed when the stream opens: the latest, unless `?attempt=` names another.
- `event: log` carries `{"offset": N, "text": "…"}`, and its `id` is the byte offset after it. Log bytes travel as JSON because SSE would split a bare `\r` (progress bars) into lines. The text is UTF-8: a character cut by a chunk boundary waits for the rest, and invalid bytes become U+FFFD; offsets still count the log's raw bytes, so a resume is exact.
- `event: end` carries `{"attempt": n, "result": "…"}` once the attempt has ended and everything before it has been sent; then the stream closes.
- A comment every 15 s keeps proxies from closing an idle stream, and `X-Accel-Buffering: no` keeps nginx from buffering it.

**Services** have logs of their own: `GET …/jobs/{job}/services/{service}/log` and `…/services/{service}/log/stream` work like the job's, with the same headers, events and `?attempt=`. A service the job's pipeline doesn't declare is a 404; a declared one that hasn't written anything yet has an empty log. A job's attempts (`GET …/jobs/{job}`) list their `services`: name, image, status (`starting`, `ready` or `exited`), exit code and times. Ended attempts' service logs are archived with the job's, at `logs/{job}/{attempt}/services/{name}.log`.

`hod logs -f` streams each running job's log, and reads ended attempts with the plain endpoint. `hod logs --service <name>` does the same for that service of each job that has it.

**Rows** (experimental, `x-hod-stability: experimental`): the same log as the server's terminal model left it, one numbered row per line ([logs.md](logs.md)). A row has its number `n` (never changes), `ts` (Unix ms of its first byte), `step`, `group`, flags (`hod`, `cut`, `rewritten`), a `mark` from a workflow command (`::error file=…,line=…::`), its text as `spans` (each `{text, style}`, the style an index into the log's style table) and as `plain`, and its width in `cols`. Rows of the live area, the last lines of a running log that may still change, are numbered 0.

- `GET …/jobs/{job}/rows?from=&to=` returns `{rows, styles, live, total, complete}`: rows `from..=to` (at most 5,000), the styles they use by index, the live area when they reach the end of a running log, how many rows are final, and whether that is all. `?tail=N` reads the last `N` instead; `?fields=plain` leaves out spans and styles.
- `GET …/jobs/{job}/rows/stream` follows them as Server-Sent Events: `rows` (`{rows, styles}`, with only styles not sent before; `id` is the last row's number), `live` (`{rows, styles}`, the whole live area whenever it changes, empty once the log ends), then `end` (`LogEnd`). It starts after `Last-Event-ID`, or `?after=`.
- `GET …/jobs/{job}/groups` returns `{groups, complete}`: the setup and each step (titled with its name), and the program's `::group::`s inside them, each with `first` and `last` rows (`last` absent while open).
- `GET …/jobs/{job}/rows/search?q=` returns `{hits: [{n, ranges}], next, total}`: rows whose `plain` matches, with where in characters. Plain text ignoring case by default; `regex=true` and `case=true` change that. At most `limit` hits (100, up to 1,000) and 500,000 rows scanned per request; go on from `next` with `from`. The live area isn't searched.
- `GET …/jobs/{job}/rows/overview?buckets=` returns `{total, buckets, first_error}`: the rows in up to 2,000 runs of about the same size, each with its time range, error and warning marks and step, for a minimap.

All take `?attempt=`, and `…/services/{service}/rows`, `/rows/stream`, `/groups`, `/rows/search` and `/rows/overview` do the same for a service. A log archived before rows existed gets them the first time they are asked for.

## 6. Run and job events

Experimental (`x-hod-stability: experimental` in the OpenAPI document): public and documented, but it may still change. `GET /orgs/{org}/events` follows changes as Server-Sent Events that hint at them, the design in [ui.md](ui.md), section 4:

- `event: hello` comes first, with `{"server_time": …}`, so a client can count running times without trusting its own clock. Fetch what is shown after it: the stream is already following, so nothing changed since is missed.
- `event: run` carries a `RunHint`: `{id, project, number, version, status, result, attempt, started_at, finished_at}`. `event: job` carries a `JobHint`: `{id, run, name, version, status, result, attempt, started_at, finished_at}`. Anything else (steps, attempts, outputs, logs) is fetched from the run and job endpoints.
- `event: project` carries a `ProjectHint`, `{name}`: a project was created, by `POST /orgs/{org}/projects` or by its first run. It goes to streams of the whole org, never of one project or run; a stream that sees only the org's public projects gets it for a public one. Fetch the project list again (KIL-166).
- A hint may come more than once or out of order: drop any whose `version` is below the one held. Runs and jobs carry their `version` in every response. A job's version also grows when its steps, services or gateway guard report change, so the run page can refetch the job.
- `event: resync` (`{}`) means changes may have been missed (the client fell behind, or the server lost its database's announcements): fetch again. Nothing is replayed, and there's no `Last-Event-ID`: after a reconnect, fetch again too.
- Deleted runs aren't announced. Only retention deletes runs, and only old ended ones; a list drops them at its next fetch, and a run that answers 404 is gone.
- Headers `X-Accel-Buffering: no` and `Cache-Control: no-store`, and a comment every 15 s, as for logs.

How it works: a trigger on `runs` and `jobs` announces each changed run on `hod_runs` (`<org id> <run id>`) once per transaction, at commit. Every server listens; one with streams of that org open gathers a run's announcements for 250 ms, reads the run and its jobs once, and sends only the rows whose version grew since it last sent them. So it works across servers, and costs a read per changed run per 250 ms only where someone is watching. `hod watch` follows a run this way. A new project is announced on `hod_projects` (`<org id> <name>`) by the one query that inserts projects, at commit; a stream limited to the public projects lists them again when it hears of one, so the new project's runs reach it.

## 7. Browser sessions

Experimental. The web UI signs in with a cookie, not a token kept in the browser: page scripts never see a secret, so an injected script (through log text, say) can't steal one. Grafana, Argo CD, Concourse, Woodpecker and Jupyter do the same.

- **Signing in.** People sign in through an identity provider or GitHub at `/login/<provider>`, which ends in a new session ([auth.md](auth.md), section 5; `GET /sessions/providers` lists them). `hod ui` asks for a one-time code (`POST /sessions/codes`, with the CLI's token) and opens `/login?code=…`, like Jupyter's `?token=` links; the page trades the code for a session (`POST /sessions`). Without the CLI, the admin token can be pasted on `/login` instead. A code works once, for 60 s, and is kept only as a hash.
- **The cookie:** `__Host-hod_session` (`Secure`) when the server's public URL is `https`; else `hod_session_<port>`, so plain-HTTP development works, and servers side by side on one host don't sign each other out (cookies aren't kept apart by port); always `HttpOnly`, `SameSite=Strict` and `Path=/`. Every endpoint that takes the admin token takes the cookie too, the event and log streams included.
- **Lifetime:** a session ends after 7 days unused or 30 days in all (Grafana's defaults), on sign-out, and when the admin token changes: each session records which token signed it in. Sessions are kept only as hashes. A user's session ([auth.md](auth.md), section 5) doesn't end with the admin token; it ends when the user is disabled, and is created anew at each sign-in. `GET /sessions/current` says who the session is for, and their orgs.
- **Cross-site requests.** A request that changes something (any method but `GET`, `HEAD` and `OPTIONS`) and is signed in by the cookie must come from the UI's own pages: `Sec-Fetch-Site` must be `same-origin` or `none`, or, from a browser that doesn't send it, `Origin` must match the public URL; otherwise 403. This is the check Go 1.25's `CrossOriginProtection` makes, with no CSRF tokens. Requests with a bearer token aren't checked: browsers never add one by themselves.

## 8. Not yet

- Service accounts: org-owned tokens that outlive a person.
- Problem type URIs.
- `ETag` and conditional requests.
- An HTML page rendering the OpenAPI document.
