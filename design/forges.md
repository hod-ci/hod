# Forges

How Hod hears about pushes and pull requests, and reports back on commits (walking-skeleton.md, phases 5 and 9). The code: `crates/hod-forge` (the adapters, no database), `crates/hod-server/src/forges.rs` (deliveries and statuses in the server), `crates/hod-store/src/forges.rs` (their tables). Prior art: Woodpecker's forge interface and Forgejo driver, Buildkite's, CircleCI's and Zuul's GitHub Apps, Probot's manifest flow, GitLab's and Buildkite's commit statuses, Buildkite's `if_changed`, Forgejo's `hook.go`, `pull.go` and `commit_status.go`.

## 1. Forges, in the server's config

A server has at most one Forgejo (or Gitea), one GitLab (section 9) and one GitHub App (section 8), and may have all three. A webhook's URL says which forge sent it, and a repository's URL picks the forge that fetches, clones and reports for it. The Forgejo:

```
HOD_FORGEJO_URL=https://forge.example.com
HOD_FORGEJO_TOKEN=<an API token that can write commit statuses>
HOD_FORGEJO_WEBHOOK_SECRET=<32+ characters>
```

(or a `[forgejo]` table with `url`, `token` and `webhook_secret` in the TOML file). All three or none. Its URL scheme must be in `HOD_GIT_PROTOCOLS`, because the server fetches pipelines from it. At startup the server checks that the forge answers and that the token works, and logs the result. A failure is only a warning.

A repository connects by adding a webhook in Forgejo (on the repository, or on an org for all its repositories):
- URL `<HOD_PUBLIC_URL>/api/v1/orgs/<org>/webhooks/forgejo`;
- content type `application/json`;
- the secret above;
- the push and pull request events.

`dev/forgejo.sh` does this for the dev forge. Projects are created by `hod project add <repo-url>` (`POST /orgs/{org}/projects`, org owners), which prints this webhook, or else by the first run for a repository, as for `hod run trigger`. Either way they are the forge's repository by its ID: they follow it through renames ([ADR-0023](adr/0023-repository-identity.md)). Creating webhooks from Hod, per-repository secrets and several forges come with the org config repo.

**Later: forge connections per org** (KIL-44, [ADR-0011](adr/0011-multi-org.md#self-hosted-and-saas)). A connection is a forge's URL, Hod's credential on it and its webhook secret. Today they come only from the server's config, one per forge kind, shared by every org. Connections will be declared per org in the org config repo, with their secrets in the secrets store (milestone 3). The server keeps the applied copy in Postgres and looks connections up by connection, not by kind, and a webhook URL names its connection. The server's config keeps working: it creates one connection in the default org at startup, as Grafana provisions data sources from files. A new forge kind then needs only its adapter.

## 2. The adapter interface

`hod_forge::Forge`, shaped by Woodpecker's interface, minus logins:

| Method | Does |
|---|---|
| `verify(headers, body)` | Checks the signature against the raw body |
| `delivery_id(headers)`, `event_name(headers)` | The forge's ID for the delivery and the event (`push`, `pull_request`) |
| `parse(event, body)` | `Hook::Run(HookRun)`: an event, the repository (`ForgeRepo`: its ID, `owner/name`, clone URL and default branch), what to diff, whether to peel a tag. `Hook::Rerun`: a run, or a commit's runs, of a repository to rerun (GitHub's "Re-run"). Or `Hook::Ignore(reason)`. It needs only the event name and the body, so a stored delivery can be parsed again |
| `repo_for_url(url)` | `owner/name` when a URL of a repository is on this forge: https, ssh or scp-like, in any case, with or without `.git` |
| `repository(name, id)` | The repository as the forge has it now, by ID when known, else by name ([ADR-0023](adr/0023-repository-identity.md)). GitHub's is unauthenticated where the App isn't installed, and kept 10 minutes |
| `set_status(repo, sha, status, prev)` | Posts a job's result: a commit status, or a check run, created or updated (`prev` is the ID returned by the attempt's previous post). Returns the forge's ID for it, if any. Errors say whether retrying may help |
| `git_auth(repo)` | The credential for git over HTTP to a repository: a fixed token, or an installation token minted on demand |
| `probe()` | The forge's version and the token's user |
| `install_url()` | Where people give Hod access to more repositories: the GitHub App's install page (`{github}/apps/{slug}/installations/new`, the slug kept from the probe's `GET /app`); `None` elsewhere |
| `setup()` | How a repository is connected, for the UI's "Add repository" ([connect-repository.md](connect-repository.md), section 4): the App's slug and install page, or the webhook's events and how it is checked (GitLab: `signing_token`, `secret_token`) |
| `app_repositories(fresh)` | The repositories the forge's App can see, for "Add repository": GitHub's (section 8), with the installations that couldn't be listed; none elsewhere |
| `forget(repos, account)` | Forgets what it remembers about reaching those repositories, and every repository of `account`, through its App, after the forge said the App lost them: GitHub's installation and repository caches; nothing elsewhere |

