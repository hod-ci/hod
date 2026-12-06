# 0023. A project is its forge repository's ID, not a URL

**Status:** Accepted · **Date:** 2026-12-07

## Context
Projects were found by their exact repository URL. On app.hod.sh, run #1 of hod-ci/hod was triggered by hand with `https://github.com/hod-ci/hod`, and GitHub's push webhook then named it `https://github.com/hod-ci/hod.git`. The push made a second, private project, `hod-2`.

The same exact match broke two more things:
- the trigger API's permission check;
- the guard that keeps a job's own `git push` from starting its pipeline again (ADR-0014).

Normalizing the URL (`hod_api::repo_key`: the host lowercased, `.git` and the user dropped) fixes those, but a name still doesn't stay with a repository:
- **A rename or transfer** of `acme/app` would split its project, leaving its history, secrets, schedules and caches behind.
- **A new repository under an old name** would get the old project: its secrets and caches. That happens after a deletion, or when an account is renamed and someone takes its old name.

The same problem led GitHub to put the owner's and repository's numeric IDs in its OIDC subject in 2026 ("immutable subject claims"); Woodpecker keys repositories by the forge's ID (`forge_remote_id`). CircleCI and Buildkite go by URL, and their users report builds that stop after a rename until the webhook is set up again.

## Decision
- **A repository on a configured forge is `(forge, the forge's ID for it)`.** That is GitHub's and Forgejo's repository ID, or GitLab's project ID. `projects` keeps:
  - `forge` and `forge_repo_id`, unique per org;
  - `forge_repo`, its `owner/name` as last seen.
- **A repository on no forge is its URL key** (`repo_key`): `file://` repositories, and plain git servers.
- **The forge is asked every time a run starts,** never trusted from a URL alone:
  - a webhook's repository is the forge's own word;
  - a manual run's URL is looked up by name (`Forge::repository`);
  - a schedule's or a project trigger's project is looked up by its ID, which follows renames and refuses a new repository under the old name.
  - A URL on a configured forge never falls back to the URL key, which would split projects again. A lookup that fails fails the request.
- **Forge projects follow the forge.** Each event or lookup refreshes the project's clone URL, `forge_repo`, URL key and default branch. Hod's own project name never changes.
- **A name finds one repository.** When a forge project takes a URL key, a forge project that held it gives it up: its repository was renamed away from that name, and its own next event names it again.
  - If the key's holder is not on the forge, Hod refuses (`RepoConflict`), naming both projects. Merging them is the operator's call.
- **Adoption, once:** a project without a forge ID takes one from the first event or lookup whose URL has its key. This covers projects from before this change, and projects made by hand before the forge was configured. Only projects that were already matched by URL can be adopted, and only once.
- **Runs, pushes and reruns go by project.**
  - Runs no longer keep a forge address: statuses go to the project's repository under its name at the time.
  - Hod's own pushes are recorded per project.
  - A forge's "Re-run" finds its project by the repository's ID.
- **GitHub repositories without the App installed** are looked up without credentials, as anyone can read a public repository. GitHub allows 60 such calls an hour per address, so answers are kept 10 minutes.
  - GitHub's `GET /repositories/{id}` isn't in its REST reference, but has been stable for years. It is the only way to find a repository by ID.
- **Pipelines and the API see the ID too:**
  - `event.repository.id` in expressions;
  - `forge` on the API's projects;
  - `POST /runs` takes `project` as well as `repo_url`, and the UI and the CLI trigger known projects by name.

## Consequences
- A renamed or moved repository keeps its project. A new repository under an old name gets a new project and none of the old one's secrets.
- Every manual run, schedule fire and project trigger of a forge repository calls the forge's API. A GitHub repository without the App shares 60 calls an hour per server address.
- Upgrading is safe: existing projects have no forge ID until their first event.
  - The migration stops if an org has two projects of one repository by URL key, naming them. Until the operator deletes one, the server doesn't start.
  - Until a project's first event, GitHub's "Re-run" on its older runs is ignored.
- A forge whose IDs aren't numbers (Bitbucket's UUIDs) would need the column to change.
- The URL key drops the port, so two forges on one host on different ports can't both be the fallback's. With one forge of each kind per server, that doesn't come up.
