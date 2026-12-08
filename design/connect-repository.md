# Connect a Repository

Going from "I want Hod to build this repository" to a first deploy without guesswork: an "Add repository" entry point in the UI and the CLI, projects that exist before their first run, and a project page that says what is left to do. Decided 2026-12-08 (KIL-272, with KIL-273, KIL-274 and KIL-275). **S1 built** 2026-12-08 (36910b1..a7b59f7 and the review fixes after them); **S2 built** 2026-12-09 (930a8cc..df679bf and the review fixes after them); **S3 built** 2026-12-09 (7565c8a..d9a13bb and the review fixes after them); **S4 built** 2026-12-09 (71244ea and the docs and review fixes after it). All four stages are built; section 10 says how they were split.

---

## Summary

1. **Projects can be created before their first run,** with `POST /orgs/{org}/projects` and `hod project add <repo-url>`. Every path that creates a project goes through `Store::ensure_project`, so a project made by hand, by a webhook or by a first run is the same project ([ADR-0023](adr/0023-repository-identity.md)).
2. **"Add repository" lists what the GitHub App can see.** Each repository that isn't a project yet gets an Add button. If one is missing, a link to GitHub lets you add it to the App.
3. **Webhooks create projects only for repositories that were picked one by one.** Ticking a repository on GitHub (`repository_selection: selected`) creates its project. Installing on "All repositories" creates none: the picker covers that.
4. **A repository removed from the App leaves a "Not connected" project,** with its history, secrets and schedules kept. Adding the repository back reconnects it.
5. **One CLI command for every forge:** `hod project add <repo-url>`. On GitHub it opens the App's install page when the App can't see the repository. On GitLab and Forgejo it prints the webhook to add.
6. **New projects are private.** The picker has a "Public" checkbox, and the CLI has `--public`.
7. **A project with no runs shows a checklist:** a pipeline file to start from, how to store secrets, a warning when no runner takes pull request jobs, and a live "Waiting for the first run".
8. **A job that fails for a missing secret says how to set it.**

---

## 1. Why

On 2026-12-07, connecting hod-ci/website to app.hod.sh took guesswork:

1. **The App's install link is printed once,** by `hod github setup`. Neither the UI nor the docs show it again. You have to find the App's installation in GitHub's org settings.
2. **Hod doesn't notice when a repository is added to the App.** The project appears only with its first run.
3. **Secrets can't be stored before the first run,** because the secrets API needs an existing project (`auth/caller.rs`, `Caller::project` answers 404). So the first push of a pipeline with a deploy job fails with reason `secret`.

## 2. Prior art

| Service | Connecting the forge | Turning a repository into a project |
|---|---|---|
| Vercel, Netlify | A GitHub App, installed once per account | An "Import" list of the repositories the App can see, one click each. A missing repository gets an "Adjust GitHub App permissions" link. Vercel's support page for "repository not found" is almost all about this gap |
| CircleCI (GitHub App) | The first "Create project" asks you to install the App | You pick a repository; more are added from the same page |
| Woodpecker | OAuth; Woodpecker creates a webhook per repository | "New repository" lists the forge's repositories, activated with a click |
| Buildkite | Settings → Repository Providers, where you pick repositories on GitHub | "New pipeline" with the repository's URL; a webhook is created on request |

None of them create a project when the App is installed. Choosing repositories on GitHub only gives the App access; a project is an explicit step in the CI's own UI. With "All repositories", creating a project for each would give a 200-repository GitHub org 200 projects, archived repositories and forks included.

## 3. Creating a project

`POST /orgs/{org}/projects` with `{ "repo_url": "...", "public": false }`:

- **Org admins only,** through a new `Action::ProjectAdd` (org `owner`). Recorded in the audit log under the action's name, `ProjectAdd`, as every audit row is.
  - *Built differently (S1):* `ProjectCreate` was taken: it is the org `member`'s right to create a project by a first trigger, which stays. Audit rows are named after their action, so `project.create` became `ProjectAdd`.
- **The repository is looked up as a run's is:** `trigger::resolve` asks the forge (`Forge::repository`), and `Store::ensure_project` finds or creates the project. A repository on no forge is found by its URL key, as today.
- **Running it twice is safe.** An existing project is returned with `created: false`, and its `public` setting is left as it is (the CLI warns when `--public` was asked for). A new project is created public or private in one transaction.
- **A GitHub repository the App can't see** is refused with `422`, and the error carries the App's install link (section 5): `code` `not_installed` and `install_url` on the problem details.
  - "Can't see" is what a run's lookup can't find: a private repository the App isn't installed on, or none at all. A public repository the App isn't installed on is found without credentials (ADR-0023) and added; since its pushes send Hod nothing until the App is installed there, the answer carries `install_url` too, and `hod project add` prints it as the next step.
