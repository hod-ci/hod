# Forges

How Kiln hears about pushes and pull requests, and reports back on commits (walking-skeleton.md, phase 5). The code: `crates/kiln-forge` (the adapters, no database), `crates/kiln-server/src/forges.rs` (deliveries and statuses in the server), `crates/kiln-store/src/forges.rs` (their tables). Prior art: Woodpecker's forge interface and Forgejo driver, GitLab's and Buildkite's commit statuses, Buildkite's `if_changed`, Forgejo's `hook.go`, `pull.go` and `commit_status.go`.

## 1. One forge, in the server's config

The milestone-1 server has one Forgejo (or Gitea):

```
KILN_FORGEJO_URL=https://forge.example.com
KILN_FORGEJO_TOKEN=<an API token that can write commit statuses>
KILN_FORGEJO_WEBHOOK_SECRET=<32+ characters>
```

(or a `[forgejo]` table with `url`, `token` and `webhook_secret` in the TOML file). All three or none. Its URL scheme must be in `KILN_GIT_PROTOCOLS`, because the server fetches pipelines from it. At startup the server checks that the forge answers and that the token works, and logs the result. A failure is only a warning.

A repository connects by adding a webhook in Forgejo (on the repository, or on an org for all its repositories):
- URL `<KILN_PUBLIC_URL>/api/v1/orgs/<org>/webhooks/forgejo`;
- content type `application/json`;
- the secret above;
- the push and pull request events.

`dev/forgejo.sh` does this for the dev forge. Projects are created on the first run for a repository URL, as for `kiln trigger`. Creating webhooks from Kiln, per-repository secrets and several forges come with the org config repo.

## 2. The adapter interface

`kiln_forge::Forge`, shaped by Woodpecker's interface, minus logins and repository listing:

| Method | Does |
|---|---|
| `verify(headers, body)` | Checks the signature against the raw body |
| `delivery_id(headers)`, `event_name(headers)` | The forge's ID for the delivery and the event (`push`, `pull_request`) |
| `parse(event, body)` | `Hook::Run(HookRun)`: an event, the clone URL, what to diff, whether to peel a tag. Or `Hook::Ignore(reason)`. It needs only the event name and the body, so a stored delivery can be parsed again |
| `repo_for_url(url)` | `owner/name` when a clone URL is on this forge |
| `set_status(repo, sha, status)` | Posts a commit status. Errors say whether retrying may help |
| `probe()` | The forge's version and the token's user |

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

Every run's `repository.forge` is `forgejo`. Branch pushes and pull request updates both arrive for a branch with a pull request; `on:` decides which of them run, and when both do, the commit gets two runs (section 6). The conversion of every recorded payload is snapshotted in kiln-forge's `recorded` test.

**Commit statuses:** `POST /api/v1/repos/{owner}/{repo}/statuses/{sha}` with `context`, `state`, `description` (up to 140 characters) and `target_url`. Forgejo's states are `pending`, `success`, `error`, `failure`, `warning` and `skipped`; `skipped` exists since Forgejo 16, so on older ones a skipped job shows `success` "skipped". Retrying helps on network errors, 5xx, 429 and 401/403, since an admin can fix the token. It doesn't on 404 and 422.

## 4. Deliveries

A webhook is answered at once. Forgejo waits 5 s (`[webhook] DELIVER_TIMEOUT`) and doesn't retry, while fetching and compiling a pipeline can take longer:
1. verify the signature (401), read the delivery ID and event (400 if missing), and parse the payload (400 if it isn't one Forgejo sends);
2. a run candidate's clone URL must be on the configured forge (400 otherwise), so a webhook can't make the server fetch from anywhere else;
3. store the delivery: `pending` for a run candidate, or `ignored` with the reason. A delivery ID already stored returns the stored delivery with 200 and starts nothing. A new one returns 202, including Forgejo's "Redeliver", which sends a new ID (section 3). Forgejo shows the answer, reason included, under the webhook's recent deliveries.

A background loop, on one server at a time and oldest first, processes pending deliveries through the same path as `kiln trigger` (`trigger::start`):
- fetch the pipeline at the commit, with its changed files (section 5);
- compile, then check `on:`. If it doesn't fire, the delivery is `ignored` with the reason, such as `"docs" matches none of on.push.branches ["main"]`. Triggers are checked before vars are evaluated, since vars may read fields that the events they don't fire for lack;
- plan the run, marking the delivery `done` in the same transaction.

| Outcome | Delivery |
|---|---|
| A run | `done`, with the run |
| `on:` doesn't fire, or no `.kiln/pipeline.yaml` | `ignored`, with the reason |
| The pipeline doesn't compile, or can't be used (over 1 MiB, not UTF-8) | `failed`, and the commit gets a `kiln` status `failure` with the first error |
| A tag that doesn't point to a commit | `failed` |
| Fetching fails, including the pipeline file's contents | retried after 1, 4, 16, 60 and 300 s, then `failed` |

`GET /api/v1/orgs/{org}/webhooks/deliveries` and `kiln deliveries` list them. Ended deliveries are deleted after 30 days.

## 5. Changed files

Forgejo's push payloads list files per commit, but at most 15 commits, and its pull request payloads list no files at all. The server works them out with git instead, the same way for every forge. With the commit it fetches the diff base (blobless, depth 1) and compares the two trees, so no file contents are downloaded:

| Event | Compared with |
|---|---|
| push | the commit before the push |
| push of a new branch | the default branch's head (the forge's default branch, from the payload) |
| pull request | the merge base Forgejo reports (the base branch's head if it doesn't) |
| tag, manual | nothing: no changed files |

