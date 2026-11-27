# OIDC identity for steps (secrets phase S6): research

Prepared 2026-11-27 for phase S6 of [docs/design/secrets.md](../design/secrets.md) (KIL-81). S6 makes Kiln an OIDC issuer. A step that is granted `identity:` gets a short-lived signed JWT, which it trades with AWS, GCP, Azure or Vault for credentials, so no long-lived cloud key has to be stored as a secret. This document covers what other CI systems do, what the clouds and Vault require of an issuer, the attacks seen in the wild, and the choices S6 has to make. The general secrets research is in [secrets.md](secrets.md) (its OIDC section is the short version of this one). Built on 2026-11-27 as decided in section 5: [ADR-0019](../adr/0019-oidc-issuer.md), and phase S6 of [docs/design/secrets.md](../design/secrets.md).

## 1. What the current plan says

From secrets.md, phase S6, as planned on 2026-11-25:
- An ES256 signing key, served at `/.well-known/openid-configuration` and a JWKS endpoint.
- The step grant `identity: { audience: … }`, with a required audience.
- A token minted per step: the supervisor asks the server with the job token. It lives about as long as the step's timeout, is masked, and arrives as a file.
- `sub` built from stable IDs (org, project, ref, pipeline), with names as extra claims.
- Fork runs get no identity.
- Done when a step trades its token with a local Vault in an end-to-end test, and the docs show AWS, GCP and Vault trust policies that check `sub`.

Three findings below conflict with that plan:
- **Azure supports only RS256** (section 3), not ES256.
- **"As long as the step's timeout" is long.** Steps can have hour-long timeouts, and no other system's default goes that high except CircleCI's (one hour). Refreshing the file is the better answer (section 5, choice 2).
- **pipeline-format.md is inconsistent.** Its component example uses `identity: true` for `kiln/npm-auth`, but the audience is supposed to be required, and npm doesn't trust self-hosted issuers anyway (section 3). That example has to change whatever S6 decides.

## 2. Prior art: CI systems as issuers

| | Issuer | Default `sub` | Lifetime | How a job gets a token | Audience |
|---|---|---|---|---|---|
| **GitHub Actions** | one for all customers: `token.actions.githubusercontent.com` | `repo:ORG/REPO:ref:refs/heads/BRANCH`; `…:environment:NAME`; `…:pull_request`. Repos created, renamed or transferred after 2026-07-15 get `repo:OWNER@OWNER_ID/REPO@REPO_ID:…` | not stated in the reference | **on demand:** `permissions: id-token: write`, then a call to `ACTIONS_ID_TOKEN_REQUEST_URL` with `ACTIONS_ID_TOKEN_REQUEST_TOKEN` | per request, `&audience=` |
| **GitLab CI** | the instance, e.g. `https://gitlab.example.com` (RS256) | `project_path:GROUP/PROJECT:ref_type:TYPE:ref:REF` | the job's timeout, or 5 minutes | **injected at job start:** `id_tokens:` in the job, each named, each its own env var | per token entry; a job can have several |
| **Buildkite** | one for all customers: `agent.buildkite.com` | `organization:ORG:pipeline:PIPELINE:ref:REF:commit:SHA:step:KEY` | 5 minutes by default, `--lifetime` | **on demand:** `buildkite-agent oidc request-token --audience …` | per request |
| **CircleCI** | **one per org:** `oidc.circleci.com/org/ORG_ID` | `org/ORG_ID/project/PROJECT_ID/user/USER_ID`; V2 adds the VCS origin and ref | 1 hour, settable per org or project (`ttl`) | **injected:** `$CIRCLE_OIDC_TOKEN`, `$CIRCLE_OIDC_TOKEN_V2` | fixed per org or project (settable) |
| **Forgejo Actions** (v15, 2026) | the instance, `…/api/actions` | numeric IDs for repos enabled since v16 | 1 hour (`ID_TOKEN_EXPIRATION_TIME`) | **on demand**, GitHub's contract, after `enable-openid-connect: true` | per request |
| **Jenkins** (`oidc-provider` plugin) | Jenkins, or an **"alternate issuer"**: two static JSON files hosted elsewhere | the job's URL | "limited validity", per build | a credential: as a string, or **as a file** | set on the credential |

