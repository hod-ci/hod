---
title: GitHub
description: "Connect Hod to GitHub as a GitHub App: check runs, re-runs and sign-in."
---

# GitHub

Hod runs as a GitHub App: pushes and pull requests start runs, each job shows as a check run, and "Re-run" on GitHub reruns it in Hod.

```sh
hod github setup --server https://ci.example.com [--github-org <org>]
```

This registers the App through GitHub's manifest flow, writes `github-app.pem` and `github-app.env` (the `HOD_GITHUB_*` settings for the server), and prints the link that installs the App on your repositories. GitHub must reach the server for webhooks; `--webhook-url` sends them to a relay instead. Pull requests from forks don't run yet.

With `HOD_GITHUB_CLIENT_SECRET` (in `github-app.env`; or `HOD_GITHUB_CLIENT_SECRET_FILE`), people can also sign in with GitHub through the App (see [Users and roles](../users.md)). An App made before sign-in existed needs the callback URL `<HOD_PUBLIC_URL>/login/github/callback` and a client secret, both set in its settings on GitHub, and the `members: read` organization permission, which sign-in needs to read org memberships and teams. The first start with sign-in on gives the App's GitHub org admins and members roles in the org ([the default rule from GitHub](../users.md#the-default-rule-from-github)).

## Adding repositories

[Connect a repository](../../start/connect-repository.md) walks through adding a repository, storing its secrets and its first run.

A repository becomes a project when an owner of the org adds it: "Add repository" on the org's page (or in ⌘K) lists every repository the App can see, each with an Add button, or run `hod project add <repo-url>`. A project made this way can have its secrets stored before its first push. A repository that isn't listed hasn't been given to the App: "Choose repositories on GitHub" in the same dialog opens the App's installation on GitHub, where you add it. A repository's first run also makes its project.

When the App is installed on repositories picked one by one ("Only select repositories"), each repository picked on GitHub becomes a private project at once, also when it is picked later. When it is installed on "All repositories", no project is made this way: add them from "Add repository".

A repository removed from the App's repositories, or whose App installation is uninstalled or suspended, leaves its project in place, marked "Not connected": its runs, secrets and schedules are kept, but its pushes start no runs. Adding the repository back to the App connects it again.

## Coming back from GitHub

The App that `hod github setup` registers sends people back to Hod after it is installed and after repositories are added to it or removed: its setup URL is `<HOD_PUBLIC_URL>/<org>?add=github` (`<org>` is the Hod org its webhooks go to), with "Redirect on update" on. "Add repository" then opens with the repositories GitHub lists now.

An App registered by an older `hod github setup` doesn't have them. To set them by hand:

1. Open the App's settings on GitHub: Settings → Developer settings → GitHub Apps → the App → Edit (for an App an org owns, the org's Settings → GitHub Apps).
2. Under "Post installation", set "Setup URL" to `<HOD_PUBLIC_URL>/<org>?add=github`, for example `https://ci.example.com/acme?add=github`.
3. Tick "Redirect on update".
4. Save changes.