When there is nothing to compare with, every file in the commit counts as changed: a new default branch, or a base that can't be fetched, as after a force push. For "run if these files changed", running too much is the safe mistake. Renames count as a deletion and an addition.

## 6. Commit statuses

Runs of repositories on the configured forge (from webhooks, and from `kiln trigger` when the URL is on the forge) get one status per job, context `kiln/<job> (<trigger>)` with the run's trigger (`push`, `tag`, `pull_request` or `manual`), like GitHub Actions' `CI / test (push)`. Branch protection can then require specific jobs, such as `kiln/test (pull_request)`.

The trigger keeps runs of the same commit apart. A push to a branch with an open pull request starts a push run and a pull request run, and a release pushes a branch and a tag. With one context per job, whichever run posted last would hide the other's result. Runs with the same trigger on one commit share contexts: a rerun replaces the statuses of the run it reruns, and the newest post wins.

| Job | State | Description |
|---|---|---|
| pending | pending | `waiting for build, lint` |
| queued, assigned, running | pending | `queued`, `starting`, `running` (once the runner has started it), with `(attempt 2)` on retries |
| canceling | pending | `cancelling` |
| success | success | `succeeded in 3m12s` |
| failure, timed out | failure | the reason, such as `step 1 (make) failed with exit code 2` |
| error | error | the reason, such as a setup or runner problem |
| cancelled | failure | `cancelled` |
| skipped | skipped | the reason |

The link goes to the job's REST resource (`/api/v1/orgs/…/jobs/<job>`) until there is a web UI. A rerun moves its jobs back to pending, and their statuses follow.

**The outbox.** `scheduler::advance` runs in every transaction that changes a job. For a forge run it upserts each job's desired state into `commit_statuses`, bumping `version` only when the state, description or link changed, and notifies the sender. The sender:
- first probes the forge (its version and the token's user), retrying while it can't be reached, since the adapter's choices depend on the version;
- claims rows with `version > sent_version` for 30 s, so several servers can send without posting the same row twice. A new version doesn't end the claim: the row is claimed again only once the post in flight has ended;
- posts the newest version and records it as `sent_version`. Bursts of changes collapse into one post, and an old state can never overwrite a newer one;
- backs off 1 s, doubling to 5 min, while the forge fails;
- gives up after 24 h, or at once when retrying can't help, logging why.

Statuses never hold up runs.

## 7. Security

- The webhook endpoint takes no admin token. Anything unsigned or wrongly signed is refused before parsing.
- Only repositories under the forge's URL are fetched for webhooks.
- Repositories may be private. The server reads them with its forge token, and runners clone through the server's git proxy with their job token, so the forge token never reaches a runner ([ADR-0014](../adr/0014-git-through-the-server.md)). The token needs read access to every repository Kiln builds, and write access where pipelines push.
- Pushes a Kiln job made through the git proxy start no runs: the proxy records each ref and commit it forwards, and a push event for exactly that is ignored ("pushed by Kiln job …"), so a pipeline that pushes doesn't start itself again. Other pushes by the same forge user still run, so a dev setup where the admin's token is also Kiln's works.
- Fork pull requests don't run (section 3).
- Secrets and the forge token never appear in logs, and `ForgejoConfig`'s `Debug` leaves them out.

## 8. Not yet

- GitHub (a GitHub App: installation tokens, check runs), GitLab and Bitbucket adapters.
- Webhooks created by Kiln, per-project secrets, several forges per org (org config repo).
- Approving fork pull requests, and an untrusted runner pool for them.
- Commit statuses for runs started by `kiln run`, and links to a web UI.
- Superseding: a new push to a branch doesn't cancel the branch's older runs yet (scheduling.md, concurrency groups).
- Deliveries are processed one at a time; a slow fetch delays the next.