What they agree on:
- **Stable IDs belong in the subject.** GitHub, GitLab (`project_id` components in `sub`, and refusing to issue when a path was reused), Forgejo (numeric IDs since v16), CircleCI and Buildkite (`--subject-claim pipeline_id`) all moved this way after names got recycled. Microsoft's Entra guidance says to match immutable subjects only.
- **Names go in claims of their own:** `repository`, `project_path`, `organization_slug` and the like, beside `repository_id`, `project_id`, `organization_id`.
- **The token says where it ran:** `runner_environment` (`github-hosted` or `self-hosted`) at GitHub, GitLab and Buildkite.
- **Tokens are masked.** Buildkite has redacted them from logs by default since agent 3.104.

How `sub` gets customized:
- GitHub: `include_claim_keys` templates per repo or org (REST API).
- GitLab: `ci_id_token_sub_claim_components`.
- Buildkite: `--subject-claim` with one ID.
- Jenkins: claim templates.

Customization is also where one of Unit 42's attacks lives (section 4).

## 3. What the clouds and Vault require of an issuer

| | Fetches keys from the issuer | Private issuer possible | Algorithms | Subject matching |
|---|---|---|---|---|
| **AWS IAM** | yes: discovery, then `jwks_uri`, over HTTPS. Its certificate is checked against trusted CAs. A thumbprint is needed only when it isn't CA-signed, or when the discovery and JWKS hosts differ | **no.** The issuer must be reachable from AWS | RS256 and ES256 both work (AWS's examples list RS*, ES*) | trust policy conditions on `aud`, `sub` and other claims; at most 100 keys of each type in the JWKS |
| **GCP Workload Identity Federation** | yes, or the **JWKS uploaded** with `--jwk-json-path` (up to 8 keys) | **yes, by uploading the JWKS.** A fetched JWKS must be HTTPS and not self-signed | RS256, ES256 | attribute mapping and CEL conditions over the claims |
| **Azure Entra** (federated credentials) | yes, from the discovery document | no | **RS256 only** ("other algorithms may work but haven't been tested") | exact match on issuer, subject and audience, case-sensitive. "Flexible" credentials (preview) add an expression language |
| **Vault** (JWT auth) | `oidc_discovery_url`, **or `jwt_validation_pubkeys`** (PEM keys in its config) | **yes, with static keys** | RS*, ES*, EdDSA | `bound_subject`, `bound_claims`, `bound_audiences`. Since 1.17, `aud` must match `bound_audiences` exactly. A `jwt` role needs at least one binding |
| **Registries** (PyPI, npm, crates.io trusted publishing) and **Sigstore Fulcio** | — | — | — | **Allow-lists of known issuers only.** A self-hosted Kiln can't be added. No trusted publishing, no keyless signing |

What follows from the table:
- **RS256 is the safe default.** Every consumer takes it, and GitLab signs with it. ES256 tokens are smaller and quicker to sign, but Azure doesn't support it.
- **A private Kiln server can't reach AWS or Azure on its own.** Jenkins solves this with an alternate issuer: the server signs, and two static files (the discovery document and the JWKS) are served from a public bucket or page. The `iss` claim names that public URL. GCP and Vault can skip it by pasting in the keys.
- **Keys rotate through the JWKS.** Publish the next key before signing with it, and keep the old one published for the longest token lifetime plus the longest cache time verifiers use. Library cache defaults range from 10 minutes to 24 hours. Set `Cache-Control: max-age` on the JWKS, since Okta and others tell verifiers to honour it. GCP's uploaded keys don't rotate on their own: an admin who uploaded them has to upload again.

## 4. Attacks and mistakes

