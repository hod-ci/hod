# Users, roles and sign-in: design and phases

This tracks KIL-46. People get accounts and sign in through their identity provider or GitHub. Each org gives them a role, and each project can give them more. Every API route checks the caller against those roles, instead of trusting one admin token for everything.

Planned 2026-11-30 from two research documents:
- [design/research/auth.md](research/auth.md): twelve CI systems and self-hosted tools, the authorization engines, and the identity incidents;
- [design/research/auth-implementation.md](research/auth-implementation.md): crates, crate split and Rust patterns.

The lasting choices are in [ADR-0020](adr/0020-users-and-roles.md). Phases A1, A2 and A3 were built on 2026-11-30. A4, the UI, was planned and built on 2026-12-02 from [design/research/auth-ui.md](research/auth-ui.md).

Decided with the user on 2026-11-30:
- **Sign-in:** generic OIDC (Okta, Entra, Google, Keycloak, and GitLab and Forgejo as OIDC providers), plus sign-in through Hod's GitHub App. **No passwords.** Concourse-style local users from config may come in the next phase.
- **Where permissions come from:** Hod's own roles. Each org can also have a CEL rule that maps sign-in claims (identity-provider groups, forge orgs) to an org role at every sign-in. Manual grants still apply, and the highest role wins.
- **Roles:**
  - server `admin`;
  - org `owner > member > viewer`;
  - project `manage > run > read`.

  Members get the org's default project role (`run` unless changed), and a project can raise it.
- **Groups:** Hod has no teams of its own in these phases. Identity-provider groups reach roles through the mapping rule. Flat, Buildkite-style teams come later.
- **Tokens:**
  - personal `hod_pat_` tokens, one org each;
  - a role at most the user's own;
  - expiry required: 30 days by default, with a maximum the org can set;
  - org owners can list and revoke them;
  - `hod login` mints one through the browser;
  - service accounts later.
- **The run's actor:** the forge's numeric user ID is recorded, and a run is linked to the Hod user who linked that identity. Manual runs record the real user.
- **The first admin:** `HOD_ADMIN_TOKEN` stays as break-glass. Config can also name server admins by provider and stable ID, never by login, and taking one out of the list revokes it.
- **Public projects:** opt-in per project, off by default, in these phases.
  - A public project shows runs, job graphs, logs and job files to anyone.
  - It never shows secrets, settings or members.
  - Actions still need a role.
- **Step-up re-authentication** (phase A3): writing secrets, creating runner registration tokens, minting personal tokens and changing members need a sign-in under 10 minutes old. Decided while planning A3 (2026-11-30): only browser sessions are asked; personal tokens act without it, and only minting needs a browser (section 6).
- **A sign-in with no role** creates an account with no access ("you're not a member of any org yet"). Granting a role is the invitation.
- **Audit log:** a basic `audit_events` table, readable by org owners.

Each phase ends with something that runs. After every phase, `just test` (with `HOD_REQUIRE_DOCKER` and `HOD_REQUIRE_DB` on), `just lint`, `just deny` and `just gen-check` must pass.

## 1. What this protects, and what it doesn't

- **Protects:**
  - org data from people outside the org;
  - private projects from members without a role on them;
  - configuration, secrets and runners from people who may only run or read.
- **Limits the damage of a leaked credential:**
  - a personal token works in one org, at a capped role, for a limited time;
  - a stolen session can't mint long-lived credentials without a fresh sign-in (A3).