- **The answer names the webhook** for a repository on Forgejo or GitLab (`webhook_url`, at the server's `HOD_PUBLIC_URL`), so the CLI prints the URL the forge must reach, not the one the CLI used.
- **Its default branch** comes from the forge, or else from the repository's `HEAD`, which a repository on no forge must answer (`422` otherwise).
- The OpenAPI description of projects ("created on the first run for its repository URL") changes to say both.

The CLI gets a `project` noun, next to `schedule` and `secret` in `crates/hod/src/main.rs`:

```
hod project add <repo-url> [--public]
hod project list
```

`hod project add` prints the project's URL and what is left to do:

```
$ hod project add https://github.com/hod-ci/website
Created project website: https://app.hod.sh/hod-ci/website
Next: store its secrets (hod secret set NAME --project website), then push .hod/pipeline.yaml.

$ hod project add https://github.com/hod-ci/other
The Hod GitHub App can't see hod-ci/other. Add it to the App's repositories:
  https://github.com/apps/hod-ci/installations/new
Then run this command again.

$ hod project add https://forge.example.com/acme/app
Created project app: https://hod.example.com/acme/app
Next: add a webhook to acme/app on Forgejo:
  URL     https://hod.example.com/api/v1/orgs/acme/webhooks/forgejo
  Events  push, pull request
  Secret  HOD_FORGEJO_WEBHOOK_SECRET from the server's config
```

On GitHub it opens the link in the browser too, with the `open_browser` that `hod github setup` uses, when it runs in a terminal. On GitLab the webhook's events are push, tag push and merge request, and its secret is `HOD_GITLAB_SIGNING_TOKEN` or `HOD_GITLAB_WEBHOOK_SECRET`. For a repository on no forge it says to start a run with `hod run trigger --repo`.

## 4. Forges, for the UI

`GET /orgs/{org}/forges` says which forges the server has, so the UI can offer the right next step. Org admins only.

| Forge | Fields |
|---|---|
| GitHub | `app_slug`, `install_url` (`{github}/apps/{slug}/installations/new`), `webhook_url` |
| GitLab | `url`, `webhook_url`, `events`, `auth` (`signing_token`, `secret_token` or both) |
| Forgejo | `url`, `webhook_url`, `events` |

The server already learns the App's slug from `GET /app` at startup (`hod-forge/src/github.rs`). `ServerInfo` stays as it is.

## 5. "Add repository" in the UI

**Where:**
- a button in the org page's header (`OrgHeader`), for org admins;
- in the org page's "No projects yet" empty state;
- as a ⌘K action (`ui/src/palette/Palette.tsx`).

It opens a dialog on the org page, at `/{org}?add`. It is a query parameter, not a route like `/{org}/new`, because an org's routes share their level with project names.

**GitHub.** `GET /orgs/{org}/forges/github/repositories` lists the repositories of every installation of the App:
- `GET /app/installations` with the App's JWT, then `GET /installation/repositories` (100 a page) with each installation's token;
- `mint` in `hod-forge/src/github.rs` takes an installation ID instead of a repository;
- the list is kept for a minute, and the dialog has a refresh button;
- each entry is `{ id, full_name, private, archived, project }`, where `project` is the name of the project it already is, if any.
  - *Built differently (S2):* entries carry `url` too, the repository's clone URL, which the dialog's Add sends as `repo_url`: the UI doesn't know GitHub's URL. `project` is found by GitHub's ID, or by URL for a project from before Hod kept the ID. Archived repositories are in the answer, marked; the dialog leaves them out. Suspended installations are left out, since GitHub refuses their tokens. The App's slug comes from `Forge::setup`, which also gives GitLab's and Forgejo's webhook events and checks. An installation whose repositories can't be listed is named in the answer's `failed` and the dialog says so in one line, while the others are listed; and when GitHub's `GET /app` fails, `GET /forges` still answers, with GitHub's entry lacking `install_url` and carrying a `note` (both added before S3).

The dialog:

```
Add repository                                           [↻]

  hod-ci/hod              Project hod
  hod-ci/website          Project website
  hod-ci/registry                                  [ Add ]
  hod-ci/infra   private                           [ Add ]

  [ ] Public: anyone can read its runs and logs

  Not listed? Choose repositories on GitHub ↗
```

Archived repositories are left out. "Choose repositories on GitHub" opens `install_url`. For a private App (what `hod github setup` makes) that is already installed, GitHub goes straight to that installation's settings, where repositories are added to it: checked on app.hod.sh on 2026-12-08. A private App can only be installed on the account that owns it, so there is no account picker. For a public App GitHub lists the accounts it can install on (not checked).

**The trip back.** `hod github setup`'s manifest sets:
- `setup_url` to `<HOD_PUBLIC_URL>/<org>?add=github`;
- `setup_on_update` to `true`, so GitHub sends people back after they *add* repositories, not only after a first install.

GitHub keeps the setup URL's own query and appends `installation_id` and `setup_action=update`, after adding repositories and after removing them alike. For example, `https://app.hod.sh/hod-ci?add=github&installation_id=189779953&setup_action=update` (checked 2026-12-08). The dialog ignores `installation_id`, since anyone can forge it, and loads its list again. If section 7's webhook got there first, the repository is already a project. Existing Apps set both in the App's settings on GitHub ("Post installation"): the docs page says how. app.hod.sh's App has them since 2026-12-08.

**GitLab and Forgejo.** The dialog shows the webhook to add, from `GET /orgs/{org}/forges`, each value with a copy button, and the `hod project add` command. Projects still appear with their first push; `hod project add` creates one earlier, for its secrets.

A dialog with nothing configured says so, and links to the docs' forge pages.

## 6. What the org page shows

- A project that is **Not connected** (section 7) keeps its card. A badge says "Not connected", and its tooltip gives the reason ("The GitHub App can't see hod-ci/infra").
- The project's page says the same above its runs, with a link to `install_url`.
  - *As built (S3):* the tooltip reads "The GitHub App can't see hod-ci/infra (removed from the GitHub App's repositories)." The page's link comes from `GET /orgs/{org}/forges`, which only owners may read; others are told an owner can add the repository back.

## 7. Projects from GitHub webhooks

GitHub sends `installation` and `installation_repositories` to every App, whatever events it subscribes to. Today `parse` (`hod-forge/src/github.rs`) ignores them, with "need nothing from Hod". It now returns a new hook:

```rust
Hook::Repositories {
    added: Vec<RepoId>,      // ID and owner/name
    removed: Vec<RepoId>,
    selection: Selection,    // All or Selected
}
```

`process` (`hod-server/src/forges.rs`) handles it:

| Event | Hod does |
|---|---|
| `installation` `created`, `selected` | A project for each repository |
| `installation` `created`, `all` | Nothing: the picker lists them |
| `installation_repositories` `added`, `selected` | A project for each repository added |
| `installation_repositories` `added`, `all` | Reconnects any of the repositories that were Not connected; creates nothing |
| `installation_repositories` `removed` | Its projects become Not connected |
| `installation` `deleted`, `suspend` | Every project of its repositories becomes Not connected |
| `installation` `unsuspend` | Reconnects them |
| `installation` `new_permissions_accepted` | Ignored, with the reason |

- **The payload's repositories are short:** `id`, `node_id`, `name`, `full_name` and `private`, with no clone URL or default branch (checked on app.hod.sh on 2026-12-08: adding and removing a repository each sent one `installation_repositories` delivery, with `repository_selection: selected`). Each one is looked up by its ID (`Forge::repository`) before `ensure_project`. A lookup that fails fails the delivery, which GitHub's "Redeliver" can try again.
- **Not connected** is a new column, `projects.disconnected_at`, and `connected` on the API's projects. It is information, not a lock:
  - a project keeps its runs, secrets, schedules and caches;
  - a schedule or manual run still works where the forge lets Hod read the repository: a public GitHub repository is read without the App (ADR-0023).
  - Any event or lookup through the App clears it again, as does adding the repository back.
- *As built (S3):*
  - The hook carries two more fields: `action` (`Installed`, `Changed`, `Uninstalled`, `Suspended`, `Unsuspended`), since `unsuspend` must reconnect without creating and the row of `deleted` differs from `removed`; and `account`, the installation's account, since `suspend` and `unsuspend` carry no `repositories` (octokit's examples). `deleted` and `suspend` therefore mark every project of a repository of that account, named or not; `unsuspend` connects again those Not connected for the suspension only, so a repository removed before stays Not connected.
  - Next to `disconnected_at` there is `disconnected_reason` ("removed from the GitHub App's repositories", "the GitHub App was uninstalled from hod-ci", "the GitHub App's installation on hod-ci is suspended"); a project Not connected already keeps its first reason. The API's projects carry `connected`, `disconnected_reason` and `disconnected_at`.
  - `installation` `created` with `all` creates nothing but, as an event through the App, connects again the named repositories' projects, like `added` with `all`.
  - A delivery that changed projects ends `done` without a run, its reason saying what changed (`created: site`); `webhook_deliveries` allowed `done` only with a run, so a migration swaps that check for "a run only when `done`". One that changed nothing is `ignored`. A repository the lookup no longer finds is named in the reason; the others are still added.
  - "A lookup through the App" is a run whose fetch used the App's token, and `POST /orgs/{org}/projects` for a project whose repository the App can see. The App's repository list doesn't reconnect: it is kept for a minute, so it may predate a removal. When the App loses repositories, `Forge::forget` drops what the GitHub adapter remembers of them (on the server that processed the delivery), so a later lookup asks GitHub again.
  - Projects made by these events are private and, with no person behind them, leave no audit row, as a first run's.