## 3. Forgejo

- **Signature:** `X-Forgejo-Signature` (or `X-Gitea-Signature`) is the lowercase hex HMAC-SHA256 of the raw body, keyed by the secret. It is compared in constant time. A missing or empty signature is refused, and a webhook without a secret can't be accepted.
- **Replays:** there is no timestamp to check. Deliveries are deduplicated by `X-Forgejo-Delivery`. Forgejo's "Redeliver" button sends the payload again under a new delivery ID (`ReplayHookTask` copies the task, and `CreateHookTask` gives the copy a fresh UUID), so it starts a new run: it is a way to run a commit again.

| Payload | Becomes |
|---|---|
| `push` to `refs/heads/<branch>` | `push`: `branch`, `before_sha` (empty for a new branch), `commit_messages` (oldest first; Forgejo sends at most `[webhook] PAYLOAD_COMMIT_LIMIT`, 15), `actor` = the pusher |
| `push` to `refs/tags/<tag>` | `tag`. Forgejo sends a tag's object ID, so the server peels an annotated tag to its commit |
| `push` whose `after` is all zeros | Ignored: a deletion. Forgejo actually sends a separate `delete` event, which the webhook isn't for |
| `pull_request` `opened`, `synchronized`, `reopened` | `pull_request`: `ref` = `refs/pull/<n>/head`, `sha` = the head commit, `pull_request` with `base_branch`, `head_branch`, `draft`, `labels` |
| other `pull_request` actions (closed, edited, labels, reviews) | Ignored: the code didn't change |
| a pull request from a fork (`head.repo_id` ≠ `base.repo_id`) | Ignored until pull requests can be approved: its pipeline is untrusted code, and `docker: true` jobs run privileged containers (pipeline-format.md, open question 3) |
| any other event | Ignored, with its name |

Every run's `repository.forge` is `forgejo`. Branch pushes and pull request updates both arrive for a branch with a pull request; `on:` decides which of them run, and when both do, the commit gets two runs (section 6). The conversion of every recorded payload is snapshotted in hod-forge's `recorded` test.

**Commit statuses:** `POST /api/v1/repos/{owner}/{repo}/statuses/{sha}` with `context`, `state`, `description` (up to 140 characters) and `target_url`. Forgejo's states are `pending`, `success`, `error`, `failure`, `warning` and `skipped`; `skipped` exists since Forgejo 16, so on older ones a skipped job shows `success` "skipped". Retrying helps on network errors, 5xx, 429 and 401/403, since an admin can fix the token. It doesn't on 404 and 422.

## 4. Deliveries

