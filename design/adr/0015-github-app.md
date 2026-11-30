# 0015. GitHub through an App: check runs, tokens in memory, setup from the CLI

**Status:** Accepted · **Date:** 2026-11-23

## Context
Kiln needs GitHub, where most of its users are (ARCHITECTURE.md, milestone 2). GitHub offers three ways in:
- **An OAuth App or a personal token** (Drone, Woodpecker): a user's long-lived token, with all of that user's access. Commit statuses only.
- **A GitHub App** (Buildkite, CircleCI, Zuul, Renovate): installed on chosen repositories with fine-grained permissions. The App signs a JWT (RS256, at most 10 minutes) with its private key and exchanges it for installation tokens that last an hour. Only Apps can create **check runs**, which get a page in the pull request's Checks tab and "Re-run" buttons that send the App `check_run` and `check_suite` webhooks with the `rerequested` action.
- **Registering the App** by hand takes about ten settings on github.com. The **manifest flow** instead posts the settings to GitHub in a form; the person confirms, and GitHub redirects back with a code that is exchanged (within an hour) for the App's ID, private key and webhook secret. Probot serves this as a page on the app; the `register-github-app` CLI runs it locally.

GitHub's docs don't say whether a completed check run can be set back to queued. GitHub Actions makes a new check run for every attempt.

## Decision
- **Kiln talks to GitHub as a GitHub App only.** No OAuth Apps and no personal tokens.
- **Results are check runs, one per job and attempt**, named `<job> (<trigger>)` (the App's name, Kiln, is shown next to it), plus one named `pipeline` when a pipeline doesn't compile. A job's check run is updated as the job moves; a rerun creates new ones. Forgejo and GitLab keep commit statuses: both go through the same outbox, which now remembers the ID of what it posted.
- **"Re-run" on GitHub reruns in Kiln.** Re-running one check reruns that job and the jobs that need it; re-running the suite reruns the failed jobs of every ended run of that commit.
- **Installation tokens live in memory.** Each server finds a repository's installation, mints a token when it needs one and reuses it until five minutes before it expires. Nothing about them is stored in Postgres. The JWT is signed with `aws-lc-rs`, Kiln's one crypto library, so the `rsa` crate stays out.
- **Setup is `kiln github setup`, on the admin's machine.** It runs the manifest flow with a callback on `127.0.0.1`, writes the private key and webhook secret to files only the admin can read, and prints the server config and the install link. The server gets no unauthenticated setup page and keeps reading its credentials from config.
- **One server can have a Forgejo, a GitHub and a GitLab side by side.** Webhooks say which in their URL (`…/webhooks/github`), and a repository's URL picks the forge for fetching, cloning and reporting.

## Consequences
- Installation tokens are short-lived and scoped to the installation, but they still never reach a runner: clones go through the git proxy as before ([ADR-0014](0014-git-through-the-server.md)).
- The App asks for `contents: write` so that `push:` grants work, and admins who don't want that can lower it on GitHub; pushes then fail with GitHub's error.
- GitHub's "Redeliver" keeps the delivery ID, so it doesn't start a second run. It does process a delivery again if it failed the first time, for example before a config fix.
- A rerun's jobs get new check runs, so GitHub shows each attempt separately, as with GitHub Actions.
- The server must be reachable from GitHub for webhooks. A server behind a firewall needs a relay or a tunnel; polling GitHub instead isn't planned.
- Several servers each keep their own token cache and mint their own tokens, which GitHub allows.