- **Edge cases:**
  - Changing "All repositories" to a selection sends `removed` with an empty list (GitHub's docs). Hod changes nothing then; the repositories left out stop sending events, and their projects become Not connected only when GitHub names them.
  - When a member who isn't an owner asks to install the App, GitHub sends nothing until an owner approves.

## 8. A project with no runs

A project's page with no runs shows a checklist instead of "No runs yet" (`ui/src/components/RunsBrowser.tsx`):

1. **Add `.hod/pipeline.yaml`** with a starter to copy: a `check` job on every push and pull request, and a `deploy` job limited to `main` that takes one secret. It links to the docs' first-pipeline page.
2. **Store its secrets:** `hod secret set NAME --project <name>`, with a copy button. The UI has no secrets form yet.
3. **Runners:** when no runner that takes unprotected jobs is online, a warning: "Pull requests will wait: no online runner takes unprotected jobs." It comes from `GET /orgs/{org}/runners` (`trust`, `status`), and shows only to people who can list runners.
4. **Push.** "Waiting for the first run…" turns into the run when it starts, over the org's event stream.
- *As built (S4):*
  - The starter's `deploy` runs on `event.type == "push" && event.is_default_branch`, the default branch rather than a literal `main`: protected runs, and the secret rule the docs suggest, go by the default branch, so the starter also deploys a repository whose default branch is `master`. The checklist names the project's default branch. The starter is `ui/src/lib/starter-pipeline.yaml`; hod-pipeline's tests compile it and check it against the JSON Schema, and that `deploy` runs for a push to the default branch only.
  - The secrets step names the starter's secret: `hod secret set DEPLOY_TOKEN --project <name>`. The docs page adds `--rule 'event.is_default_branch'`.
  - The runner warning is a step of its own, there only when it applies. "Who can list runners" is anyone with a role in the org (`GET /orgs/{org}/runners` is `OrgRead`); for others, and on any error from that list, there is no warning. Draining runners don't count, like offline ones.
  - Signed out, a public project with no runs still says "No runs yet", as does a Not connected one, whose pushes start no runs, under its notice.
  - "Turns into the run" is the run list taking the checklist's place: the org stream's run hint already refetches a project's list that lacks the run.
  - The docs page is `docs/content/start/connect-repository.md`, under Get started; its worked example is `docs/examples/static-site.yaml` (Cloudflare Pages), compiled and schema-checked by the same tests.

## 9. Smaller pieces

**The `secret` failure** (`hod-server/src/runners/secrets.rs`) adds the command: "secret DEPLOY_TOKEN isn't set for project website or org-wide. Set it with `hod secret set DEPLOY_TOKEN --project website`."

**KIL-166.** A stream on `Topic::Projects` (`hod-server/src/events.rs`), used by people who can't see every project, works out its set of projects once, when it opens. Projects created after that never reach it. With projects now created by webhooks and the dialog, pages are open when that happens more often. The server sends a project-created event to the org, and each stream works out its set again when it gets one. The UI's org page fetches the project list again on the same event.
  - *As built (S2):* the query that inserts projects announces `<org id> <name>` on `hod_projects` at commit, so every server hears of it. Streams of the whole org get `event: project` (`ProjectHint`, `{name}`); a `Topic::Projects` stream, which holds the org's public projects, lists them again and gets the event only for a public one; streams of one project or run get nothing. KIL-166 recommended ending every stream instead (an access change); the doc's event was kept, since it also tells the org page to refetch.

## 10. Building it

Four stages, each in its own worktree, reviewed with `/code-review --fix` and then merged with `wt merge`:

| Stage | Linear | What | Docs it updates |
|---|---|---|---|
| **S1. Projects before runs** (built: 36910b1..a7b59f7 and the review fixes after them) | KIL-274 (part) | `POST /orgs/{org}/projects`, `Action::ProjectAdd`, `hod project add` and `hod project list`, the `secret` failure hint | OpenAPI; forges.md §1 ("Projects are created on the first run"); docs.hod.sh CLI reference |
| **S2. "Add repository"** (built: 930a8cc..df679bf and the review fixes after them) | KIL-273 | `GET /orgs/{org}/forges`, the GitHub repository list (installations, `mint` by installation ID), the dialog, the ⌘K action, `setup_url` and `setup_on_update` in the manifest, KIL-166 | forges.md §8 (setup); docs.hod.sh `docs/content/self-hosting/forges/github.md` |
| **S3. Webhooks and Not connected** (built: 7565c8a..d9a13bb and the review fixes after them) | KIL-274 (rest) | `Hook::Repositories`, the table in section 7, `projects.disconnected_at`, the badge | forges.md §8 (the payload table: `installation` is no longer ignored), §10 |
| **S4. Checklist and docs** (built: 71244ea and the docs and review fixes after it) | KIL-275 | Section 8's checklist; the docs page "Connect a repository", linked from the GitHub, GitLab and Forgejo pages and from start/first-pipeline | the new page; its worked example: a static site with a check job and a deploy job limited to `main` |

S4's checklist needs only S1, so it can be built beside S3.

**Tests:**
- S1: the endpoint against the fake forge, covering a new project, an existing one, a URL with no forge, and a GitHub repository the App can't see; an end-to-end check that `hod secret set` works right after `hod project add`.
- S2: the repository list against recorded `GET /app/installations` and `GET /installation/repositories` answers, paged.
  - *As built:* the answers in `hod-forge/tests/fixtures/github/api/` are shaped from GitHub's REST reference, not recorded from a live App (that needs the App's key); the test pages 150 repositories copied from one entry.
