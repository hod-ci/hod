# Caching in CI: prior art

Research for Phase 6 (walking-skeleton.md), 2026-11-22: how other systems cache between runs, how their caches were attacked, and what Kiln takes from them. The decisions are in [runner-protocol.md](../design/runner-protocol.md), section 8, and [pipeline-format.md](../design/pipeline-format.md), section 7.

## Two kinds of cache

Every system has one or both:

| | Skip the work | Restore folders so the work is faster |
|---|---|---|
| Who | Nx, Turborepo, Bazel, Buildkite's `cache exec` | GitHub Actions, GitLab, CircleCI, Buildkite, Woodpecker, Semaphore, Dagger's cache volumes |
| Key | must match exactly: a wrong hit ships a broken build | may fall back to an older entry: a stale folder only costs downloads |
| Kiln | step cache (`cache.inputs` on a step) | dependency cache (`cache:` on a job) |

## How keys and fallbacks work

- **GitHub Actions:** `key` plus ordered `restore-keys` prefixes; the newest matching entry wins.
- **GitLab:** `cache:key:files` hashes files into the key; up to five `fallback_keys`, then the global `CACHE_FALLBACK_KEY`.
- **CircleCI:** keys are tried in order with prefix matching, newest first. Entries are immutable: the first write of a key wins, and later writes are dropped without an error.
- **Buildkite Cache:** an ordered key of literals, agent attributes (branch, pipeline, step), env values and file checksums. A `fallback_limit` marks where the optional part starts. A restore replaces the target directory.
- **Semaphore:** `cache restore` takes a comma-separated list of keys.
- **Nx and Turborepo:** a task hash over its inputs; the remote cache stores outputs and terminal output, never sources. Nx entries can't be overwritten.

Kiln: step-cache keys are exact. A dependency-cache entry's family (paths, preset, job, image) works as the fallback prefix, so nobody writes restore keys by hand. Entries are immutable and the first commit wins, as on CircleCI.

The job's name is part of a dependency-cache family. Without it, two jobs with the same lock file (Kiln's `protos` and `celcheck` both hash a `go.sum`) share a key, the first to save wins, and the other never saves the modules it downloads.

## Scopes

- **GitHub Actions:** a run reads its own branch's cache, then the default branch's. A pull request's cache is scoped to its merge ref, and siblings can't read each other's.
- **GitLab:** "Use separate caches for protected branches" is on by default. Keys get a `-protected` or `-non_protected` suffix, and only Maintainers' pipelines on protected refs get `-protected`.
- **Nx Cloud:** read-write tokens are for protected branches. Other branches read the shared cache and write to one isolated to their run.
- **Buildkite:** registry policies with scopes and CEL rules. The docs warn that branch names aren't trust boundaries: a fork can call its branch `master` unless fork branch names are prefixed.
- **Bazel:** the docs suggest letting only CI write the remote cache. Later writing points out that "CI" is too coarse, because presubmits run unreviewed code.

Kiln: the server picks the scopes from the stored run, never from a branch name, and only default-branch runs write the default branch's scope.

## How caches were attacked

- **Adnan Khan, "The Monsters in Your Build Cache" (2024):**
  - Code running in a default-branch workflow (a "pwn request") can read the runner's cache token and write entries that later trusted runs restore.
  - `actions/cache` unpacks the archive without checking paths, so an entry can overwrite any file in the workspace, such as the `Makefile`.
  - **Cache blasting:** fill the 10 GB limit with junk so least-recently-used eviction removes the legitimate entries, then plant poisoned entries under the freed keys.
  - GitHub has since stopped writes after a job ends.