- **Trust policies with no `sub` condition, or a wildcard over an org** (Tinder, Unit 42 "OH-MY-DC", 2025). Any repository, or any customer, of the same issuer can then assume the role. The issuer's signature only proves that a token came from the CI system, not who asked for it. Buildkite's docs warn that checking only the issuer accepts every Buildkite org. **CircleCI's per-org issuer** narrows that mistake to one org.
- **Claims the user controls** (Unit 42): `workflow` (from a file name), `ref` (a branch name), the environment name, and an `aud` that can be guessed.
- **Subject injection through claim order** (Unit 42, GitHub custom subjects). `workflow:NAME:repo:ORG/REPO` is unsafe because a workflow can be named `x:repo:victim/repo`. `repo:ORG/REPO:workflow:NAME` is safe. Rule: fixed, unforgeable parts first, and only values that can't contain the separator. Git ref names can't contain `:` (`git check-ref-format`), so a ref is safe last.
- **Forks given the target's identity.**
  - CircleCI handed fork PRs tokens with the target repo's claims, and stopped by default on 2023-06-13 (Unit 42).
  - GitLab CVE-2025-5819: a fork's merge-request pipeline got a token whose `sub` equalled the target's protected `main`. One reporter turned that into admin on an AWS account. The fix changed several claims, and GitLab then had to add `job_project_*` (18.4) and `source_project_*` (19.5) because the payload no longer said reliably which project ran the job.