- S3: recorded `installation` and `installation_repositories` payloads in hod-forge's `recorded` test, plus each row of section 7's table in the server.
  - *As built:* the payloads are octokit/webhooks' examples of GitHub's (as the other GitHub fixtures), not recordings from a live App, plus the `removed` example edited to the empty list an all-to-selected change sends; the server tests are `crates/hod-server/tests/it/installations.rs`, and Playwright checks the badge and the notice.
- S2 and S4: Playwright for the dialog and the checklist.
  - *As built (S4):* `ui/e2e/checklist.spec.ts` against ui_e2e's `acme/blog`, a project with no runs, until a run of it starts; vitest renders the checklist for the runner warning shown, hidden, and refused (`FirstRun.test.tsx`); hod-pipeline's `the_ui_starter_pipeline_compiles`, `the_docs_examples_compile` and `real_pipelines_pass` cover the starter and the docs' example.

## 11. Rejected

- **Projects from webhooks only** (KIL-274 as first written). It floods an org that installs on "All repositories", and does nothing for GitLab and Forgejo.
- **`hod github install`** (KIL-273 as first written). It would only print a link, which `hod project add` prints when it is needed.
- **Projects public when their repository is.** Making logs readable by anyone stays a choice someone makes.
- **A `/{org}/new` route.** It would clash with a project named `new`.

## 12. Open

- `setup_action` (seen as `update`) isn't in GitHub's docs, so Hod doesn't rely on it.
- What switching between "All repositories" and a selection sends is taken from GitHub's docs, not checked: it would give the App every hod-ci repository for a while.
- GitHub Enterprise Server is untested, as for the rest of the App.
- Webhooks that Hod creates on GitLab and Forgejo (forges.md §10) would give them the same one-click flow. Forgejo's org webhooks send a `repository` event when a repository is created, which could later create projects the way section 7 does.
