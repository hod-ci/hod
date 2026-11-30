# 0014. Git goes through the server; pushes need a step grant

**Status:** Accepted · **Date:** 2026-11-22

## Context
Jobs need to clone private repositories, and some steps need to push back: release tags, version bumps, generated files. The options (researched 2026-11-22):
- **Give the runner a forge token.** Drone and Woodpecker hand runners the repository owner's OAuth token through netrc, and both warn that a malicious patch can steal it. GitHub App installation tokens (1 h, one repository) would make this acceptable, but Forgejo can't mint short-lived tokens scoped to one repository. Its OAuth2 tokens expire but aren't scoped, so for Forgejo this would mean handing out Kiln's long-lived token.
- **Deploy keys** (CircleCI before its GitHub App): a read-only SSH key per repository, given to each job. Clones go straight to the forge, but the key is long-lived. A job that reads it can clone the repository until someone removes the key.
- **The forge's own job tokens** (GitLab's `CI_JOB_TOKEN`) need support inside the forge.
- **A git proxy** that adds credentials outside the job (Google Developer Connect, Replit): the job never holds a forge credential.

For pushes, GitHub gives `GITHUB_TOKEN` `contents: write` per job. The token is read-only on fork pull requests, and its pushes don't start new workflow runs, which guards against loops. GitLab's job token can push only after an opt-in, and GitLab warns against that on mirrors.

## Decision
- **Repositories on a configured forge are cloned through `kiln-server`.**
  - The proxy speaks git's smart HTTP protocol at `/git/{job}/…` and authenticates the job's token (ADR-0013).
  - It forwards to the job's own repository on the forge with the server's forge credential, and streams both ways, including protocol v2.
  - Only the job's repository is reachable through a job's token.
  - The server's own pipeline fetches use the same credential.
- **The runner's checkout** fetches the proxy URL through gitoxide, with the job token in an `Authorization` header sent to the proxy only, never in a URL, in `.git/config` or on a command line. Afterwards `origin` points at the forge's own URL.
- **Pushing is a step grant with ref patterns:**

  ```yaml
  - run: git push origin "HEAD:refs/tags/v$VERSION"
    push: ["refs/tags/v*"]
  ```

  - Only that step gets a push token and the git config that routes `git push origin` through the proxy (`url.<proxy>.pushInsteadOf`, and the token in `http.<proxy>.extraHeader`, passed through the environment).
  - The proxy reads the ref updates at the start of each push and refuses any ref the patterns don't match.
  - A step with `push:` is never served from the step cache.
- **Pull request runs never get push tokens.** The grant is ignored, and the plan says so.
- **Pushes made by Kiln don't start runs.** The proxy records each ref and commit it forwards, for a day, before the push reaches the forge, and a push event for exactly that ref and commit is ignored. This is GitHub's loop guard, and it covers tags too: a tag Kiln pushes doesn't trigger a tag run. Matching the pusher's account instead would also ignore people who push with the account Kiln's token belongs to, as in a dev setup.
- The proxy refuses deletions, push certificates and compressed pushes. `.git` is read-only in jobs, so steps push a commit to a new ref (`HEAD:refs/tags/v1.2.0`).
- Push tokens (`kiln_push_`) are passed to the step out of band (`docker exec --env NAME`, with the value in the CLI's environment), never on a command line where `ps` would show them.
- Repositories that aren't on a configured forge (URLs triggered by an admin) are still cloned directly and must be public.

## Consequences
- No forge credential ever reaches a runner or a job, on any forge. GitHub, GitLab and Bitbucket adapters only add how the server authenticates upstream.
- Clone traffic passes through the server. Large monorepos will want a mirror or cache on the server later; the proxy is the place to add one.
- The server's forge credential needs read access to every repository Kiln builds, and write access where pipelines push. Branch protection on the forge still applies to Kiln's pushes.
- A release flow that wants a tag to start its own run must start that run explicitly. Running the release jobs in the same run is the simpler design.
- A server behind a private CA: the runner checks the proxy with `--ca-cert`, and push steps get the same CA as `http.<proxy>.sslCAInfo`.
- A step that pushes talks to the server's public URL from inside its job container, so that URL must be reachable from there. `localhost` isn't, on a bridge network: the checkout works (the runner does it), but the push fails.
