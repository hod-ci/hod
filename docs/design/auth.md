# Users, roles and sign-in: design and phases

This tracks KIL-46. People get accounts and sign in through their identity provider or GitHub. Each org gives them a role, and each project can give them more. Every API route checks the caller against those roles, instead of trusting one admin token for everything.

Planned 2026-11-30 from two research documents:
- [docs/research/auth.md](../research/auth.md): twelve CI systems and self-hosted tools, the authorization engines, and the identity incidents;
- [docs/research/auth-implementation.md](../research/auth-implementation.md): crates, crate split and Rust patterns.

The lasting choices are in [ADR-0020](../adr/0020-users-and-roles.md). Phase A1 was built on 2026-11-30; A2 to A4 aren't built yet.

Decided with the user on 2026-11-30:
- **Sign-in:** generic OIDC (Okta, Entra, Google, Keycloak, and GitLab and Forgejo as OIDC providers), plus sign-in through Kiln's GitHub App. **No passwords.** Concourse-style local users from config may come in the next phase.
- **Where permissions come from:** Kiln's own roles. Each org can also have a CEL rule that maps sign-in claims (identity-provider groups, forge orgs) to an org role at every sign-in. Manual grants still apply, and the highest role wins.
- **Roles:**
  - server `admin`;
  - org `owner > member > viewer`;
  - project `manage > run > read`.

  Members get the org's default project role (`run` unless changed), and a project can raise it.
- **Groups:** Kiln has no teams of its own in these phases. Identity-provider groups reach roles through the mapping rule. Flat, Buildkite-style teams come later.
- **Tokens:**
  - personal `kpat_` tokens, one org each;
  - a role at most the user's own;
  - expiry required: 30 days by default, with a maximum the org can set;
  - org owners can list and revoke them;
  - `kiln login` mints one through the browser;
  - service accounts later.
- **The run's actor:** the forge's numeric user ID is recorded, and a run is linked to the Kiln user who linked that identity. Manual runs record the real user.
- **The first admin:** `KILN_ADMIN_TOKEN` stays as break-glass. Config can also name server admins by provider and stable ID, never by login, and taking one out of the list revokes it.
- **Public projects:** opt-in per project, off by default, in these phases.
  - A public project shows runs, job graphs, logs and job files to anyone.
  - It never shows secrets, settings or members.
  - Actions still need a role.
- **Step-up re-authentication** (phase A3): writing secrets, creating runner registration tokens, minting personal tokens and changing members need a sign-in under 10 minutes old.
- **A sign-in with no role** creates an account with no access ("you're not a member of any org yet"). Granting a role is the invitation.
- **Audit log:** a basic `audit_events` table, readable by org owners.

Each phase ends with something that runs. After every phase, `just test` (with `KILN_REQUIRE_DOCKER` and `KILN_REQUIRE_DB` on), `just lint`, `just deny` and `just gen-check` must pass.

## 1. What this protects, and what it doesn't

- **Protects:**
  - org data from people outside the org;
  - private projects from members without a role on them;
  - configuration, secrets and runners from people who may only run or read.
- **Limits the damage of a leaked credential:**
  - a personal token works in one org, at a capped role, for a limited time;
  - a stolen session can't mint long-lived credentials without a fresh sign-in (A3).
- **Doesn't protect a project from its own pipeline.** Anyone who can push to the repository changes what runs. Release rules and the job boundary ([secrets.md](secrets.md), section 7) cover that. Roles decide who may act through Kiln, not what the code does.
- **The server admin and the admin token can do anything,** as Argo CD's `admin` and Jenkins's Overall/Administer can. Keep the token out of daily use once people can sign in.

## 2. The model

```
User (server-wide) ─┬─ Identity (issuer, subject)      one per linked provider
                    ├─ OrgMember (org, role, source)   owner | member | viewer; manual | rule
                    ├─ ProjectMember (project, role)   read | run | manage
                    ├─ Session (user, authenticated_at)
                    └─ PersonalToken (org, role cap, expires_at)   A3
Org: default_project_role, role_rule (CEL, A2)
Project: public
AuditEvent (org, at, actor, action, target, details)
```

- **Users are server-wide,** like accounts on GitHub, Buildkite and Grafana. A user belongs to orgs through `OrgMember`.
- **A user is identified by `(issuer, subject)`,** never by email or login.
  - For OIDC that's `iss` and `sub`.
  - For GitHub, the issuer is `https://github.com` (or the GHES URL) and the subject is the numeric user ID.
  - Email and login are display fields. This follows nOAuth and repojacking (research, Incidents).
