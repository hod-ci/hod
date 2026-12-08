---
title: Connect a repository
description: "Make a repository a project on a Hod server, store its secrets, and get its first run."
---

# Connect a repository

A repository is a project on the server. Adding it before its first push lets you store its secrets first, so a deploy job doesn't fail on its first run for a secret that isn't set. The server needs its forge set up first: [GitHub](../self-hosting/forges/github.md), [GitLab](../self-hosting/forges/gitlab.md) or [Forgejo](../self-hosting/forges/forgejo.md).

## Adding a repository

Owners of the org add repositories. On GitHub, "Add repository" on the org's page (also in ⌘K) lists every repository the Hod GitHub App can see, each with an Add button. From the CLI, on any forge:

```sh
hod project add https://github.com/acme/site
```

- New projects are private. "Public" in the dialog, or `--public`, lets anyone read the project's runs and logs.
- Adding a repository that is already a project changes nothing.
- On GitHub, a repository the App can't see isn't listed. "Choose repositories on GitHub" in the dialog opens the App's installation, where you add it. `hod project add` prints that link, and opens it from a terminal; run the command again after adding the repository.
- On GitLab and Forgejo, the dialog and `hod project add` show the webhook to add to the repository: its URL, events and secret.
- A repository on no forge gets runs from `hod run trigger --repo <url>`.

## GitHub: all or selected repositories

When the App is installed, and whenever its installation is edited, GitHub asks which repositories it can see:

- **Only select repositories:** each repository you pick becomes a private project at once, also when you pick it later.
- **All repositories:** no project is made this way. Add each one from "Add repository" or with `hod project add`.

To add a repository to the App later, use "Choose repositories on GitHub" in "Add repository", or the App's installation on GitHub: the org's Settings → GitHub Apps → the App → Configure (Settings → Applications for a personal account). After you save, GitHub sends you back to "Add repository" with the new list.

An App registered by an older `hod github setup` doesn't send you back. In the App's settings on GitHub, under "Post installation", set "Setup URL" to `<HOD_PUBLIC_URL>/<org>?add=github` and tick "Redirect on update" ([details](../self-hosting/forges/github.md#coming-back-from-github)).

## When the project appears

| How | The project appears |
|---|---|
| "Add repository" or `hod project add` | At once |
| Picked on GitHub, with "Only select repositories" | When GitHub's webhook for it reaches the server |
| Neither | With its first run: a push or pull request that the pipeline's `on:` starts a run for |

## Before the first push

A project with no runs shows what is left to do on its page:

1. **A pipeline to start from,** to copy into `.hod/pipeline.yaml`: a `check` job on every push and pull request, and a `deploy` job for pushes to the default branch that is granted one secret. [A first pipeline](first-pipeline.md) explains each part.
2. **Store its secrets** with the CLI:

   ```sh
   hod secret set DEPLOY_TOKEN --project site --rule 'event.is_default_branch'
   ```

   The rule releases the secret only to runs on the default branch, whatever the pipeline of a branch or pull request asks for ([Secrets](../pipelines/secrets.md)).
3. **A runner for pull requests:** see below.
4. **Push.** The page waits for the first run, and shows the run list when it starts.

## Pull requests need an unprotected runner

Jobs of runs on the default branch and on tags go only to protected runners. Every other job, a pull request's included, goes only to unprotected runners ([Runner trust](../self-hosting/runners.md#runner-trust)). With no unprotected runner online, pull requests wait. The page of a project with no runs says so to people with a role in the org: "Pull requests will wait: no online runner takes unprotected jobs."

## Not connected

A repository removed from the GitHub App's repositories, or whose installation is uninstalled or suspended, leaves its project marked "Not connected", on its card and on its page. Its runs, secrets and schedules are kept, but its pushes start no runs. Adding the repository back to the App connects it again.

## Example: a static site

A site built with npm into `dist/` and published to Cloudflare Pages. `check` builds it for every push and pull request; `deploy` publishes the build, only for pushes to `main`, the default branch:

```yaml file="<root>/examples/static-site.yaml"
```

1. Add the repository: `hod project add https://github.com/acme/site`, or "Add repository".
2. Store the token, for the default branch only:

   ```sh
   hod secret set CLOUDFLARE_API_TOKEN --project site --rule 'event.is_default_branch'
   ```

3. Check the pipeline with `hod validate`, commit it as `.hod/pipeline.yaml`, and push a branch. A pull request runs `check` on an unprotected runner, and `deploy` is skipped.
4. Merge into `main`: `check` runs again, then `deploy`, on a protected runner.