- **Doesn't protect a project from its own pipeline.** Anyone who can push to the repository changes what runs. Release rules and the job boundary ([secrets.md](secrets.md), section 7) cover that. Roles decide who may act through Hod, not what the code does.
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
| Add a repository as a project before its first run (`ProjectAdd`, connect-repository.md) | org `owner` | `POST /orgs/{org}/projects` |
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
| Users, sign-in codes for `hod ui` | server admin (+ step-up for writes) | `GET`/`POST /users`, `POST /sessions/codes` |
| Mint a personal token; approve `hod login` | org `viewer`, from a browser (+ step-up; never a token) | `POST /orgs/{org}/tokens`, `POST /orgs/{org}/tokens/cli-codes` |
| Your own personal tokens: list, revoke | org `viewer` | `GET`, `DELETE /orgs/{org}/tokens` |
| Everyone's personal tokens | org `owner` | `GET /orgs/{org}/tokens?all=true`, `DELETE` |
| Server info (version, licence, source) | anyone (A4: the footer's source link must reach everyone, AGPL-3.0 section 13) | `GET /server` |
| Join an org through an invite link | a user's browser session (never a token or the admin token) | `POST /invites/accept` |
| Your account across orgs (your tokens) | a user's browser session | `GET /tokens` |
| Invite links: list, create, revoke | org `owner` (+ step-up for changes) | `/orgs/{org}/invites` |

**Step-up** ("+ step-up") applies to changes made through a browser session: reads never need it, and neither do personal tokens or the admin token (section 6). `hod_auth::freshness` lists the actions, with no catch-all arm.

**404 or 403.** A caller who can't read a project gets 404, as if it didn't exist (GitHub does this for private repositories). A caller who can read it but not do the action gets 403, with a problem body naming the role needed (`needs the run role on the project`). Read is always checked first. Anonymous callers are always told to sign in (401), so they learn nothing about what exists; a change from an anonymous caller is refused before its body is read, since nobody anonymous may change anything.

**Unchanged:** these keep authenticating as they do today.
- webhooks (signatures);
- the runner RPCs (`hod_runner_`, `hod_job_`);
- the git proxy (`hod_job_`, `hod_push_`);
- signed blob URLs;
- OIDC discovery;
- runner downloads;
- `healthz`, `readyz`, `openapi.json`.

## 4. Code layout

- **`crates/hod-auth` (new, AGPL-3.0-only, pure: no database, HTTP or axum).**
  - `Role`, `ProjectRole` (both `Ord`).
  - `Principal { Anonymous, ServerAdmin, User, Token }`.
  - `Action`, an exhaustive enum.
  - `required(Action) -> Need`, written with no `_` arm, so a new action doesn't compile until it has a rule.
  - `Grants` (what the store loaded) and `authorize(&Principal, &Grants, Action) -> Result<(), Denied>`, with `Denied::NotVisible` (404) and `Denied::Needs(..)` (403).
  - The mapping-rule evaluation over claims (A2, through `hod-cel`).
  - The token format: prefix, checksum, parse (A3).
  - It's server-only. Role and action wire names live in `hod-api`, which the CLI and UI share. `deny.toml` keeps `hod-auth` out of the Apache crates.
- **`crates/hod-store`:**
  - one `Store::project(org, name)` (and `project_by_repo`), replacing the linear scans in `secrets.rs` and `schedules.rs`. Projects keep their `Uuid`: the proof carries the whole project, so a `ProjectId` newtype added nothing (decided while building A1);
  - `users.rs`: users, identities, memberships, `grants(org, project, user)` in one query, and visible projects;
  - `audit.rs`;
  - list functions take `Visible { All, Projects(ids) }`, so lists filter in SQL and pagination stays right.

  The store keeps roles but never decides permissions.
- **`crates/hod-server/src/auth/`:**
  - `admin.rs`: today's `AdminAuth`, cookies and `same_origin`, moved.
  - `caller.rs`: the `Caller` extractor, replacing `Admin` in `api.rs`. In order:
    1. a bearer admin token gives `ServerAdmin` (a wrong bearer token gives 403);
    2. a bearer `hod_pat_` gives `Token` (A3);
    3. a session cookie gives `User`, or `ServerAdmin` for admin-token sessions, with the same-origin check on writes;
    4. otherwise `Anonymous`.
  - **Proofs:** `caller.org(&app, org, Action) -> OrgAccess`, `caller.project(&app, org, project, Action) -> ProjectAccess` and `caller.server(Action)`.
    - Their fields (the `OrgId`, the project, a `Visible`) are private, so only `auth/` can make one.
    - Handlers get their `OrgId` from a proof and nowhere else.
  - `oidc.rs` (A2, the relying party; Hod's issuer stays in `src/oidc.rs`), `login.rs` (A2 routes), `tokens.rs` (A3).
- **Closing the old path:** `api::org_id` goes away. `hod_store::Store::org` joins `clippy.toml`'s `disallowed-methods` (as `reqwest::Client::new` already is), allowed only in `auth/caller.rs`, which also has `org_of_signed_request` for forge webhooks (authorized by their signature).
- **The event stream:** a subscription is checked against the caller. A caller who may read only some of an org's projects gets `Topic::Projects` (their names) instead of `Topic::Org`, applied next to `topic.wants` in `events.rs`. A project made public later shows up in streams opened after.
- **Open streams end when access changes** (`stream_gate.rs`): event, log and rows streams are checked once, when they open. Each takes a token first, then is checked. The token is cancelled when the org's memberships, its default project role or a project's visibility change, when its session ends (sign-out, or its end or idle limit), or when the server stops. The client reconnects and is checked again. Changes are announced on `hod_access` (`NOTIFY`), so every server ends its streams. A lost `LISTEN` connection ends them all.
- **A first trigger** is checked for `ProjectCreate` before the pipeline is fetched. If another trigger created the project meanwhile, `trigger.rs` returns `ProjectExists` before storing the run, and the handler checks `RunTrigger` on that project before trying again.
- **No permission cache:** one query per request loads the session, user, membership and project role, so revocation takes effect on the next request.
- **Crates for sign-in (A2):**
  - `oauth2` 5 with `default-features = false`, given a closure over `hod_tls::http`;
  - `jsonwebtoken` 12 with `aws_lc_rs`;
  - OIDC discovery, the JWKS cache and claim checks written in Hod.

  Not `openidconnect` (RustCrypto `rsa` 0.9 with RUSTSEC-2023-0071, reqwest 0.12), not `axum-login`/`tower-sessions`, and no policy engine (research, Libraries).

## 5. Sign-in (A2, built 2026-11-30)

- **Config:** a new `[auth]` table (`[oidc]` already holds Hod's issuer URL).

  ```toml
  [auth]
  server_admins = ["github:12345", "okta:00u1ab2c"]   # also HOD_AUTH_SERVER_ADMINS

  [[auth.providers]]
  name = "okta"                       # shown on /login, used in /login/okta
  issuer = "https://example.okta.com"
  client_id = "…"
  client_secret_file = "/run/credentials/hod/okta"   # or client_secret
  scopes = ["openid", "profile", "email", "groups"]
  ```

  - Server admins are named `<provider>:<subject>`, or `github:<numeric ID>`. Issuer URLs contain `:`, so naming the provider read better than `oidc:<issuer>|<sub>`.
  - Issuers must be https, except on loopback (tests, a local Dex). `github` is reserved for GitHub sign-in.
  - GitHub sign-in uses the existing App: `HOD_GITHUB_CLIENT_ID` plus a new `HOD_GITHUB_CLIENT_SECRET` (or `_FILE`). `hod github setup` saves the secret, and asks for the callback URL `/login/github/callback` and `members: read`.
- **The flow:**
  1. `GET /login/{provider}?next=` stores a `login_attempts` row: hashes of the OAuth state and of a random **`hod_login` cookie**, the PKCE verifier, the nonce and the return path. It lives 10 minutes and is used once.
     - It sets that cookie (`HttpOnly`, `SameSite=Lax`, 10 minutes) and redirects (303).
     - The callback needs both the state and the cookie, so a callback link an attacker started and sent to someone doesn't sign them in (login CSRF; RFC 9700 says to bind `state` to the browser, and oauth2-proxy, Auth.js and express-openid-connect do it with a cookie).
     - Decided with the user on 2026-11-30. It replaces "nothing secret sits in a cookie": the row still lives in Postgres, so any server can finish the callback.
  2. `GET /login/{provider}/callback`:
     - exchanges the code (PKCE S256; `client_secret_basic`, or `_post` when that's all the provider lists);
     - for OIDC, verifies the ID token with `jsonwebtoken`. The signature is checked through the cached JWKS, refetched once on an unknown `kid`. Only public-key algorithms are allowed, never `none` or HS*. It then checks `iss`, `aud`, `azp` (required with several audiences), `exp`, `iat` (60 s leeway) and `nonce`;
     - adds the userinfo endpoint's claims that the ID token lacks, when its `sub` matches (Keycloak and Dex put groups there);
     - for GitHub, calls `GET /user`, `GET /user/memberships/orgs?state=active` (the orgs they're a member of, with their role, among those where the App is installed) and, only when some org's rule names `teams`, `GET /user/teams`;
     - drops the provider's access token.
  3. It finds or creates the user by `(issuer, subject)`, refreshing their name, email and login. It refuses a disabled user, applies each org's role rule, deletes any session the browser had, creates a **new** session (`user_id`, `authenticated_at`), and clears the `hod_login` cookie.
  4. It answers 200 with a page that moves on by itself (`<meta http-equiv=refresh>`), not a 302. Browsers don't send a `SameSite=Strict` cookie on a redirect chain that a provider's page started, so the session cookie stays Strict.
  5. One `hod_login` cookie per browser: two sign-ins started at once in two tabs leave only the second one's, so the first to finish gets `expired` and is clicked again (as oauth2-proxy does). Left so on 2026-11-30.
  6. Failures go to `/login?error=<code>` (`expired`, `refused`, `failed`, `disabled`, `provider_unavailable`, `unknown_provider`, `server_error`). The details go to the server's log only.
- **OAuth without the `oauth2` crate.** Resolved, `oauth2` 5 pulled 84 crates, including second copies of `rand`, `sha2`, `base64` and `thiserror`, and `chrono`. PKCE and the code exchange are about 60 lines over Hod's reqwest (`auth/oidc.rs`, `hod-forge/src/github_signin.rs`).
- **The role rule** is CEL over `claims`, set per org with `PATCH /orgs/{org}` (`role_rule`; `""` removes it), for example:

  ```cel
  "platform" in claims.groups ? "owner" : "eng" in claims.groups ? "member" : ""
  ```

  - It's checked when saved by cel-go, with `claims: map(string, dyn)` and a string result. Its cost isn't checked: cel-go estimates any comprehension over a `dyn` map as unbounded. The evaluator's deadline and iteration limit bound it instead.
  - It lives in `hod-server/src/auth/rule.rs`, not `hod-auth`, so `hod-store` (which uses `hod-auth`) doesn't link wasmtime.
  - It's evaluated at each sign-in. A member with only a rule role has a `source = 'rule'` row. A member with a manual grant keeps it, and the rule's role goes in `org_members.rule_role`; they get the higher of the two (`hod_org_role()` in SQL). The rule never takes away the org's last owner.
  - A rule error leaves the user's roles in that org as they were, and is logged.
- **The default rule from GitHub** (KIL-259, decided with the user on 2026-12-07, built the same day). A fresh server gave nobody a role: an org without a rule maps nothing, so even the GitHub org's owners had to be added with the admin token. GitHub sign-in already put `orgs` and `org_roles` in the claims, so a rule could map them; only the default was missing.
  - **A seeded rule, not a built-in fallback.** When the server starts with GitHub sign-in on and its org has never had a rule, it writes one for the GitHub org that owns the App (`auth/default_rule.rs`, called from `main.rs` with a 10 s limit; a failure is logged and the next start tries again):

    ```cel
    claims.iss == "https://github.com" && "hod-ci" in claims.org_roles ? (claims.org_roles["hod-ci"] == "admin" ? "owner" : "member") : ""
    ```

    It's an ordinary rule: shown in Settings → General, testable with "Try with my sign-in", and replaced by editing it. Seeded once: `orgs.role_rule_set_at` records when anyone last set or removed the rule, and only an org where it's NULL is seeded, so a removed rule stays removed. The seeding is in the audit log with the new actor `server` (shown as "Hod"), in the same transaction.
  - **Only GitHub's sign-ins.** Rules see every provider's claims, and GitHub's had no issuer, so an OIDC provider sending `org_roles` would have matched. GitHub claims now carry `iss` (the identity issuer, GitHub's web URL) and `sub` (the numeric ID as a string), as OIDC claims do, and the rule checks `claims.iss` first. It tests `in claims.org_roles` before indexing, since a missing key is a CEL error and an erroring rule leaves roles unchanged.
  - **The App's owner org, never every installation.** Sign-in lists every org the App is installed on, and a public App can be installed by anyone on their own org, so mapping them all would let strangers in. The server reads the owner from `GET /app` (with the App's JWT). For an App a user owns, the rule makes that user (`claims.sub`, a string: JSON numbers are CEL `uint`, which doesn't equal an int literal) the owner and maps no one else. The owner org must also have the App installed, or its memberships aren't listed; the seeding logs a warning when it isn't (`GET /orgs/{org}/installation`).
  - **GitHub org admins become `owner`, members `member`.** What members may do in projects is the org's default project role. Outside collaborators aren't org members and get nothing. (Prior art: self-hosted tools name the GitHub org in config: Woodpecker `WOODPECKER_ORGS`, Drone `DRONE_USER_FILTER`, Concourse `CONCOURSE_MAIN_TEAM_GITHUB_ORG`, Argo CD's Dex `orgs` with `policy.default: role:readonly`, Grafana's `role_attribute_path` with a Viewer fallback. GitHub App SaaS maps the installing org: Codecov makes provider admins admins, SonarQube Cloud syncs members.)
  - The seeded rule is evaluated at each sign-in like any other, so its roles follow GitHub only then; a session already open keeps its role until the user signs in again. A follow-up if that matters.
- **Server admins** from config are matched by `(issuer, subject)` at sign-in (`users.config_admin`), and reconciled with the list at every start. Config only changes with a restart, so taking one out of the list revokes it then. `users.server_admin` stays the API's own grant.
- **Forge actors:** `Actor` in `event.proto` gains `id`, the forge's numeric user ID, filled in by `hod-forge` for Forgejo, GitHub and GitLab. Forges have an `identity_issuer()` (their web URL). A webhook run gets `actor_user_id` when an identity with that issuer (with or without a trailing slash) and subject exists, and a manual run gets the caller's. This is what "my runs" will need.
- **Sessions:** 7 days idle and 30 days at most, as today. A session is bound to its user, and disabling the user ends it.
- **API:** `GET /sessions/providers` (public, for the login page) and `GET /sessions/current` (the user and their orgs, for the UI's "you're not a member of any org yet").

## 6. Tokens, CLI and step-up (A3, built 2026-11-30)

Decided with the user on 2026-11-30, while planning A3 (prior art in brackets):
- **Tokens act, but don't mint.** A personal token may do anything its capped role allows, step-up actions included; only minting a token needs a fresh browser session. (GitHub's sudo mode is for the web UI only; GitLab, CircleCI and Buildkite tokens have no step-up.) The first plan said "tokens never satisfy step-up", which would have stopped `hod secret set` working with a personal token.
- **The cap is one ladder, `read < run < manage < owner`.** A token's effective role is the lower of its user's and its cap: in the org, `read` is `viewer`, `run` and `manage` are `member`, `owner` is `owner`; on a project, `read`, `run`, `manage` (and `owner`) cap at `read`, `run` and `manage`. A CI bot that only triggers runs gets `run`. (GitLab group and project access tokens have one role; Grafana's service accounts too; Buildkite and GitHub use scopes.)
- **The CLI keeps a token per (server, org).** (Buildkite's `bk auth login --org` does; gh keeps one per host.)
- **GitHub step-up is a round trip with `prompt=select_account`.** GitHub has no `max_age` or `prompt=login`, so a browser signed in to GitHub is asked only to click. It still defeats a stolen Hod cookie alone. OIDC providers get `prompt=login&max_age=0`, and the callback checks `auth_time`.

Settled while building (2026-11-30):
- **`hod_pat_` tokens** use Hod's one token format (ADR-0013, `hod_auth::token`): `hod_pat_`, 32 random bytes as 43 base62 characters, and the base62 CRC-32 of those characters (58 characters). The checksum lets the server, and secret scanners, turn away a mistyped or made-up token without a lookup. They're stored as SHA-256.
- **One org, a cap, an expiry.** 30 days by default; at most the org's `token_max_days` (365 by default, as GitLab's; GitHub's is 366), set with `PATCH /orgs/{org}`. A cap above what the user's org role allows is refused (400). `last_used_at` is written at most once a minute.
- **Tied to the membership.** `personal_tokens` refers to `org_members` with `ON DELETE CASCADE`, so leaving the org, or a role rule taking the role away, deletes the user's tokens there. A disabled user's tokens stop working. A token sent to another org's routes gets 404, as if the org didn't exist.
- **A server admin joins before minting** (2026-12-07, KIL-260). A server admin may do anything in every org, but a token still needs a membership. On the consent page, a server admin who isn't a member of the org the CLI asked for (or, with no org at all, the server's) gets "Join <org> as owner", above the usual form when they're a member of other orgs; the org's members page offers the same. Joining is `PUT /orgs/{org}/members/{me}` (step-up), so it shows in the members list and the audit log. On a fresh server that is how the first owner gets in without the admin token. (Grafana's server admins add themselves to an org; Gitea's site admins join the Owners team; GitLab refuses some project APIs to an admin who isn't a member.)
- **Routes:** `POST`/`GET /orgs/{org}/tokens` (`?all=true` for owners), `DELETE /orgs/{org}/tokens/{id}` (your own; owners anyone's; a token may revoke itself), `GET /tokens/current`. Revoking announces the token's hash on `hod_access`, so the streams it opened end.
- **`hod login <server>`** (`crates/hod/src/login.rs`):
  1. binds `127.0.0.1` on a random port (RFC 8252);
  2. opens `<server>/cli-login?port=&state=&code_challenge=&name=` (and `org`, `role`, `days` when given), the UI's consent page, which shows what's asked and has Approve and Deny;
  3. Approve posts `POST /orgs/{org}/tokens/cli-codes` (a browser session with step-up), which keeps a `hod_cli_` code for 60 s and answers `http://127.0.0.1:<port>/callback?code=…&state=…`; the host is always the loopback address and the port at least 1024;
  4. the CLI checks the state, trades the code and its PKCE verifier at `POST /tokens/exchange` (no credentials; a wrong verifier uses the code up), and saves the token under its org in `hosts.yaml`.

  `--with-token` stays for headless machines: a `hod_pat_` token is saved for its org (`GET /tokens/current`), any other for every org. Without a terminal, `--web` asks for the browser anyway. There's no device flow (research: device-code phishing). `hod logout` revokes the tokens it saved; `hod token create` runs the same flow and prints the token; `hod token list`/`revoke`.
- **Step-up:** the actions `hod_auth::freshness` marks (secret writes, runners, members, org settings, users, login codes, minting) need a session with `authenticated_at` within 10 minutes when they change something. Otherwise the server answers 401 with `Problem.code = "reauth"`, and the UI sends the user to `/login/<the session's provider>?reauth=1&next=<the page>` (`ui_sessions.provider`; `/login?reauth=1` for sessions without one). A re-sign-in through OIDC that comes back without a recent `auth_time` fails with `reauth_failed`. Sessions from `hod ui` codes and the admin token count from their start, so their re-sign-in is another code or the token. A session from an OIDC sign-in counts from the ID token's `auth_time` when there is one (found in review): a sign-in the provider waved through on an older session of its own doesn't pass for a recent one. Disabling a user ends the streams their sessions and tokens opened.

## 7. Phases

### Phase A1: The authorization core and public projects (done 2026-11-30)

Every API route checks a principal against org and project roles, and public projects can be read without signing in. Sign-in comes in A2, so for now:
- the admin token and its sessions act as server admin;
- users and memberships are managed through the API;
- tests act as users through a store helper that creates a session for one.

Everything that works today keeps working.

- [x] `crates/hod-auth`: roles, `Principal`, `Action`, `required()`, `Grants`, `authorize()`. Wire names in `hod-api`. Workspace and `deny.toml` entries.
- [x] `hod-auth` tests (`cargo mutants -p hod-auth`: 18 caught, 7 unviable, none missed):
  - an insta snapshot of the action × role table, rendered as Markdown and checked against section 3;
  - proptest:
    - a higher role never loses an action;
    - a non-member gets nothing in a private project;
    - anonymous never gets past read;
  - a `cargo mutants -p hod-auth` pass with no surviving mutants in `authorize`.
- [x] Migration `20261130000001_users.sql`:
  - `users`, `identities`, `org_members`, `project_members` (tied to the org membership, so leaving the org drops them), `audit_events`;
  - `orgs.default_project_role`, `projects.public`;
  - `ui_sessions.user_id`: a session is the admin token's (`admin` set, now nullable) or a user's, never both. The constraints are validated in `…02_validate_session_users.sql` and the index built concurrently in `…03_session_users_index.sql`.
- [x] `hod-store`:
  - `Store::project`, `Store::project_by_repo`;
  - `users.rs`, `audit.rs`;
  - the `Visible` filter on project and run lists;
  - sessions carry a user (`SessionOwner`, `live_session`); a disabled user's sessions stop working; the test helper is `TestServer::session_for`;
  - `just sqlx-prepare`.
- [x] `hod-server/src/auth/`:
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
- [x] Tests in `crates/hod-server/tests/it/auth.rs`:
  - every operation in `api/openapi.json`, called without credentials on a private project, answers 401, apart from an explicit list of public ones;
  - a role matrix (owner, member, viewer, viewer with project `manage`, non-member, anonymous) over representative routes, with expected statuses taken from `hod_auth::authorize`;
  - the org's default project role;
  - 404 versus 403;
  - the last owner can't be removed or demoted;
  - audit rows are written;
  - public projects read anonymously (runs, jobs, rows, logs, events, lists), and nothing else. The run page's first-screen data uses the same check; it isn't tested separately.
- [x] Docs: rest-api.md (authentication, the new routes), self-hosting.md (public projects), ARCHITECTURE.md.

### Phase A2: Sign-in (built 2026-11-30)

- [x] `[auth]` config: providers, `server_admins`, `HOD_GITHUB_CLIENT_SECRET`, with config tests.
- [x] `hod-server/src/auth/oidc.rs`: discovery, the JWKS cache, ID token checks (`jsonwebtoken`; OAuth by hand, section 5).
- [x] GitHub sign-in through the App, in `hod-forge/src/github_signin.rs`: the user, their orgs, and teams when a rule needs them.
- [x] Migration: `login_attempts`, `ui_sessions.authenticated_at`, `orgs.role_rule`, `org_members.rule_role`, `users.config_admin`, `runs.actor_user_id`.
- [x] `/login/{provider}` and its callback; users and identities created; sessions regenerated; the role rule applied; config server admins.
- [x] `Actor` gains the forge user ID (`event.proto`), filled in by `hod-forge` (forgejo, github, gitlab); runs linked to users.
- [x] The UI login page lists the providers; "not a member of any org yet" for a user with no roles.
- [x] Tests against a fake OIDC provider (`testing/idp.rs`) and a fake GitHub (`tests/it/sign_in.rs`): sign-in, wrong `nonce`/`aud`/`azp`/signature/key and HS256 refused, the browser binding, key rotation, the rule writing and removing roles, a manual grant surviving the rule, config admins, disabled users, runs linked to users.
- Not done: a Playwright test of sign-in through a provider (A4's), and a live check against a real provider.

### Phase A3: Tokens, `hod login`, step-up (built 2026-11-30)

- [x] `hod_pat_` tokens in `hod-auth` (the format every kind shares, with its checksum and the fuzz target `token_check`) and `hod-store` (`personal_tokens`, `cli_codes`, `orgs.token_max_days`, `ui_sessions.provider`, `login_attempts.reauth`).
- [x] `Principal::Token` and `TokenRole` (the cap), the actions `TokenCreate`, `OwnTokens`, `OrgTokens`, `hod_auth::freshness`; the token routes and the org's maximum lifetime.
- [x] `hod login` through the browser (`crates/hod/src/login.rs`), a token per org in `hosts.yaml`; `hod token create/list/revoke`; `hod logout` revokes.
- [x] Step-up checks on the actions marked in section 3; `reauth` handled by the UI; re-sign-in with `prompt=login&max_age=0` and an `auth_time` check (OIDC), `prompt=select_account` (GitHub); the consent page `/cli-login`.
- [x] Tests: the token cap in the permission table and the role matrix, org scope, expiry, revocation (by owners, by itself, on leaving the org, of open streams), disabled users, the checksum, the loopback flow end to end through the CLI, step-up with a fake provider's `auth_time`.
- Not done: the consent page and a re-sign-in walked through by hand in a browser against a real provider; Playwright coverage is A4's.

### Phase A4: The UI (built 2026-12-02)

The pages for people, tokens, settings and the audit log, and the API they need. Research and prior art: [research/auth-ui.md](research/auth-ui.md).

Decided with the user on 2026-12-02:
- **Invite links** let owners add people who aren't members yet (Linear's and Slack's model). Owners don't get a user directory: on a shared or SaaS server it would list every account. Email invites wait for email.
- **`my_role`** on orgs and projects tells the UI what the caller may do (GitHub's and GitLab's `permissions` field), not per-action answers.
- **Personal tokens live at `/account`:** one list of your tokens across your orgs, the same page for every role. Owners also see everyone's at `/acme/settings/tokens`.
- **The role rule editor tries a rule** against the owner's own latest sign-in claims (Teleport's `tctl sso test`). No one's claims are kept beyond their own session.
- **Hidden or disabled:** pages a caller can never use are hidden; run actions stay visible but disabled, saying which role they need.
- **Disabling users** is a server-admin route and page in A4 (closes the question in section 9).
- **Public projects open signed out** in the UI, as the API already allows.

**Invite links:**
- An owner creates one with a role (`viewer`, `member` or `owner`), a number of uses (1 by default) and a lifetime (7 days by default, 30 at most). Creating, listing and revoking are `OrgMembers` (owner + step-up for changes).
- The secret is a `hod_inv_` token in Hod's format (ADR-0013), stored as SHA-256 and shown once. The link is `/invite#hod_inv_…`: the fragment keeps it out of server and proxy logs and `Referer` headers.
- `/invite` (a new top-level word, joining the reserved list) keeps the token in `sessionStorage`, sends a signed-out visitor through `/login` and back, then calls `POST /invites/accept` with it. A browser session is required; a personal token or the admin token can't accept.
- Accepting gives a manual membership with the invite's role. It never lowers a role the user already has, and turns a rule-only membership into a manual one at the higher role. A disabled user, a used-up, expired or revoked invite are refused alike (`invite_invalid`), so the answer doesn't say which.
- Audit events for creating, revoking and each use (with who used it).
- Store: `org_invites (org_id, id, token_hash, role, max_uses, uses, expires_at, created_by, created_at, revoked_at)`.

**API changes:**
- `Org.my_role` (`viewer`, `member`, `owner`; `owner` for server admins, since they may do what owners may (changed while building); absent for someone without a membership) and `Project.my_role` (the effective `read`, `run` or `manage`, `read` for anyone on a public project), both from `authorize()`'s inputs and a token's cap. `CurrentSession` already says `server_admin`.
- `OrgMember` gains `identities` (`[{provider, login}]`, the provider's configured name), `email`, `last_sign_in_at` (a new `users.last_sign_in_at`, written at sign-in) and `rule_role`. `ProjectMember` gains `identities`.
- `GET /orgs/{org}/audit` takes `actor` (a user ID or `admin`), `action` (repeatable), `target` (a prefix), `after` and `before`. A new index on `(org_id, action, id)`.
- `PATCH /users/{user}` (`disabled`, `server_admin`; server admin + step-up). Disabling yourself, or a config admin (take them out of config instead), is refused.
- `ui_sessions.claims` (jsonb): the claims of the sign-in that made the session, deleted with it. `POST /orgs/{org}/role-rule/try` (`OrgSettings`) takes a rule and answers the role it gives and the claims it saw, from the caller's own session. A session without claims (codes, the admin token) gets a 400 saying to sign in through a provider. GitHub teams are fetched only when some saved rule names `teams`, so trying a first `teams` rule says to sign in again after saving.
- Invite routes: `GET`/`POST /orgs/{org}/invites`, `DELETE /orgs/{org}/invites/{id}`, `POST /invites/accept`.
- Signed-out reads: the UI's org pages no longer need `GET /server` to succeed; the footer shows the version only when it can read it.

**Pages** (all in the Soot and Clay look, compact headers, run actions as today):
- **`/acme/settings`**, a Settings tab in the org header shown to owners, with sections:
  - *General:* the default project role, the token lifetime limit, and the role rule (a CEL editor, checked on save, with "Try with my sign-in" showing your claims and the role they'd give).
  - *Members:* name, identities, role (a select; the last owner's is locked, with the reason), how they got it (manual, or from the rule, with the rule's role shown when a manual grant beats it), last sign-in, Remove (warning that the rule adds a rule-only member back at their next sign-in). Invite links below: create (shows the link once, with copy), list with uses and expiry, revoke.
  - *Tokens:* everyone's personal tokens, with their owner, and Revoke.
  - *Audit log:* the run lists' filter bar (Actor, Action grouped as members, settings, secrets, runners and runs; Target; dates), filters in the URL, one sentence per event ("maya gave alex the owner role"), the details opening below.
- **`/acme/app/settings`**, for `manage`: the Public switch, confirmed in a dialog that says what becomes visible (runs, logs, job files; never secrets, settings or members), and project members picked from the org's members, with the effective role shown beside each (`org default: run`). It's the first tab of the project's tab row (KIL-168).
- **`/account`:** your name and identities, your orgs and roles, and your tokens across all orgs: name, org, role cap, created, expiry (amber under 7 days), last used, Revoke. "New token" asks the name, org (the current one first), role (no higher than yours) and days, then shows the token once. No regenerate: make a new one and revoke the old.
- **`/admin/users`**, for server admins: users with identities, orgs, admin flags and last sign-in; disable, enable, make admin.
- **Read-only callers:** Settings, members and audit are hidden from those who can't open them; a direct URL shows a "not allowed" page naming the role needed. Rerun, Cancel, Run pipeline and `r` are disabled with a tooltip on hover and focus ("Needs the run role on app. Ask an owner of acme."), and ⌘K leaves them out.
- **Signed out on a public project:** the frame with a Sign in button, no org navigation beyond the public projects, no ⌘K actions, run actions hidden. A private project or org sends to `/login`. `/` opens the server's org, not `/login`, so a visitor finds its public projects.
- **Live:** membership and role changes already end open streams (`hod_access`); on reconnect the UI refetches the session and `my_role`, so buttons follow a role change without a reload.

**Checklist:**
- [x] Store: `org_invites`, `users.last_sign_in_at`, `ui_sessions.claims`, the audit index and filters, richer member lists; `just sqlx-prepare` against a private database on the test Postgres, never the dev DB.
- [x] `hod-auth`: invites reuse `OrgMembers`, trying a rule reuses `OrgSettings`, and a new `InviteAccept` needs a signed-in browser session; the permission table snapshot updated.
- [x] Server: `my_role` on orgs and projects, invite routes, `PATCH /users/{user}`, the rule try route, audit filters, `/invite` reserved; `just openapi`, `just ui-types`.
- [x] UI: `my_role` in queries and role helpers (`lib/access.ts`); disabled actions with reasons; the settings, project settings, account and admin pages; `/invite`; signed-out public projects.
- [x] Tests (`tests/it/auth.rs`, `sign_in.rs`): invites (accept, used up, expired, revoked, never lowering a role, disabled users, tokens can't accept), `my_role` for every principal in the role matrix, audit filters, disabling users and its refusals, the rule try route with and without claims.
- [x] Playwright, with the fake OIDC provider (`testing/idp.rs`) configured in `examples/ui_e2e.rs`: sign-in through a provider; an invite link joined by a new user; a token made on `/account`; a viewer's read-only screens (disabled Rerun with its reason, no Settings tab, ⌘K without actions, "not allowed" on a direct URL); a public project signed out, a private one sending to `/login`.
- [x] Docs: rest-api.md (the new routes and fields), docs/content/self-hosting/users.md (invites, the rule tester, disabling users), ui.md (the pages), ARCHITECTURE.md if the layout changes.

As built (2026-12-02):
- **Needs and freshness.** `hod-auth` gained `Need::Anyone` (`ServerInfo`: `GET /server` is public, so the footer's source link reaches signed-out readers), `Need::User` (a user, through a session or a token: not the admin token) and `Freshness::Browser` (no token, any age). `InviteAccept` and `OwnAccount` (`GET /tokens`, your tokens across orgs) are `User` + `Browser`. `Whoami` (`GET /sessions/current`, `GET /tokens/current`) keeps needing a sign-in: those routes used `ServerInfo` for it before.
- **The role rule's tester** reads `ui_sessions.claims`, written after the session is made at sign-in; sessions from codes and the admin token have none (`no_claims`).
- **Reserved names:** `account`, `admin`, `cli-login` and `invite` joined `RESERVED_ORG_NAMES`, and `UI_PAGES` lists the reserved names the UI serves.
- **Signed out:** `/$org` no longer needs `GET /server`; the session, server and runners queries carry `meta.signedOutOk`, so their 401 doesn't send the browser to `/login`. A project page whose project isn't in the (public-only) list sends a signed-out visitor to `/login`.
- **ui_e2e** sets a role rule (`olga` owner, `vic` viewer of acme) and makes `web` public; the fake provider's `POST /next` picks who signs in next.
- Not done: a Playwright step-up round trip (it needs the server's test clock moved and the provider's `auth_time` with it; step-up stays covered by the server tests and `reauth.test.ts`), and Approve on the `hod login` consent page in Playwright (it redirects to the CLI on 127.0.0.1; the page up to Approve is covered since KIL-260). A project manager who isn't an org owner can change the project's own members but can't add one, since only owners list the org's members (follow-up).

## 8. Not in these phases

- **Passwords and local users:** Concourse-style local users from config, with argon2 hashes and no recovery flow, are the likely next phase.
- **Hod teams:** flat, Buildkite-style, when someone needs a group that isn't in their identity provider.
- **Service accounts:** org-owned tokens that outlive a person.
- **Custom roles,** a policy engine (Cedar behind `authorize()`), SCIM and SAML.
- **Postgres row-level security** as a second wall. It would need `FORCE ROW LEVEL SECURITY` or a separate owner role, because the server owns its tables (research, "Not in the first phase").

## 9. Left for the team to settle while building

- Whether `viewer` sees org-level components and runner lists.
- ~~The exact claims a GitHub role rule sees~~ Settled with the user on 2026-11-30: `id`, `login`, `name`, `email`, `orgs` and `org_roles` (active memberships from `/user/memberships/orgs`, `admin` or `member`), and `teams` (`org/slug`). The first plan read orgs from `/user/installations`, which the review found lists an org to an outside collaborator on one of its repositories, so it was changed the same day. Teams are read only when a rule names `teams`. All of these are read at every sign-in.
- ~~Whether disabling a user is a server-admin route, or waits for A4's UI.~~ Decided 2026-12-02: `PATCH /users/{user}` and `/admin/users` in A4.