A webhook is answered at once. Forgejo waits 5 s (`[webhook] DELIVER_TIMEOUT`) and doesn't retry, while fetching and compiling a pipeline can take longer:
1. verify the signature (401), read the delivery ID and event (400 if missing), and parse the payload (400 if it isn't one Forgejo sends);
2. a run candidate's clone URL must be on the configured forge (400 otherwise), so a webhook can't make the server fetch from anywhere else;
3. store the delivery: `pending` for a run candidate, or `ignored` with the reason. A delivery ID already stored returns the stored delivery with 200 and starts nothing. A new one returns 202, including Forgejo's "Redeliver", which sends a new ID (section 3). Forgejo shows the answer, reason included, under the webhook's recent deliveries.

A background loop processes pending deliveries, each org's one at a time and oldest first (server-state.md §4, Deliveries), through the same path as `hod run trigger` (`trigger::start`):
- fetch the pipeline at the commit, with its changed files (section 5);
- compile, then check `on:`. If it doesn't fire, the delivery is `ignored` with the reason, such as `"docs" matches none of on.push.branches ["main"]`. Triggers are checked before vars are evaluated, since vars may read fields that the events they don't fire for lack;
- plan the run, marking the delivery `done` in the same transaction.

| Outcome | Delivery |
|---|---|
| A run | `done`, with the run |
| `on:` doesn't fire, or no `.hod/pipeline.yaml` | `ignored`, with the reason |
| The pipeline doesn't compile, or can't be used (over 1 MiB, not UTF-8) | `failed`, and the commit gets a `hod (<trigger>)` status `failure` with the first error: the context a run would have, so a required check fails instead of waiting |
| A tag that doesn't point to a commit | `failed` |
| Fetching fails, including the pipeline file's contents | retried after 1, 4, 16, 60 and 300 s, then `failed`; the org's newer deliveries wait for it meanwhile |

`GET /api/v1/orgs/{org}/webhooks/deliveries` and `hod webhook deliveries` list them. Ended deliveries are deleted after 30 days.

## 5. Changed files

Forgejo's push payloads list files per commit, but at most 15 commits, and its pull request payloads list no files at all. The server works them out with git instead, the same way for every forge. With the commit it fetches the diff base (blobless, depth 1) and compares the two trees, so no file contents are downloaded:

| Event | Compared with |
|---|---|
| push | the commit before the push |
| push of a new branch | the default branch's head (the forge's default branch, from the payload) |
| pull request | the merge base Forgejo reports (the base branch's head if it doesn't) |
| tag, manual | nothing: no changed files |

When there is nothing to compare with, every file in the commit counts as changed: a new default branch, or a base that can't be fetched, as after a force push. For "run if these files changed", running too much is the safe mistake. A file moved with its content unchanged counts once, under its new path: renames are matched by object ID only, so no file contents are fetched. A file moved and edited counts under both paths, so a filter on either still runs. `hod plan --event pull_request` lists changed files with the same diff (`hod_git::changed_files`), from the merge base with `--base`.

## 6. Commit statuses

Runs of repositories on the configured forge (from webhooks, and from `hod run trigger` when the URL is on the forge) get one status per job, context `hod/<job> (<trigger>)` with the run's trigger (`push`, `tag`, `pull_request` or `manual`), like GitHub Actions' `CI / test (push)`. Branch protection can then require specific jobs, such as `hod/test (pull_request)`. A matrix instance's context has its name: `hod/test (linux, 1.22) (push)`.

Each run also gets a status of its own, `hod (<trigger>)`: pending ("queued", "waiting for concurrency group ci-main", "3 of 8 jobs ended") until the run ends, then `success` ("succeeded in 4m12s"), `failure` ("failed: test (linux, 1.22), lint") or `cancelled` (also when a newer run superseded it), linking to the run. Requiring `hod (pull_request)` covers every job, however the pipeline changes: no gate job like GitHub's `alls-green`, which every project in the CI-migration research adds.

The trigger keeps runs of the same commit apart. A push to a branch with an open pull request starts a push run and a pull request run, and a release pushes a branch and a tag. With one context per job, whichever run posted last would hide the other's result. Runs with the same trigger on one commit share contexts: a rerun replaces the statuses of the run it reruns, and the newest post wins.

