# Secrets in CI: what act does, and what Kiln takes from it

Research for milestone 3, 2026-11-23: how `act` (nektos/act, GitHub Actions run locally) handles secrets, the ways secrets leak from CI generally, and proposals for Kiln. Nothing here is decided. The proposals are for the milestone 3 planning, where each needs a choice. Kiln's current design is in [pipeline-format.md](../design/pipeline-format.md) (section 7, components) and ARCHITECTURE.md (Security).

## Kiln today

- **No secrets yet.** The compiler reserves `secrets:` on jobs and steps as a future key and refuses it. execution.md lists secrets under "Not yet".
- **Kiln's own credentials stay out of sight.** The job token reaches the checkout in an environment variable, never in a URL or `.git/config`. A `push:` step's token goes in with `docker exec --env NAME`, the value held only in the CLI's environment, so `ps` doesn't show it.
- **The design so far:**
  - secrets are granted per step (`secrets: [NAME]`), and the compiler checks components' declared needs against the grants;
  - local runs read secrets from a file or a prompt, "never from production by default";
  - on a server: OIDC federation first, then static secrets encrypted at rest and injected only into the jobs that declare them;
  - fork pull requests get no secrets, and steps that read secrets aren't cached by default.

## act

Sources: the [usage guide](https://nektosact.com/usage/index.html), and act's `cmd/root.go` and `pkg/runner/logger.go` (master, read 2026-11-23).

**Ways secrets come in:**
- **`-s NAME=value`.** The value lands in shell history, and the docs warn about it.
- **`-s NAME`.** act takes the `NAME` environment variable, or prompts for the value. The docs recommend this.
- **`--secret-file`.** A `.env`-format file. It defaults to `.secrets`, so such a file in the working directory is loaded without being asked for.

**`GITHUB_TOKEN` is filled in from the GitHub CLI.** If no `GITHUB_TOKEN` secret is given, act calls `gh.GetToken`, which is the user's own `gh auth token`. On GitHub this token lasts one job and reaches one repository. Under act it is the user's personal token, with all of their account's access, available to every action in the workflow, third-party ones included.

**Scope and delivery:**
- **Every step can read every secret** (`${{ secrets.X }}`), as on GitHub. There are no per-step grants.
- **Names are case-insensitive** (as a [fork's README](https://github.com/kugoucode/nektos-act) notes).
- **A missing secret is most likely an empty string,** as on GitHub. act's docs don't say.
- **Values reach containers as environment variables** when the workflow maps them into `env:`. So `docker inspect` shows them.
- **`--reuse` keeps containers after a successful run,** so the values stay there.

**Masking** (`maskValues` in `pkg/runner/logger.go`): each log message has every secret's exact value, and every `::add-mask::` value, replaced with `***`, longest first. That means:
- **Encoded forms aren't masked.** base64, URL-encoding or JSON escaping print in full.
- **Multi-line values (private keys) are likely to leak.** Output is logged line by line, so the whole value never appears in one message. This is an inference from the code. The same bug was real elsewhere: [Vault's GitHub Action advisory](https://github.com/advisories/GHSA-4mgv-m5cm-f9h7), and [Gitea's runner's 2026 fix](https://gitea.com/gitea/runner/actions?page=30). A known workaround is to [mask line by line](https://dev.to/yuyatakeyama/mask-multiple-lines-text-in-github-actions-workflow-1a0).
- **Short or common values** turn into `***` across the whole log.
- **Verbose debug output isn't covered** (act [commit c22d833](https://forge.yumechi.jp/yume/act/commit/c22d833830b3a1903a12c590b0b2ee637c3639e1)).
- **`--insecure-secrets` turns masking off.**

## Docker in general

Environment variables given to a container appear in `docker inspect` and in tools that list containers. `ENV` and build arguments are kept in image metadata. Files mounted for the process avoid both ([HashiCorp](https://hashicorp.com/blog/how-to-close-attack-vectors-for-exposed-secrets-in-docker), [Truffle Security](https://trufflesecurity.com/blog/how-secrets-leak-out-of-docker-images)).

## Proposals for Kiln (to decide in milestone 3 planning)

1. **Keep grants per step.** This is the main difference from act and GitHub.
2. **A missing secret is an error, and names match exactly.** A step granted a secret that has no value fails before it runs, not later with an empty string.
3. **`kiln run` reads only what it is asked to.** No default secrets file, and never the user's `gh auth token` behind their back. If a forge token is offered, it takes a flag, and the run says that it is personal.
4. **Secrets arrive as files.** For example, `/run/kiln/secrets/<NAME>` on a tmpfs mounted only for the granted step, with an `env:` mapping for tools that want a variable. Then `docker inspect` shows nothing.
5. **Mask better than act:**
   - each line of a multi-line value;
   - common encodings (base64, URL, JSON-escaped);
   - refuse or warn on values too short to mask;
   - mask on the runner, before logs leave it, so the log hub never stores a value. The runner protocol's `LogChunk` comment already promises "secrets already masked".
6. **Never cache a step that reads a secret, and never put a secret into a cache key.** This is already the design; it needs a test.
7. **Fork pull requests get no secrets** (KIL-7).

8. **Secrets belong to an org, and the encryption key sits behind a small trait:** a local key file for self-hosted installs, a cloud key-management service for a hosted one ([ADR-0011](../adr/0011-multi-org.md#self-hosted-and-saas)). Forge connections keep their tokens here too (KIL-44).

Open for the planning: which of local secrets, static server secrets and OIDC federation milestone 3 needs. The auth components (`npm-auth`, `maven-settings`) need at least the first two. OIDC is in milestone 4 today.
