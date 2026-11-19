# REST API

The public API of `kiln-server`: what the `kiln` CLI, the web UI, scripts and integrations call. It is REST and JSON over HTTP, as in the CI systems people script against (GitHub, GitLab, Buildkite) and in Rust infrastructure projects (Qdrant, Quickwit, Meilisearch, Restate). Protobuf stays where machines talk to machines: the pipeline IR and event (CEL type-checks against them) and the runner protocol ([runner-protocol.md](runner-protocol.md)). See [ADR-0001](../adr/0001-protobuf-ir.md).

- **Types:** `crates/kiln-api`, shared by the server and the CLI.
- **Handlers:** `crates/kiln-server/src/api.rs`, on axum.
- **Contract:** [`api/openapi.json`](../../api/openapi.json) (OpenAPI 3.1).
  - It is generated from the handlers' `#[utoipa::path]` annotations and the `kiln-api` types (utoipa), served at `/api/v1/openapi.json`, and committed.
  - `just openapi` rewrites it; a test fails when the committed file is out of date.
  - `just breaking` and Kiln's own pipeline check it for breaking changes with `oasdiff`, as `buf breaking` does for protos.

## 1. Conventions

- **Base path and versioning:** everything is under `/api/v1`. A breaking change means `/api/v2`, served alongside v1 for a while; additive changes (new fields, endpoints, enum values) stay in v1, so clients must ignore fields they don't know.
- **Resources are named by people's names, not IDs:** `/orgs/{org}/projects/{project}/runs/{number}`, as Buildkite does. Runs still have UUIDs (`id`), but URLs use the project's run number. Org and project names are `[A-Za-z0-9._-]`, so they appear in paths unescaped.
- **Auth:** `Authorization: Bearer <token>`. For now the only token is the admin token. Per-user and per-org tokens come later, without changing paths. `/healthz`, `/readyz`, `/api/v1/openapi.json` and signed blob URLs need no token.
- **JSON:** snake_case field names; timestamps are RFC 3339 strings in UTC, `null` when unset; statuses are lowercase strings from a fixed set. Request bodies reject unknown fields, so typos fail loudly.
- **Actions** that aren't plain create, read, update or delete are `POST` to a verb under the resource: `POST …/runs/{number}/cancel`.
- **Creating** returns `201 Created`, a `Location` header with the new resource's path, and the resource.

## 2. Errors

Errors are [RFC 9457](https://www.rfc-editor.org/rfc/rfc9457) problem details, `Content-Type: application/problem+json`:

```json
{"type": "about:blank", "title": "Not Found", "status": 404, "detail": "no run app#9"}
```

| Status | When |
|---|---|
| 400 | Malformed request: bad JSON, unknown or missing fields, bad values (SHA, ref, URL scheme, limit, cursor), a pipeline that doesn't compile |
| 401 | No token (with `WWW-Authenticate: Bearer`) |
| 403 | Wrong token |
| 404 | Unknown org, project, run, job or route |
| 422 | A well-formed request the server can't carry out: the repository, commit or pipeline file can't be fetched |
| 500 | A server failure. The detail is generic, and the cause is in the server log |

`type` stays `about:blank` until clients need to tell problems apart beyond the status; then we add problem type URIs.

## 3. Pagination

Lists are paginated from the start, because adding pagination later breaks clients.

- `?limit=` (default 50, at most 500) and `?cursor=`.
- The response is `{"runs": [...], "next_cursor": "…"}`. `next_cursor` is `null` on the last page.
- Cursors are opaque: clients pass them back unchanged. Today a cursor is the last run's ID (UUIDv7, so newest first is the ID order); that can change.

## 4. Endpoints (v1)

| Method and path | Does |
|---|---|
| `GET /server` | `{version, org}`: the server's version and default org |
| `POST /orgs/{org}/runs` | Trigger a manual run: `{repo_url, sha, ref?}` → 201 with the run and its jobs. The project is created on the first trigger for a repository URL |
| `GET /orgs/{org}/runs?project=&limit=&cursor=` | The org's runs, newest first, without jobs |
| `GET /orgs/{org}/projects/{project}/runs?limit=&cursor=` | One project's runs |
| `GET /orgs/{org}/projects/{project}/runs/{number}` | A run with its jobs |
| `POST /orgs/{org}/projects/{project}/runs/{number}/cancel` | Cancel. Idempotent; returns the run |
| `GET /orgs/{org}/projects/{project}/runs/{number}/jobs/{job}/log?offset=` | The job's log from a byte offset |

## 5. Logs

`GET …/jobs/{job}/log?offset=N` returns the log's bytes from `N` as `text/plain`, with ANSI codes kept, plus two headers:
- `kiln-log-next-offset`: the offset to ask for next;
- `kiln-log-complete`: `true` once the job has ended and the response reaches the end of its log.

`kiln logs -f` polls with the returned offset until the log is complete. This is GitLab's job trace model. Phase 6 adds streaming (Server-Sent Events) for live viewers, and HTTP `Range` requests can be added for tools that expect them.

## 6. Not yet

- Per-user and per-org tokens, and permissions.
- Problem type URIs.
- `ETag` and conditional requests.
- Streaming logs and run updates (Server-Sent Events, Phase 6).
- An HTML page rendering the OpenAPI document.