| Job | State | Description |
|---|---|---|
| pending | pending | `waiting for build, lint` |
| queued, assigned, running | pending | `queued`, `starting`, `running` (once the runner has started it), with `(attempt 2)` on retries |
| canceling | pending | `cancelling` |
| success | success | `succeeded in 3m12s` |
| failure, timed out | failure | the reason, such as `step 1 (make) failed with exit code 2` or `the job ran out of time (30m)` |
| failure its `allow_failure:` allows | success | `failed, allowed: ` and the reason |
| error | error | the reason, such as a setup or runner problem |
| cancelled | failure | `cancelled` |
| skipped | skipped | the reason |

The link goes to the job's REST resource (`/api/v1/orgs/…/jobs/<job>`) until there is a web UI. A rerun moves its jobs back to pending, and their statuses follow.

**The outbox.** `advance::advance` runs in every transaction that changes a job. For a forge run it upserts each job's desired state into `commit_statuses`, bumping `version` only when the state, description or link changed, and notifies the sender. The sender:
- first probes the forge (its version and the token's user), retrying while it can't be reached, since the adapter's choices depend on the version;
- claims one row with `version > sent_version` at a time, for 2 min, so several servers can send without posting the same row twice. A post must end within 90 s (a GitHub post can take several requests), or it is retried as a failed one, so it never outlives its claim; a result is saved only under the claim it was posted with. A new version doesn't end the claim: the row is claimed again only once the post in flight has ended;
- posts the newest version and records it as `sent_version`. Bursts of changes collapse into one post, and an old state can never overwrite a newer one;
- backs off 1 s, doubling to 5 min, while the forge fails;
- gives up after 24 h, or at once when retrying can't help, logging why.

Statuses never hold up runs.

## 7. Security

- The webhook endpoint takes no admin token. Anything unsigned or wrongly signed is refused before parsing.
- Only repositories under the forge's URL are fetched for webhooks.
- Repositories may be private. The server reads them with its forge token, and runners clone through the server's git proxy with their job token, so the forge token never reaches a runner ([ADR-0014](adr/0014-git-through-the-server.md)). The token needs read access to every repository Hod builds, and write access where pipelines push.
- Pushes a Hod job made through the git proxy start no runs: the proxy records each ref and commit it forwards, and a push event for exactly that is ignored ("pushed by Hod job …"), so a pipeline that pushes doesn't start itself again. Other pushes by the same forge user still run, so a dev setup where the admin's token is also Hod's works.
- Fork pull requests don't run (sections 3 and 8).
- Secrets and the forge token never appear in logs, and `ForgejoConfig`'s `Debug` leaves them out.

## 8. GitHub

Hod talks to GitHub as a GitHub App ([ADR-0015](adr/0015-github-app.md)).

**Setup.** `hod github setup --server <HOD_PUBLIC_URL> [--org <hod org>] [--github-org <github org>]` runs GitHub's manifest flow from the admin's machine:
1. It listens on `127.0.0.1` and opens the browser on a page that posts the manifest to `github.com/settings/apps/new` (or the org's `organizations/<org>/settings/apps/new`) with a random `state`.
2. The manifest asks for `contents: write` (clones, and `push:` grants), `checks: write`, `pull_requests: read`, `metadata: read` and `members: read` (org memberships and teams at sign-in, [auth.md](auth.md) section 5), the sign-in callback `<HOD_PUBLIC_URL>/login/github/callback`, and the events `push`, `pull_request`, `check_run` and `check_suite`. The webhook goes to `<HOD_PUBLIC_URL>/api/v1/orgs/<org>/webhooks/github`, or to `--webhook-url` (a relay, in development). The App is private.
3. The manifest's setup URL is `<HOD_PUBLIC_URL>/<org>?add=github`, with `setup_on_update`: after installing the App, and after adding repositories to an installation or removing them, GitHub sends the person to the org page's "Add repository" ([connect-repository.md](connect-repository.md), section 5). GitHub appends `installation_id` and `setup_action`, which Hod doesn't use. An App registered by an older `hod github setup` gets both by hand in its settings on GitHub, under "Post installation" (the docs' GitHub page says how).
4. The person confirms on GitHub, which redirects back to the CLI with a code. The CLI checks `state`, exchanges the code (`POST /app-manifests/{code}/conversions`, within an hour), writes `github-app.pem` and `github-app.env` readable only by the admin, and prints the server config and the link that installs the App on repositories.

The server's config:

```
HOD_GITHUB_APP_ID=<the App's ID>
HOD_GITHUB_CLIENT_ID=<the App's client ID>
HOD_GITHUB_PRIVATE_KEY_FILE=<path to the PEM>   # or HOD_GITHUB_PRIVATE_KEY, the PEM itself
HOD_GITHUB_WEBHOOK_SECRET=<20+ characters; the one GitHub generated>
HOD_GITHUB_URL=https://github.com              # optional; GitHub Enterprise Server is untested
```

(or a `[github]` table with `app_id`, `client_id`, `private_key_file` or `private_key`, `webhook_secret` and `url`). All of them or none, except `url`.

**Tokens.** The server signs a JWT (RS256, `iss` the client ID, issued 60 s in the past, valid 9 minutes) with the App's key, finds a repository's installation (`GET /repos/{owner}/{repo}/installation`, remembered for an hour) and exchanges the JWT for an installation token (`POST /app/installations/{id}/access_tokens`). Tokens are kept in memory per installation and reused until five minutes before they expire. Git uses them as `x-access-token` over HTTPS, for pipeline fetches and the git proxy; no GitHub credential reaches a runner ([ADR-0014](adr/0014-git-through-the-server.md)). At startup the server checks the App (`GET /app`) and logs its name.

**Listing repositories.** `GET /orgs/{org}/forges/github/repositories` lists every repository of every installation: `GET /app/installations` with the JWT, then `GET /installation/repositories` with each installation's token, both 100 a page. Suspended installations are left out, since GitHub refuses their tokens; an installation whose token is refused as gone is skipped. An installation that fails otherwise is named in the answer's `failed`, with GitHub's reason, and the others are listed; only when none can be is the answer a 502. Each repository's installation is remembered as `GET /repos/{owner}/{repo}/installation` would have found it. The list is kept for a minute, one listing at a time, and `refresh=true` lists again. Every installation token allows 5,000 requests an hour, so a list costs little: one request per installation and per 100 repositories.

**Webhooks.** `X-Hub-Signature-256` is the hex HMAC-SHA256 of the raw body, compared in constant time; `X-GitHub-Delivery` and `X-GitHub-Event` give the delivery and the event. GitHub waits 10 s and never retries by itself. Its "Redeliver" keeps the delivery ID: a repeat of a delivery that `failed` is processed again (after a config fix, say), and any other repeat starts nothing.

| Payload | Becomes |
|---|---|
| `push` to a branch or tag | as on Forgejo (section 3); `actor` = the pusher |
| `push` with `deleted` | Ignored |
| `pull_request` `opened`, `synchronize`, `reopened` | `pull_request`, compared with `base.sha` (section 5) |
| a pull request from a fork, or whose head repository is gone | Ignored, as on Forgejo |
| `check_run` `rerequested` | A rerun of that job and the jobs that need it, in the run the check run belongs to |
| `check_suite` `rerequested` | A rerun of the failed jobs of every ended run of that commit |
| `check_run` and `check_suite`, any other action (`created`, `completed`, `requested`, …) | Not stored: answered `204`. Hod's own check runs cause these, about seven per push, and would bury the deliveries that matter |
| `installation` `created`, `installation_repositories` `added` | Repositories picked one by one (`repository_selection: selected`) become private projects, each looked up by its ID first; with all repositories, nothing is created. Either way, projects of the named repositories that were Not connected are connected again ([connect-repository.md](connect-repository.md), section 7) |
| `installation_repositories` `removed` | Their projects become Not connected. With no repositories named (all repositories became a selection), nothing changes |
| `installation` `deleted`, `suspend` | Every project of a repository of the installation's account becomes Not connected |
| `installation` `unsuspend` | The projects the suspension made Not connected are connected again |
| `ping`, `installation` `new_permissions_accepted`, anything else | Ignored, with the reason |

An installation event that created projects or changed whether they are connected is `done`, without a run, and its reason says what changed (`created: site; not connected (…): infra`); one that changed nothing is `ignored`. A repository it can't look up is retried as a fetch is (section 4), then the delivery fails, and "Redeliver" processes it again. Any other event from a repository, and a run whose fetch used the App's token, connect its project again. A delivery that reran something is `done`, with the (first) run it reran; one that found nothing to rerun, such as a run that hasn't ended or a check run that isn't Hod's, is `ignored` with the reason. A pull request's payload doesn't carry the merge base, so `base.sha` stands in: when the base branch has moved on, files changed there count as changed too, which runs more, the safe mistake.

**Later: one webhook URL for every org** (KIL-45). A GitHub App has one webhook URL, so with the org in the path one App serves one Hod org. A shared App gets an org-free route, `/api/v1/webhooks/github`, that finds the org from the payload's `installation.id`, through an installations table filled at install time (a signed `state` on the setup URL) and kept current by `installation` events. The per-org route stays.

**Check runs.** Each job of a run on GitHub gets a check run per attempt, named `<job> (<trigger>)` (section 6's context without `hod/`, since GitHub shows the App's name), and the run's own status (`hod (<trigger>)`, also used when the pipeline doesn't compile) one named `pipeline (<trigger>)`, per run attempt. The outbox (section 6) posts them: the first post of an attempt creates the check run (`POST /repos/{owner}/{repo}/check-runs`, with `external_id` `<run>/<job>`) and stores its ID; later ones update it (`PATCH …/check-runs/{id}`). A rerun creates new check runs, so GitHub shows every attempt.