- **Names reused after a rename or delete:** the reason everyone moved to IDs (GitHub's July 2026 change, Forgejo v16, GitLab refusing to issue for a reused path).
- **Jenkins SECURITY-3574,** "insufficient validation of claims" in `oidc-provider` ≤ 96.

The lesson for an issuer: the subject must be impossible to forge, must name the project by ID, and must say the run is trusted (not a fork). Everything a user names belongs in separate claims for information, never in the subject.

## 5. Choices for S6

Each choice gives what others do and a recommendation.

**All decided with the user on 2026-11-27:**
1. **Delivery:** a file refreshed by the supervisor. A SPIFFE-style socket can come later; GitHub's contract is not used.
2. **Lifetime:** **5 minutes** (not the 10 recommended), refreshed, and never past the step's remaining time.
3. **Subject:** `name@ID` like GitHub's: `org:NAME@ORG_ID:project:NAME@PROJECT_ID:ref:REF`, with the ref last and no templates. The GCP docs map `google.subject` from shorter claims, because of the 127-byte limit (section 6).
4. **Issuer:** one per org.
5. **Private servers:** an `oidc.issuer_url` setting plus `kiln-server oidc export`.
6. **Key:** RS256, in Postgres under the KEK, rotated explicitly.
7. **Audiences:** one, or a named list.
8. **`kiln run`:** fails unless `--identity NAME=cmd:…|file:…` is given.
9. **Rule:** no Kiln-side rule in S6.

### 1. How the step gets its token

- **Injected at step start, as a file** (GitLab injects env vars; Jenkins also offers a file). Nothing new runs inside the job. Audiences are fixed in the pipeline.
- **On demand,** with a request URL and token in the step's environment (GitHub, Buildkite, Forgejo). Any audience at run time, and a fresh token whenever the step wants one. But a credential that can mint tokens sits in the job process. ADR-0013 keeps the job token in the supervisor for this reason.
- **A file the supervisor refreshes before it expires** (Kubernetes projected service-account tokens, which EKS IRSA and GKE-on-AWS rely on). The AWS SDKs read `AWS_WEB_IDENTITY_TOKEN_FILE`, GCP's `external_account` config reads a `credential_source.file`, and Vault Agent's JWT auth reads a file. All three are made to re-read a rotated file. (Some SDK versions read it once: aws-sdk-js-v3 issue 2297.)

- **A local endpoint run by an agent, scoped to the caller** (SPIFFE Workload API, Buildkite's job API socket, cloud metadata services such as IMDSv2 and GKE's metadata server). The workload asks a Unix socket or link-local address for a token with an audience. The agent, not the workload, holds the credential to the issuer, and it decides what the caller may have. This is the modern form of "on demand".

**In the wild:**
- **Mini Shai-Hulud** (2026; TanStack, then `@redhat-cloud-services` in June 2026) read `ACTIONS_ID_TOKEN_REQUEST_TOKEN` from the runner's memory, minted OIDC tokens and published malicious packages through the victims' trusted-publishing setup (Wiz, StepSecurity, Snyk, Panther).
- **Megalodon** (May 2026, 5,500 repositories) and **wfx** (November 2026) injected workflows with `id-token: write` that mint tokens and try them against every cloud (StepSecurity, CSA).
- **UNC6426** went from the s1ngularity npm compromise to AWS admin through GitHub-to-AWS OIDC (CSA, March 2026).

A credential that mints on demand gives an attacker any audience, for as long as the job runs. A file gives the granted audience only, for minutes. GitHub's design fits GitHub's model: the job is the unit, any action can ask for any audience without the workflow changing, and the job already holds `GITHUB_TOKEN`. Kiln grants per step and already has the audience in the pipeline.

**Recommendation:**
- **In S6:** a file at `/run/kiln/identity/<name>`, written at step start and refreshed by the supervisor at about 80% of its lifetime, with no minting from inside the job. This is the plan's design, plus the refresh.
- **Later, if needed:** a supervisor-served socket in the SPIFFE style that mints only the step's granted audiences, only while the step runs, and audits each mint. It adds no exposure beyond the file (a leftover process can read either). Run-time audiences are the one thing it adds, and nothing needs them yet.
- **Not GitHub's contract.** It would put a credential that can mint tokens into the job, and its main users are registries and Sigstore, which don't trust Kiln.

### 2. Lifetime

GitLab ties it to the job's timeout (5 minutes by default), Buildkite uses 5 minutes, and CircleCI and Forgejo use an hour. The plan ties it to the step's timeout. Clouds check `exp` only at the exchange: the AWS or GCP session they hand back has its own length.

**Recommendation:** 10 minutes with the refresh from choice 1, never longer than the step's remaining time. A stolen token is then worth minutes, not hours.

### 3. The subject

- **IDs only,** e.g. `org:ORG_ID:project:PROJECT_ID:ref:REF`. A project has one pipeline (`.kiln/pipeline.yaml`), so the plan's "pipeline" part adds nothing (CircleCI; Buildkite's `--subject-claim`). Renames can't break anything, and policies are harder to read.
- **Names with IDs,** like GitHub since July 2026: `org:acme@ORG_ID:project:web@PROJECT_ID:…`. Readable, but a rename breaks the trust policy (safely: access is lost, never gained).
- **Names only** (Buildkite's default, GitHub before July 2026). Ruled out by section 4.

**Recommendation:** IDs only, in a fixed order with the ref last, plus separate claims (`org`, `project`, `ref`, `ref_type`, `sha`, `event`, `is_default_branch`, `run_id`, `run_number`, `attempt`, `job`, `step`, `runner_environment`). No subject templates in S6: GitHub's templates are where the order attack came from. Open sub-question: should the trigger kind go in `sub`, as GitHub's `:pull_request` does, so a PR run from a same-repo branch can't match a push policy for `ref:refs/heads/main`? A same-repo PR's ref is its own branch, so it can't anyway. Recommended: leave it out of `sub` and give it as the `event` claim.

### 4. One issuer, or one per org

- **One per server** (GitHub, GitLab, Buildkite). A trust policy with no `sub` condition trusts every org on the server. That's harmless on a single-team install, and dangerous on a shared one or on Kiln's SaaS (ADR-0011).
- **One per org,** `https://kiln.example/oidc/ORG_ID` (CircleCI). The most common mistake then exposes only that org's own projects. Each org's discovery document can point at the same key set, so there is no extra key to manage. Admins need one more ID in their configuration.

**Recommendation:** one per org, from the start, because changing the issuer later breaks every trust policy.

### 5. Servers that clouds can't reach

AWS and Azure must fetch the JWKS from the issuer over HTTPS with a CA-signed certificate. Many self-hosted Kilns are private.

**Recommendation:**
- An `oidc.issuer_url` setting, defaulting to `public_url`.
- `kiln-server oidc export DIR`, which writes the discovery document and JWKS to host anywhere: S3, GCS, Pages. This is Jenkins's alternate issuer.
- Docs for GCP's JWKS upload and Vault's `jwt_validation_pubkeys`.

### 6. Algorithm, key storage and rotation

- **Algorithm:** RS256, for Azure (section 3), and the plan changes from ES256. RS256 tokens are about 3× bigger, which doesn't matter here. ES256 could be added later as a second key in the JWKS.
- **Storage:** in Postgres, wrapped by the KEK through the existing `KeyWrap` envelope (ADR-0018), so every server replica signs with the same key and a stolen database holds only ciphertext. The alternative is a key file like the KEK's. That's simpler, but replicas must share it, and rotating it means editing files.
- **Rotation:** an explicit `kiln-server oidc rotate-key` that publishes the next key at once, signs with it after a delay longer than the JWKS `max-age`, and drops the old key once its last token has expired. This mirrors `rotate-key` for secrets (S3). Automatic rotation can come later; GitLab still has only an admin console snippet.

**Recommendation:** RS256, key in Postgres under the KEK, explicit rotation.

### 7. Several audiences per step

GitLab allows several tokens per job, each with its own audience, while GitHub and Buildkite let a step ask any number of times. A deploy step may need both AWS and Vault.

**Recommendation:** `identity:` takes one `{ audience }` or a list of `{ name, audience }`. Each becomes `/run/kiln/identity/<name>` (the default name is `token`), and `KILN_IDENTITY_TOKEN_FILE` points at the first. Kiln sets no AWS or GCP variables itself: the cloud components (`kiln/aws-credentials`) do that.

### 8. `kiln run`

Locally there's no server to sign tokens, and a laptop shouldn't get a production identity anyway.

- act runs GitHub's OIDC steps without a token, and they fail.
- Dagger has no OIDC.

**Recommendation:** a step granted `identity:` fails in `kiln run` with a clear message, unless the user passes `--identity NAME=cmd:…` (for example `cmd:gcloud auth print-identity-token`) or `file:…`. These are the same providers as `--secret`.

### 9. Kiln-side rules for identity

Secrets have a server-side CEL release rule. Should identity have one too, such as "only on the default branch"? GitHub has environments for this, and GitLab has `ref_protected` in claims. The cloud's trust policy already checks claims, and two places to configure the same rule confuse people.

**Recommendation:** no rule in S6. Forks get no identity (checked when the job is assigned, as for secrets), and the docs' trust policies check `ref` or `is_default_branch`. A project-level rule can come with environments (secrets.md, section 8).

## 6. Implementing an issuer: best practices and common mistakes

Researched 2026-11-27, from the JWT BCP (RFC 8725, and its update draft-ietf-oauth-rfc8725bis, revision 06 of June 2026), OIDC Discovery 1.0, and AWS, GCP and Kubernetes troubleshooting guides.

### Subject length: GCP's 127-byte limit

**The biggest finding.** GCP maps `google.subject` from the token, usually straight from `assertion.sub`, and refuses a mapped value longer than **127 bytes**. GitHub users hit it with long repository and branch names (google-github-actions/auth troubleshooting), and GitLab had an incident over it (gitlab#580605, long branch names).

Kiln's IDs are UUIDs, 36 characters each, where GitHub's are short numbers. Org and project names can be 100 characters (`is_valid_name`). Counting:

| Subject | Length |
|---|---|
| `org:acme@<uuid>:project:web@<uuid>:ref:refs/heads/main` (`name@ID`) | ~114 bytes, the shortest it gets |
| `org:<uuid>:project:<uuid>:ref:refs/heads/main` (IDs only) | ~105 bytes |

The `name@ID` form passes 127 with any longer names or branch. IDs only passes it at a branch name of about 27 characters.

Ways out:
1. **Shorter IDs in `sub`.** Encode the UUID in base32 (26 characters) or base62 (22). That saves about 20 bytes per ID, and the form still overflows with long names or branches.
2. **Leave the project's parts out of `sub`.** Use `sub` = `project:<uuid>` (45 bytes) and put `ref`, `event` and the rest in claims that the trust policy checks too. This is Buildkite's `--subject-claim pipeline_id`. But AWS and Azure match `sub` most easily, and Azure's standard federated credentials can match *only* issuer, subject and audience, so the ref would have to be in `sub` there.
3. **Document a GCP mapping** that doesn't use the whole `sub`: `google.subject = assertion.project_id + ":" + assertion.ref`, or Google's own advice, `assertion.sub.extract(…)`. Then add an attribute condition on the claims.

Option 3 is what GitHub users do today. It works with any subject, so `name@ID` stays possible, and only the GCP example in the docs changes. **The `name@ID` decision should be confirmed knowing this.**

### Issuer URL and discovery

- **Discovery appends to the issuer's path:** issuer `https://kiln.example/oidc/ORG_ID` is discovered at `https://kiln.example/oidc/ORG_ID/.well-known/openid-configuration` (Discovery §4). OAuth's RFC 8414 *inserts* the well-known part after the host instead. Clouds follow OIDC, so serve the OIDC form. Strip a trailing `/` before appending (Discovery §4.1).
- **`iss` must be byte-identical everywhere:** in the token, in the discovery document's `issuer`, and in the provider URL the admin types into AWS or Azure, with no trailing slash (Discovery §3). The AWS CLI and the SDKs treat a trailing slash differently ("No OpenIDConnect provider found"), and Azure fails on a stray space. Kiln should print the exact issuer (`kiln org show`, the docs' copy-paste blocks) and never accept a configured issuer ending in `/`.
- **Build the issuer from configuration, never from the request's `Host` header.** A server reached under an internal name would otherwise serve a document whose `issuer` doesn't match (the Flipt/go-oidc report). Worse, an attacker-chosen `Host` could poison a cache.
- **The discovery document is minimal and valid.** A full OpenID provider must have `authorization_endpoint`, but CI issuers (GitHub, Buildkite) leave it out, and AWS, GCP and Vault don't ask for it. Always include `issuer`, `jwks_uri`, `response_types_supported`, `subject_types_supported`, and `id_token_signing_alg_values_supported` (which must contain RS256), plus `claims_supported`. Leave out every empty array (Discovery §4.2).
- **HTTPS everywhere** (Discovery §3), with a CA-signed certificate (GCP refuses self-signed ones, and AWS falls back to thumbprints). Kiln's built-in TLS (phase 7) is fine if its certificate comes from a public CA. Otherwise use the static export (choice 5).
- **The discovery and JWKS endpoints take no credentials,** and the clouds fetch them from the internet. Kubernetes has to bind its discovery role to `system:unauthenticated` for this, a common stumbling block. Rate-limit them and serve them from memory.

### Tokens

- **One key, one algorithm** (RFC 8725 §3.1). A JWK carries `kty: RSA`, `use: sig`, `alg: RS256` and a `kid`. The RFC 7638 thumbprint is the usual `kid`, and it is stable across restarts. RSA keys are at least 2048 bits (RFC 7518); GitHub and GitLab use 2048.
- **No private parameters in the JWKS** (`d`, `p`, `q`…; Discovery §3). Serialize the public key only, and test that no `d` appears.
- **Encode the modulus with the fewest octets,** with no leading zero byte (RFC 7517; the Nimbus and CXF bugs). Encoding `n` and `e` by hand is where this goes wrong. Decoding the JWKS with a second library in the tests catches it.
- **`aud` is always set and always required** (RFC 8725 §3.9). Kiln has many relying parties, so a token for Vault must never pass at AWS.
- **No `azp` claim.** AWS checks `azp` instead of `aud` when it's present.
- **Keep it apart from Kiln's other JWTs** (RFC 8725 §3.12, cross-JWT confusion). Kiln signs GitHub App JWTs with the app's key and verifies runner assertions signed by runners. OIDC tokens get their own key, their own `iss` and `aud`, and a `typ`. The bis draft says `typ: JWT` isn't real explicit typing, but GitHub, GitLab and Buildkite all send `JWT` and the clouds expect it. So send `JWT`, and rely on the distinct key and issuer for separation.
- **Treat every claim value as attacker input** (bis §3.10). Org and project names are limited to `[A-Za-z0-9._-]`, so they can't contain `:` or `@`, and git refs can't contain `:`. Refs *can* contain `@` and most other characters, which is why the ref goes last in `sub`.
- **Times:** `iat` now, `exp` short, and `nbf` a little in the past for clock skew. The clocks are AWS's and Google's, not the runner's.
- **Only short-lived tokens:** Vault's JWT auth doesn't call back to the issuer, so a token can't be revoked. Its docs ask for short lifetimes for exactly this reason, which supports choice 2.
- **AWS ignores claims it doesn't know,** except session tags under `https://aws.amazon.com/tags`. Tags could come later, as with Buildkite's `--aws-session-tag`.

### Operating it

- **Rotation as in section 3:** publish the next key first, then sign with it, then retire the old key after the longest lifetime plus the JWKS `max-age`. A self-hosted Kubernetes issuer's most common outage is changing the signing key and the published JWKS separately.
- **GCP uploads and Vault static keys don't follow rotation.** `rotate-key` must say so, and print the new JWKS for whoever pasted the old one.
- **Clouds fetch at exchange time,** so a Kiln outage, or a JWKS behind a firewall, fails deploys that need no other part of Kiln. The static export (choice 5) also helps here: S3 is up when Kiln isn't.
- **Trust policies are the user's half, and most failures are there** (section 4). Kiln's share: docs whose every example checks `sub` and `aud`, a warning that the issuer alone is never enough, and maybe later a `kiln oidc check-policy` that lints an AWS trust policy.

## 7. Smaller points, not contested

- The token is added to the masker as a secret (Buildkite 3.104).
- Minting is audited like `secret_releases`: one row per step, attempt and audience, with the `jti`.
- `jti` is a UUIDv7, `nbf` = `iat` minus 30 seconds for clock skew, and `iat`/`exp` come from the clock trait.
- The discovery document is minimal: `issuer`, `jwks_uri`, `response_types_supported: ["id_token"]`, `subject_types_supported: ["public"]`, `id_token_signing_alg_values_supported: ["RS256"]`, `claims_supported`.
- **Crate:** `jsonwebtoken` 11 with its `aws_lc_rs` backend, since aws-lc-rs is already in the server for secrets. aws-lc-rs signs RS256 itself. The public key's `n` and `e` go into the JWK by hand, because `jsonwebtoken`'s JWK module is for reading keys.
- **End-to-end test:** a Vault dev container with JWT auth, given `jwt_validation_pubkeys` (no HTTPS needed), a role with `bound_audiences` and `bound_subject`, and a step that logs in with `vault write auth/jwt/login`.
- **Docs:** trust policies for AWS (`StringEquals` on `aud` and `sub`), GCP (an attribute condition on `assertion.sub`), Azure (a federated credential with the exact subject) and Vault, each checking `sub`. Plus a warning box: "never trust the issuer alone".
- **Fix pipeline-format.md:** `kiln/npm-auth` can't use identity (registries don't trust self-hosted issuers), and `identity: true` contradicts the required audience.