- **The effective project role** of a principal on a project:

  | Principal | Project role |
  |---|---|
  | server admin, admin token | everything (beyond `manage`: server routes too) |
  | org `owner` | `manage` |
  | org `member` | `max(org default, direct project role)` |
  | org `viewer` | `max(read, direct project role)` |
  | not a member, or anonymous | `read` if the project is public, else nothing |
  | personal token (A3) | `min(the user's role, the token's cap)` |

  Roles are ordered, so "highest wins" is `max` and a check is `have >= need`.
- **A membership's `source`** is `manual` (granted by a person) or `rule` (written by the mapping rule at sign-in). The rule rewrites only `rule` rows, so a manual grant survives a rule change.
- **The last owner** of an org can't be removed or demoted.

## 3. Permission table

| Action | Needs | Routes (today's) |
|---|---|---|
| Read runs, jobs, logs, rows, files, events | project `read` | `GET` runs, jobs, logs, rows, groups, search, overview, streams; `/events?project=` |
| List projects | org membership, or public projects only | `GET /orgs/{org}/projects` (filtered) |
| Org-wide run list and event stream | org membership (filtered to visible projects) | `GET /orgs/{org}/runs`, `/events` |
| Trigger, cancel, rerun | project `run` | `POST` runs, cancel, rerun |
| Create a project (the first trigger of a repository) | org `member` | `POST /orgs/{org}/runs` |
| Approve (later: fork pull requests, `environment:`) | project `run` | – |
| Schedules: read | project `read` | `GET` schedules |
| Schedules: write, run now | project `manage` | schedule `POST`/`PUT`/`DELETE` |
| Project secrets: list names | project `manage` | `GET` project secrets |
| Project secrets: write | project `manage` (+ step-up, A3) | project secret `PUT`/`DELETE` |
| Project settings (visibility, members) | project `manage` | `PATCH` project, project members |
| Components: resolve, read files; the runner list | org `viewer` | components routes, `GET` runners |
| Org secrets | org `owner` (+ step-up for writes) | org secret routes |
| Runners and registration tokens | org `owner` (+ step-up to create) | runner routes |
| Org members, default role, role rule | org `owner` (+ step-up, A3) | member routes, `PATCH /orgs/{org}` |
| Webhook deliveries | org `owner` | `GET` deliveries |
| Audit log | org `owner` | `GET /orgs/{org}/audit` |
| Users, sign-in codes for `kiln ui` | server admin | `GET`/`POST /users`, `POST /sessions/codes` |
| Server info | any signed-in caller | `GET /server` |

**404 or 403.** A caller who can't read a project gets 404, as if it didn't exist (GitHub does this for private repositories). A caller who can read it but not do the action gets 403, with a problem body naming the role needed (`needs the run role on the project`). Read is always checked first. Anonymous callers are always told to sign in (401), so they learn nothing about what exists; a change from an anonymous caller is refused before its body is read, since nobody anonymous may change anything.

**Unchanged:** these keep authenticating as they do today.
- webhooks (signatures);
- the runner RPCs (`kacc_`, `kjob_`);
- the git proxy (`kjob_`, `kpush_`);
- signed blob URLs;
- OIDC discovery;
- runner downloads;
- `healthz`, `readyz`, `openapi.json`.

## 4. Code layout

- **`crates/kiln-auth` (new, AGPL-3.0-only, pure: no database, HTTP or axum).**
  - `Role`, `ProjectRole` (both `Ord`).
  - `Principal { Anonymous, ServerAdmin, User, Token }`.
  - `Action`, an exhaustive enum.
  - `required(Action) -> Need`, written with no `_` arm, so a new action doesn't compile until it has a rule.
  - `Grants` (what the store loaded) and `authorize(&Principal, &Grants, Action) -> Result<(), Denied>`, with `Denied::NotVisible` (404) and `Denied::Needs(..)` (403).
  - The mapping-rule evaluation over claims (A2, through `kiln-cel`).
  - The token format: prefix, checksum, parse (A3).
  - It's server-only. Role and action wire names live in `kiln-api`, which the CLI and UI share. `deny.toml` keeps `kiln-auth` out of the Apache crates.
- **`crates/kiln-store`:**
  - one `Store::project(org, name)` (and `project_by_repo`), replacing the linear scans in `secrets.rs` and `schedules.rs`. Projects keep their `Uuid`: the proof carries the whole project, so a `ProjectId` newtype added nothing (decided while building A1);
  - `users.rs`: users, identities, memberships, `grants(org, project, user)` in one query, and visible projects;
  - `audit.rs`;
  - list functions take `Visible { All, Projects(ids) }`, so lists filter in SQL and pagination stays right.

  The store keeps roles but never decides permissions.
- **`crates/kiln-server/src/auth/`:**
  - `admin.rs`: today's `AdminAuth`, cookies and `same_origin`, moved.
  - `caller.rs`: the `Caller` extractor, replacing `Admin` in `api.rs`. In order:
    1. a bearer admin token gives `ServerAdmin` (a wrong bearer token gives 403);
    2. a bearer `kpat_` gives `Token` (A3);
    3. a session cookie gives `User`, or `ServerAdmin` for admin-token sessions, with the same-origin check on writes;
    4. otherwise `Anonymous`.
  - **Proofs:** `caller.org(&app, org, Action) -> OrgAccess`, `caller.project(&app, org, project, Action) -> ProjectAccess` and `caller.server(Action)`.
    - Their fields (the `OrgId`, the project, a `Visible`) are private, so only `auth/` can make one.
    - Handlers get their `OrgId` from a proof and nowhere else.
  - `oidc.rs` (A2, the relying party; Kiln's issuer stays in `src/oidc.rs`), `login.rs` (A2 routes), `tokens.rs` (A3).
- **Closing the old path:** `api::org_id` goes away. `kiln_store::Store::org` joins `clippy.toml`'s `disallowed-methods` (as `reqwest::Client::new` already is), allowed only in `auth/caller.rs`, which also has `org_of_signed_request` for forge webhooks (authorized by their signature).
- **The event stream:** a subscription is checked against the caller. A caller who may read only some of an org's projects gets `Topic::Projects` (their names) instead of `Topic::Org`, applied next to `topic.wants` in `events.rs`. A project made public later shows up in streams opened after.
- **Open streams end when access changes** (`stream_gate.rs`): event, log and rows streams are checked once, when they open. Each takes a token first, then is checked. The token is cancelled when the org's memberships, its default project role or a project's visibility change, when its session ends (sign-out, or its end or idle limit), or when the server stops. The client reconnects and is checked again. Changes are announced on `kiln_access` (`NOTIFY`), so every server ends its streams. A lost `LISTEN` connection ends them all.
- **A first trigger** is checked for `ProjectCreate` before the pipeline is fetched. If another trigger created the project meanwhile, `trigger.rs` returns `ProjectExists` before storing the run, and the handler checks `RunTrigger` on that project before trying again.
- **No permission cache:** one query per request loads the session, user, membership and project role, so revocation takes effect on the next request.
- **Crates for sign-in (A2):**
  - `oauth2` 5 with `default-features = false`, given a closure over `kiln_tls::http`;
  - `jsonwebtoken` 12 with `aws_lc_rs`;
  - OIDC discovery, the JWKS cache and claim checks written in Kiln.

  Not `openidconnect` (RustCrypto `rsa` 0.9 with RUSTSEC-2023-0071, reqwest 0.12), not `axum-login`/`tower-sessions`, and no policy engine (research, Libraries).

## 5. Sign-in (A2)

- **Config:** a new `[auth]` table (`[oidc]` already holds Kiln's issuer URL).

  ```toml
  [auth]
  server_admins = ["github:12345", "oidc:https://idp.example.com|00u1ab2c"]

  [[auth.providers]]
  name = "okta"                       # shown on /login, used in /login/okta
  issuer = "https://example.okta.com"
  client_id = "…"
  client_secret_file = "/run/credentials/kiln/okta"
  scopes = ["openid", "profile", "email", "groups"]
  ```

  GitHub sign-in uses the existing App: `KILN_GITHUB_CLIENT_ID` plus a new `KILN_GITHUB_CLIENT_SECRET`.
- **The flow:**
  1. `GET /login/{provider}` stores a `login_attempts` row: a hash of the state, the PKCE verifier, the nonce and the return path. It lives 10 minutes and is used once. Then it redirects.
  2. `GET /login/{provider}/callback`:
     - exchanges the code;
     - for OIDC, verifies the ID token: signature through the cached JWKS (refetched on an unknown `kid`), `iss`, `aud`, `azp`, `exp`, `nonce`;
     - for GitHub, calls `GET /user` and, if a rule needs them, the user's orgs and teams;
     - drops the provider's access token.
  3. It finds or creates the user by `(issuer, subject)`, applies each org's role rule, creates a **new** session (`user_id`, `authenticated_at`), and redirects.
- **The role rule** is CEL over `claims`, set per org through the API, for example:

  ```cel
  "platform" in claims.groups ? "owner" : "eng" in claims.groups ? "member" : ""
  ```

  It's compiled when saved and evaluated at each sign-in. It writes or removes `source = 'rule'` memberships. A rule error leaves the user's memberships as they were and is logged.
- **Server admins** from config are matched by `(issuer, subject)` at sign-in. Removing one from the list clears the flag at their next request.
- **Forge actors:** `Actor` in `event.proto` gains the forge's numeric user ID, and `kiln-forge` fills it for Forgejo, GitHub and GitLab. Runs get `actor_user_id` when an identity with that forge issuer and subject exists, so "my runs" works.
- **Sessions:** 7 days idle and 30 days at most, as today. A session is bound to its user, and disabling the user ends it.

## 6. Tokens, CLI and step-up (A3)

- **`kpat_` personal tokens:**
  - 32 random bytes plus a CRC32 checksum, which lets the server reject fake tokens before looking them up;
  - stored as SHA-256;
  - one org, a role cap and an expiry;
  - last use recorded at most once a minute;
  - routes `POST/GET/DELETE /orgs/{org}/tokens`, with org owners able to list and revoke everyone's;
  - a token stops working when its user leaves the org or is disabled.
- **`kiln login <server>`:**
  1. binds `127.0.0.1` on a random port (RFC 8252);
  2. opens `<server>/login?cli=<port>` with a PKCE challenge;
  3. the server signs the user in and redirects to the loopback with a one-time code;
  4. the CLI trades the code and verifier for a `kpat_` token and saves it in `hosts.yaml`.

  `--with-token` stays for headless machines. There's no device flow (research: device-code phishing).
- **Step-up:** the actions marked in section 3 need `authenticated_at` within 10 minutes. Otherwise the server answers 401 with `reauth`, and the UI sends the user through the provider again (OIDC `prompt=login`, `max_age`). Tokens never satisfy step-up; minting a token always needs a browser session.

## 7. Phases

### Phase A1: The authorization core and public projects (done 2026-11-30)

Every API route checks a principal against org and project roles, and public projects can be read without signing in. Sign-in comes in A2, so for now:
- the admin token and its sessions act as server admin;
- users and memberships are managed through the API;
- tests act as users through a store helper that creates a session for one.

Everything that works today keeps working.

- [x] `crates/kiln-auth`: roles, `Principal`, `Action`, `required()`, `Grants`, `authorize()`. Wire names in `kiln-api`. Workspace and `deny.toml` entries.
- [x] `kiln-auth` tests (`cargo mutants -p kiln-auth`: 18 caught, 7 unviable, none missed):
  - an insta snapshot of the action × role table, rendered as Markdown and checked against section 3;
  - proptest:
    - a higher role never loses an action;
    - a non-member gets nothing in a private project;
    - anonymous never gets past read;
  - a `cargo mutants -p kiln-auth` pass with no surviving mutants in `authorize`.
- [x] Migration `20261130000001_users.sql`:
  - `users`, `identities`, `org_members`, `project_members` (tied to the org membership, so leaving the org drops them), `audit_events`;
  - `orgs.default_project_role`, `projects.public`;
  - `ui_sessions.user_id`: a session is the admin token's (`admin` set, now nullable) or a user's, never both. The constraints are validated in `…02_validate_session_users.sql` and the index built concurrently in `…03_session_users_index.sql`.
- [x] `kiln-store`:
  - `Store::project`, `Store::project_by_repo`;
  - `users.rs`, `audit.rs`;
  - the `Visible` filter on project and run lists;
  - sessions carry a user (`SessionOwner`, `live_session`); a disabled user's sessions stop working; the test helper is `TestServer::session_for`;
  - `just sqlx-prepare`.
- [x] `kiln-server/src/auth/`:
  - move `auth.rs` to `admin.rs`;
  - `caller.rs` with `Caller` and the proofs;
  - remove `api::org_id`;
  - `Store::org` in `disallowed-methods`;
  - a new action, `ProjectCreate` (org `member`), for a repository's first trigger.
- [x] Every handler moved to proofs:
  - `api/runs.rs`, `logs.rs`, `rows.rs`, `events.rs`, `secrets.rs`, `runners.rs`, `schedules.rs`, `components.rs`, `webhooks.rs` (deliveries), `sessions.rs` (codes);
  - `api.rs` (`/server`);
  - `ui.rs`, so a public run page gets its first-screen data anonymously.
- [x] The event stream checks subscriptions and filters `Topic::Org` by visible projects.
- [x] Event, log and rows streams end when access in their org changes or their session ends (KIL-161); a first trigger that finds the project made meanwhile needs `RunTrigger` on it.
- [x] New routes in `api/members.rs`:
  - `GET/POST /users` (server admin);
  - `GET /orgs/{org}/members`, `PUT/DELETE /orgs/{org}/members/{user}`;
  - `GET/PUT/DELETE /orgs/{org}/projects/{project}/members/{user}`;
  - `GET`/`PATCH /orgs/{org}` (`default_project_role`);
  - `PATCH /orgs/{org}/projects/{project}` (`public`);
  - `GET /orgs/{org}/audit`.
- [x] Audit events for member and role changes, project visibility, secret writes, runner tokens, schedule writes, triggers, cancels and reruns.
- [x] Manual runs record the caller as their actor (`trigger.rs`): the user's name, or `admin` for the token. Secrets and schedules record it as `created_by`/`updated_by`.
- [x] `just openapi`, `just ui-types`.
- [x] Tests in `crates/kiln-server/tests/it/auth.rs`:
  - every operation in `api/openapi.json`, called without credentials on a private project, answers 401, apart from an explicit list of public ones;
  - a role matrix (owner, member, viewer, viewer with project `manage`, non-member, anonymous) over representative routes, with expected statuses taken from `kiln_auth::authorize`;
  - the org's default project role;
  - 404 versus 403;
  - the last owner can't be removed or demoted;
  - audit rows are written;
  - public projects read anonymously (runs, jobs, rows, logs, events, lists), and nothing else. The run page's first-screen data uses the same check; it isn't tested separately.
- [x] Docs: rest-api.md (authentication, the new routes), self-hosting.md (public projects), ARCHITECTURE.md.

### Phase A2: Sign-in

- [ ] `[auth]` config: providers, `server_admins`, `KILN_GITHUB_CLIENT_SECRET`, with config tests.
- [ ] `kiln-server/src/auth/oidc.rs`: discovery, the JWKS cache, ID token checks (`oauth2` + `jsonwebtoken`).
- [ ] GitHub sign-in through the App, in `kiln-forge/src/github.rs`: the user, and orgs and teams when a rule needs them.
- [ ] Migration: `login_attempts`, `ui_sessions.authenticated_at`, `orgs.role_rule`, `runs.actor_user_id`.
- [ ] `/login/{provider}` and its callback; users and identities created; sessions regenerated; the role rule applied through `kiln-cel`; config server admins.
- [ ] `Actor` gains the forge user ID (`event.proto`), filled in by `kiln-forge` (forgejo, github, gitlab); runs linked to users.
- [ ] The UI login page lists the providers; "not a member of any org yet" for a user with no roles.
- [ ] Tests against a fake OIDC provider in `testing.rs`: sign-in, wrong `nonce`/`aud`/signature refused, key rotation, the rule writing and removing memberships, a manual grant surviving the rule, config admins.

### Phase A3: Tokens, `kiln login`, step-up

- [ ] `kpat_` tokens in `kiln-auth` (format and checksum, with a fuzz target) and `kiln-store`.
- [ ] `Principal::Token`, the token routes, and the org's maximum lifetime.
- [ ] `kiln login` through the browser (`crates/kiln/src/login.rs`); `kiln token create/list/revoke`.
- [ ] Step-up checks on the actions marked in section 3; `reauth` handled by the UI.
- [ ] Tests: the token cap and org scope, expiry, revocation on leaving the org, the loopback flow, step-up.

### Phase A4: The UI

- [ ] Org members, project members and visibility, tokens, and the audit log pages.
- [ ] Playwright coverage for sign-in and a viewer's read-only screens.

## 8. Not in these phases

- **Passwords and local users:** Concourse-style local users from config, with argon2 hashes and no recovery flow, are the likely next phase.
- **Kiln teams:** flat, Buildkite-style, when someone needs a group that isn't in their identity provider.
- **Service accounts:** org-owned tokens that outlive a person.
- **Custom roles,** a policy engine (Cedar behind `authorize()`), SCIM and SAML.
- **Postgres row-level security** as a second wall. It would need `FORCE ROW LEVEL SECURITY` or a separate owner role, because the server owns its tables (research, "Not in the first phase").

## 9. Left for the team to settle while building

- Whether `viewer` sees org-level components and runner lists.
- The exact claims a GitHub role rule sees (`claims.orgs`, `claims.teams`) and how often team membership is read.
- Whether disabling a user is a server-admin route in A1, or waits for A4's UI.