| Job | `status` | `conclusion` |
|---|---|---|
| pending, queued, assigned | `queued` | |
| running, canceling | `in_progress` | |
| success | `completed` | `success` |
| failure | `completed` | `failure` |
| error | `completed` | `failure` |
| timed out | `completed` | `timed_out` |
| cancelled | `completed` | `cancelled` |
| skipped | `completed` | `skipped` |

The output's title is section 6's description, and its summary adds the link. `details_url` is the job's link when the server's public URL is `https`. `started_at` and `completed_at` are the job's.

## 9. GitLab

gitlab.com or a self-managed GitLab (checked against GitLab 19.6; research/testing.md has the facts from GitLab's docs):

```
HOD_GITLAB_URL=https://gitlab.example.com
HOD_GITLAB_TOKEN=<a personal, project or group access token: scopes api and read_repository>
HOD_GITLAB_SIGNING_TOKEN=whsec_<base64 of 32 random bytes>   # GitLab 19.0 and later
HOD_GITLAB_WEBHOOK_SECRET=<32+ characters>                   # the secret token; either or both
```

(or a `[gitlab]` table with `url`, `token`, `signing_token` and `webhook_secret`). The URL and token, and at least one of the two webhook settings; the server warns at startup when only the secret token is set. A project (or group) connects with a webhook to `<HOD_PUBLIC_URL>/api/v1/orgs/<org>/webhooks/gitlab` for push, tag push and merge request events, with the same signing token or secret token.

- **Signature:** GitLab 19 signs deliveries per the [Standard Webhooks](https://www.standardwebhooks.com/) spec: `webhook-signature` holds `v1,` and the base64 HMAC-SHA256 of `{webhook-id}.{webhook-timestamp}.{raw body}`, keyed by the signing token's decoded bytes. Hod checks it in constant time and refuses a `webhook-timestamp` more than 5 minutes off, so a captured delivery can't be replayed later: the first forge where it can tell. The older secret token comes back in plain text in `X-Gitlab-Token`, compared in constant time. With both set, both must match.
- **Deliveries:** the ID is `webhook-id` (the same as `Idempotency-Key`). It stays the same across GitLab's retries and its "Resend Request" button, so a resend is a repeat and starts nothing; unlike Forgejo's "Redeliver" (section 3). Hod answers at once; GitLab.com waits 10 s. Four failures in a row disable a hook for a while, 40 for good, so a server that is down for long loses its hooks until someone tests them again in GitLab.
- **Events:** `X-Gitlab-Event` is stored as `push`, `tag_push` or `merge_request`.

| Payload | Becomes |
|---|---|
| Push Hook | `push`: `branch`, `before_sha` (empty for a new branch), `commit_messages` (oldest first; GitLab sends the newest 20), `actor` = `user_username`. A push touching more than `push_event_hooks_limit` refs (3) sends no webhook at all |
| Push Hook whose `after` is all zeros | Ignored: a deleted branch |
| Tag Push Hook | `tag`. `after` is the tag object for an annotated tag (`checkout_sha` is the commit), so the server peels it, as for Forgejo |
| Merge Request Hook, `open`, `reopen`, or `update` with `oldrev` (new commits) | `pull_request`: `ref` = `refs/merge-requests/<iid>/head`, `sha` = `last_commit.id`, `pull_request` with the iid as `number`, `base_branch`, `head_branch`, `draft`, `labels`. Changed files are compared with the target branch's tip: GitLab sends no base commit |
| other merge request actions, and updates without new commits | Ignored. GitLab sends updates without code on its own as well, such as when it rechecks a merge request |
| a merge request from a fork (`source_project_id` ≠ `target_project_id`) | Ignored, as on Forgejo |

Every run's `repository.forge` is `gitlab`, and `full_name` is the project's path, which may have subgroups (`group/sub/app`: the owner is `group/sub`).

**Commit statuses:** `POST /api/v4/projects/<URL-encoded path>/statuses/<sha>` with `name` (the context), `state`, `description` (255 characters at most) and `target_url`. GitLab's states are `pending`, `running` (a started job), `success`, `failed` (also errors and timeouts), `canceled` and `skipped`. Posting a status in the state it already has is refused with 400 "Cannot transition status", which Hod treats as done. Retrying helps on network errors, 5xx, 409 (another update of the commit is in progress), 429 and 401/403; it doesn't on 400, 404 and 422. Git over HTTP authenticates with the token as the password of any user name. The hod crate's `gitlab` tests run all of this against a real GitLab; their payloads are recorded in `crates/hod-forge/tests/fixtures/gitlab/` (`just record-gitlab-fixtures`).

## 10. Not yet

- The empty project's checklist and the docs page "Connect a repository": [connect-repository.md](connect-repository.md), stage S4 (decided 2026-12-08; the "Add repository" dialog and projects from GitHub's `installation` events, S1 to S3, are built).
- A Bitbucket adapter.
- Webhooks created by Hod, per-repository webhook secrets, several forges of one kind per org (org config repo; KIL-44, section 1).
- One GitHub webhook URL for every org (KIL-45, section 8).
- Annotations on check runs from failing steps, and `requested_action` buttons.
- The real merge base of a GitHub pull request.
- Approving fork pull requests. They would run on unprotected runners, as same-repository pull requests do (ADR-0003); perhaps on a pool of their own, ephemeral runners only.
- Commit statuses for runs started by `hod local run`, and links to a web UI.
- Deliveries are processed one at a time within an org (up to 4 orgs at once, section 4); a slow fetch delays that org's next, and a failing one holds them back for up to about 6.5 minutes (its retries).