## Sources

- GitHub: [OIDC reference](https://docs.github.com/en/actions/reference/security/oidc), [immutable subject claims changelog](https://github.blog/changelog/2026-04-23-immutable-subject-claims-for-github-actions-oidc-tokens), [Entra guidance on GitHub immutable subjects](https://learn.microsoft.com/en-us/entra/workload-id/workload-identities-github-immutable-subjects)
- GitLab: [ID token authentication](https://docs.gitlab.com/ci/secrets/id_token_authentication), [issue 548165 / CVE-2025-5819](https://gitlab.com/gitlab-org/gitlab/-/issues/548165), [NVD](https://nvd.nist.gov/vuln/detail/CVE-2025-5819), [job project claims, issue 563038](https://gitlab.com/gitlab-org/gitlab/-/issues/563038)
- Buildkite: [OIDC](https://buildkite.com/docs/pipelines/security/oidc), [`buildkite-agent oidc`](https://buildkite.com/docs/agent/v3/cli-oidc)
- CircleCI: [OIDC tokens in jobs](https://circleci.com/docs/guides/permissions-authentication/openid-connect-tokens/), [custom aud and TTL](https://circleci.com/changelog/oidc-custom-aud-and-ttl-claims)
- Forgejo: [Actions OpenID Connect](https://forgejo.org/docs/latest/user/actions/security-openid-connect/)
- Jenkins: [OpenID Connect Provider plugin](https://plugins.jenkins.io/oidc-provider)
- Unit 42: [OH-MY-DC: OIDC misconfigurations in CI/CD](https://unit42.paloaltonetworks.com/oidc-misconfigurations-in-ci-cd/)
- AWS: [create an OIDC provider](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_create_oidc.html), [thumbprints](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_create_oidc_verify-thumbprint.html), [IRSA with the SDKs](https://docs.aws.amazon.com/eks/latest/userguide/iam-roles-for-service-accounts-minimum-sdk.html), [aws-sdk-js-v3 issue 2297](https://github.com/aws/aws-sdk-js-v3/issues/2297)
- GCP: [Workload Identity Federation with other providers](https://docs.cloud.google.com/iam/docs/workload-identity-federation-with-other-providers), [AIP-4117 external account credentials](https://google.aip.dev/auth/4117)
- Azure: [trust an external identity provider](https://learn.microsoft.com/en-us/entra/workload-id/workload-identity-federation-create-trust), [considerations](https://learn.microsoft.com/en-au/Entra/workload-id/workload-identity-federation-considerations), [flexible federated credentials](https://learn.microsoft.com/nb-no/entra/workload-id/workload-identities-flexible-federated-identity-credentials)
- Vault: [JWT auth API](https://developer.hashicorp.com/vault/api-docs/auth/jwt)
- JWKS rotation and caching: [Okta](https://support.okta.com/help/s/article/best-practices-for-caching-the-okta-json-web-keys-set-jwks-for-oauth), [BankID](https://developer.bankid.no/bankid-oidc-provider/core-concepts/key-rotation/), [Auth0](https://auth0.com/docs/security/tokens/json-web-tokens/json-web-key-sets)
- Specs: [RFC 8725 JWT BCP](https://www.rfc-editor.org/rfc/rfc8725.html), [draft-ietf-oauth-rfc8725bis-06](https://datatracker.ietf.org/doc/html/draft-ietf-oauth-rfc8725bis-06), [OIDC Discovery 1.0](https://openid.net/specs/openid-connect-discovery-1_0.html), [RFC 7517 JWK](https://datatracker.ietf.org/doc/html/rfc7517), [Nimbus: no leading zero on the RSA modulus](https://bitbucket.org/connect2id/nimbus-jose-jwt/issues/106/ensure-no-leading-zero-byte-on-rsa-mod)
- Troubleshooting: [AWS OIDC federation errors](https://repost.aws/knowledge-center/iam-oidc-idp-federation), [GCP WIF troubleshooting (127-byte subject)](https://docs.cloud.google.com/iam/docs/troubleshooting-workload-identity-federation), [google-github-actions/auth troubleshooting](https://github.com/google-github-actions/auth/blob/main/docs/TROUBLESHOOTING.md), [GitLab subject length incident](https://gitlab.com/gitlab-org/gitlab/-/issues/580605), [Kubernetes KEP-1393](https://www.kubernetes.dev/resources/keps/1393/), [Flipt issuer mismatch](https://github.com/flipt-io/flipt/issues/2942)
- Attacks minting OIDC tokens: [Mini Shai-Hulud, Snyk](https://snyk.io/articles/trivy-github-actions-supply-chain-compromise), [Panther on @redhat-cloud-services](https://panther.com/blog/mini-shai-hulud-supply-chain-compromise-of-redhat-cloud-services-npm-packages-via-github-actions-oidc-abuse), [Megalodon, StepSecurity](https://www.stepsecurity.io/blog/megalodon-mass-github-actions-secret-exfiltration-across-5-500-public-repositories), [wfx, CSA](https://labs.cloudsecurityalliance.org/research/csa-research-note-wfx-github-ci-secret-stealer-20261112-csa/), [UNC6426, CSA](https://labs.cloudsecurityalliance.org/research/csa-research-note-oidc-trust-chain-abuse-cloud-takeover-2026/)
- Rust: [jsonwebtoken 11](https://docs.rs/crate/jsonwebtoken/latest)