- **Angular dev-infra:** compromised through this chain.
- **TanStack (2026):** a `pull_request_target` workflow ran the pull request's code, which wrote a poisoned pnpm store to the base repository's cache. The release workflow on `main` restored it, with `contents: write` and `id-token: write`. The fix was `pull_request`, a new key, and no cache in the shared setup action.
- **GitHub, June 2026:** untrusted triggers (`pull_request_target`, `issue_comment`, fork `workflow_run`) now get read-only cache tokens. `push`, `schedule` and `workflow_dispatch` keep read-write.
- **Nx, CVE-2025-36852 ("CREEP"):** an untrusted pull request writes an artifact that a trusted build restores. Fixed by the token split above.
- **SLSA L3:** "It MUST NOT be possible for one build to inject false entries into a build cache." Khan's advice is to not use the cache in release builds.

Kiln:
- Scopes as above.
- Tag runs use no cache.
- Blob keys under the uploading job's prefix, checked at commit.
- SHA-256 checked on download.
- Archives unpacked only into the declared paths, refusing absolute paths, `..` and escaping links.
- A size cap per scope, so a pull request can only evict its own entries.

## Retention

- **GitHub:** 10 GB per repository by default (more is paid since late 2025). Entries are deleted 7 days after their last use; the oldest by last access go first, checked hourly.
- **Buildkite:** entries expire 3 days after creation or their last exact restore; fallback restores don't count. Buildkite never deletes the S3 objects, so a lifecycle rule must.
- **GitLab and Woodpecker:** the S3 bucket's lifecycle rules.

Kiln: 7 days unused, a 10 GiB cap per scope, and Kiln's own GC loop deletes blobs (ADR-0009).

## Rust

- `target/` grows without bound: cargo never removes old artifacts.
- **Swatinem/rust-cache:**
  - It caches `~/.cargo` (registry, git, bin) and `target/`, cleaned before saving. The cleaning drops the workspace's own crates and artifacts unused for a week.
  - Its key is the rustc version, `Cargo.lock`, `Cargo.toml` and the job.
  - It doesn't follow `CARGO_TARGET_DIR`.
- **sccache:** caches compiler outputs per crate in S3. It suits ephemeral runners, and avoids one large archive.

Kiln: the `rust` preset caches only the registry and git checkouts, since `target/` is large and needs cleaning logic. A pipeline can add `paths: [target]`. sccache stays an option for later.

## Sources

- [GitHub dependency caching](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching)
- [GitHub: read-only cache for untrusted triggers](https://github.blog/changelog/2026-06-26-read-only-actions-cache-for-untrusted-triggers/)
- [GitHub cache size above 10 GB](https://github.blog/changelog/2025-11-20-github-actions-cache-size-can-now-exceed-10-gb-per-repository/)
- [GitHub: managing caches](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manage-caches)
- [Adnan Khan: The Monsters in Your Build Cache](https://adnanthekhan.com/2024/05/06/the-monsters-in-your-build-cache-github-actions-cache-poisoning/)
- [Adnan Khan: Angular compromise](https://adnanthekhan.com/posts/angular-compromise-through-dev-infra/)
- [SafeDep: TanStack](https://safedep.io/tanstack-github-actions-cache-poisoning/)
- [GitLab caching](https://docs.gitlab.com/ci/caching/)
- [Buildkite Cache](https://buildkite.com/docs/pipelines/configure/cache.md)
- [CircleCI caching](https://circleci.com/docs/guides/optimize/caching/)
- [Nx remote cache](https://nx.dev/docs/features/ci-features/remote-cache)
- [Turborepo caching](https://turborepo.dev/docs/core-concepts/caching)
- [Bazel remote caching](https://bazel.build/remote/caching)
- [Dagger cache volumes](https://docs.dagger.io/manuals/developer/cache-volumes)
- [Woodpecker S3 cache](https://woodpecker-ci.org/plugins/s3-cache)
- [Semaphore cache](https://docs.semaphore.io/using-semaphore/cache)
- [Swatinem/rust-cache](https://deepwiki.com/Swatinem/rust-cache)
- [Depot: sccache in GitHub Actions](https://depot.dev/blog/sccache-in-github-actions)
