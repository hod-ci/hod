# Users, groups and roles: building it in Rust

The second half of the research for KIL-46 (2026-11-30). [auth.md](auth.md) covers what other tools do and the choices to make. This document covers how Kiln would build it: which crates, where the code goes, and the Rust patterns that make a missed permission check hard to write. It assumes auth.md's recommendations (sign-in through forges and OIDC, fixed org and project roles, personal tokens, groups mapped at sign-in), none of which is decided yet.

Crate facts come from crates.io, docs.rs and the crates' sources, read on 2026-11-30. The dependency trees were resolved with `cargo tree` in a scratch project the same day.

## Constraints from Kiln today

- **One crypto library: aws-lc-rs.** `ring` is banned in `deny.toml` (KIL-140). Kiln signs its own OIDC tokens with `aws_lc_rs::signature` (`crates/kiln-server/src/oidc.rs`), not with a JWT crate.
- **reqwest 0.13.5, without a TLS provider** (`rustls-no-provider`). Clients must be made with `kiln_tls::http`, and `clippy.toml`'s `disallowed-methods` enforces it.
- **Licences.** `kiln-api` and `kiln-cel` are Apache-2.0 and shared with the CLI. `kiln-server`, `kiln-store` and `kiln-forge` are AGPL-3.0, and cargo-deny stops anything else from depending on them.
- **The org boundary is a type.** Only `kiln-store` can make an `OrgId`, so "a query without an org doesn't compile" (ADR-0011).
  - Every API handler gets its `OrgId` from one function, `api::org_id(app, name)`, called in 36 places.
  - That function looks the org up and checks nothing about the caller.
- **Authentication is one extractor, `Admin`** (`api.rs`). It accepts the admin bearer token, or a live session cookie with a same-origin check for changes. About 60 handlers take `_: Admin`.
- **Tokens:** `kiln-server/src/tokens.rs` makes 32 random bytes in hex behind a prefix, and stores SHA-256 hashes.
- **Sessions:** `ui_sessions(token_hash, admin, …)`. A session belongs to the admin token that created it, not to a person.
- **Testing:** insta snapshots, proptest, cargo-mutants and fuzzing are all set up (testing-overhaul).

## Libraries

### Signing in

| Need | Crate | Why |
|---|---|---|
| OAuth 2.0 code flow + PKCE (GitHub, GitLab, Forgejo, and the first half of OIDC) | **`oauth2` 5.0.0** with `default-features = false` | Typestate client, PKCE (`PkceCodeChallenge::new_random_sha256`), CSRF state. Without its `reqwest` feature it pulls no HTTP stack and no TLS: it takes any async closure `Fn(HttpRequest) -> Future<Result<HttpResponse, E>>` as the client. A closure over Kiln's own reqwest 0.13 client compiles (checked 2026-11-30). |
| Verifying ID tokens | **`jsonwebtoken` 12.0.0** with `default-features = false, features = ["aws_lc_rs"]` | Signature checks on aws-lc-rs, so no second crypto stack. The `jwk` module has JWK/JWKS types. It doesn't fetch anything, and it's marked "passively-maintained". |
| OIDC discovery, JWKS fetching, nonce, `iss`/`aud`/`exp`/`azp` checks | **written in Kiln**, about 300 lines | `GET {issuer}/.well-known/openid-configuration` and the `jwks_uri`, cached and refetched on an unknown `kid`. Claim checks follow OIDC Core 3.1.3.7. |

**Why not the `openidconnect` crate** (4.1.0, MIT, 2026-10-31), the obvious choice?

- It verifies signatures with RustCrypto (`rsa`, `p256`, `p384`, `ed25519-dalek`), with no aws-lc-rs option. Resolved with `default-features = false`, it brings `rsa` 0.9.10, `p256` 0.14, `ed25519-dalek` 3, `curve25519-dalek` 5 and `rand` 0.8, in a tree of 325 lines.
- `rsa` 0.9 is in RUSTSEC-2023-0071 (Marvin timing attack, patched in 0.10).
  - The advisory is about private-key operations. Verifying signatures uses only the public key, so Kiln is probably not exposed. That's our reading, not the advisory's.
  - `cargo audit` would flag it anyway.
- It doesn't check `azp`, according to its README.
- Its default features pull reqwest 0.12. Kiln is on 0.13.

`openidconnect` saves writing discovery and claim checks, about 300 lines. It costs a second crypto stack and a standing advisory. Since Kiln already hand-rolled its own OIDC issuer, writing the verifying side by hand is consistent. `oauth2` without its HTTP feature, plus `jsonwebtoken` on aws-lc-rs, resolves to just those crates, aws-lc-rs and reqwest 0.13.

**Other crates looked at:**
- **`openid` 0.26** (published 2026-11-29): defaults to native-tls, crypto backend not checked.
- **`jwt-simple`:** BoringSSL or `superboring`, so not aws-lc-rs.
- **`josekit`:** OpenSSL by default, and its aws-lc-rs feature still pulls `rsa` and `k256`.
- **`oidc-jwt-validator`:** last release March 2024.

None fits better.

**GitHub, GitLab and Forgejo sign-in:**
- **GitHub** isn't an OIDC provider for users. Sign-in is the GitHub App's user authorization: the same App Kiln already has (`kiln-forge/src/github.rs` holds its `client_id`), the OAuth web flow, then `GET /user` for the numeric `id` and `login`.
- **GitLab and Forgejo** are OIDC providers as well as OAuth2 ones. They can go through the generic OIDC path, keyed on `(issuer, sub)`, with forge-specific code only for reading groups or teams.

### Sessions and the login framework

- **`axum-login` 0.19.0** (2026-11-21) builds on **`tower-sessions` 0.15.0**, and gives `AuthnBackend`, `AuthzBackend` and route guards. Kiln wouldn't use them:
  - Kiln already has Postgres sessions with the properties it wants: hashed tokens, `__Host-` cookies, `Sec-Fetch-Site` checks, idle and absolute limits.
  - tower-sessions would be a second session concept, and its Postgres store for 0.15 wasn't confirmed.
  - axum-login's permission guards are strings checked per route. A Kiln `Action` enum checked against a resource is stricter (below).
  - axum-login 0.19.0 was published by a different account than earlier releases, which is worth a supply-chain look before anyone adopts it.
- **Kiln extends what it has instead:** `ui_sessions` gets a `user_id`, and the extractor resolves a session to a user.

### Authorization

- **No engine in the first phase.** Fixed roles are a `match` (below). The reasons not to adopt one are in auth.md:
  - Cedar's list filtering is experimental;
  - Casbin has no query planner;
  - OpenFGA and SpiceDB are servers;
  - Oso's library is archived.
- **If custom roles or conditions come later, Cedar** (`cedar-policy` 4.15, Apache-2.0) goes behind the same `authorize` function:
  - Each call passes the entities it needs: the user, their memberships as parents, and the project inside the org.
  - `Validator` checks policies against a schema when they're saved.
- **CEL stays the condition language Kiln users write** (secret release rules, the group-to-role mapping), through `kiln-cel`.

### Tokens

- **Keep the existing format:** a prefix plus 32 random bytes, stored as SHA-256. Personal tokens get `kpat_`.
  - A SHA-256 lookup is enough for 256-bit random tokens. Password hashes (argon2, bcrypt) are there to slow guessing of low-entropy secrets, and nothing guesses 2²⁵⁶. *(Standard practice; not from a source read here.)*
- **GitHub adds a CRC32 checksum** (base62, the last six characters) "so we can … eliminate fake tokens without having to hit our database", and so secret scanners can be sure of a match.
  - Worth adding to every Kiln token at the same time, since the format isn't released yet.
  - Kiln could then join GitHub's secret-scanning partner programme later, as GitHub suggests.

## Where the code goes

```
kiln-api      (Apache)  Role, ProjectRole, Action names in API types; token and member DTOs
kiln-auth     (AGPL, new, pure)  Principal, Role lattice, Action enum, authorize(),
                                 the permission table, claim → role mapping (CEL via kiln-cel),
                                 token format (prefix, checksum, parse)
kiln-store    (AGPL)    users, identities, org_members, project_members, personal_tokens,
                        login_attempts; ui_sessions.user_id; list queries that take a
                        visibility filter
kiln-forge    (AGPL)    per forge: authorize URL, code exchange, "who is this user" and their teams
kiln-server   (AGPL)    auth/ : extractors (Caller), OIDC discovery + JWKS cache, the login
                                routes, the step-up check
                        api/  : handlers call caller.org(…) / caller.project(…) for proofs
```

- **A new `kiln-auth` crate.** This is the core of the design: the code that decides "may X do Y to Z" with no database, HTTP or axum, so it can be tested exhaustively and on its own (proptest, mutants).
  - It follows the pattern of `kiln-cel`, `kiln-log` and `kiln-tls`: small crates with one job.
  - It's AGPL and server-only, because the CLI never authorizes anything. The wire names of roles and actions live in `kiln-api`, which the CLI already uses.
  - Making it a crate also keeps `kiln-server` (13k lines) from growing and recompiling for every authorization change.
- **`kiln-forge` gains sign-in,** because it already holds each forge's client, base URL and App credentials. Generic OIDC isn't forge-specific, so it goes in `kiln-server/src/auth/oidc.rs`, next to Kiln's issuer (`oidc.rs`, which might move to `oidc/issuer.rs`).
- **`kiln-store` adds tables and stays authorization-free:**
  - It stores who has which role, and takes a filter for list queries.
  - It doesn't decide permissions. Store functions take an `OrgId`, as today.

## Rust patterns

### 1. Authentication gives a `Principal`; authorization gives a proof

Two steps, each a type:

```rust
// kiln-auth
pub enum Principal {
    /// The break-glass admin token (KILN_ADMIN_TOKEN): server admin, every org.
    ServerAdmin,
    User { id: UserId, server_admin: bool },
    /// A personal token: acts as its user, capped at the token's role, one org.
    Token { user: UserId, org: OrgId, cap: Role },
}

// kiln-server/src/auth
pub struct Caller { principal: Principal, via: Via /* Bearer | Session */ }
impl FromRequestParts<Arc<App>> for Caller { /* bearer token, else session cookie (+ same-origin on writes) */ }
```

The handler then asks for what it needs, and only gets a value it can use if the check passes:

```rust
async fn cancel_run(State(app): State<Arc<App>>, caller: Caller, ApiPath((org, project, n)): …) -> … {
    let project = caller.project(&app, &org, &project, Action::RunCancel).await?; // 404 / 403
    app.store.cancel_run(project.org(), project.id(), n).await?;
}
```

- `caller.project(...)` does three things:
  1. finds the org and the project;
  2. loads the caller's org and project roles (one query);
  3. calls `kiln_auth::authorize(principal, roles, action)`.
- It returns `ProjectAccess { org: OrgId, id: ProjectId, role }`, whose fields are private, so only the auth module can make one. A handler can't get an `OrgId` for a project without going through it.
- This is the type-state idea Kiln already uses for `OrgId`, one level up. Vaultwarden does the same with Rocket request guards (`OrgHeaders`, `AdminHeaders`, `ManagerHeaders`) that look up the member row and check `membership_type >= Admin`.

### 2. Close the old path with clippy

`api::org_id(app, name)` and `Store::org(name)` are how handlers get an org without a check today. Two ways to close that path:

- **Move them** into `auth/`, private.
- **Add `Store::org` to `clippy.toml`'s `disallowed-methods`**, with `#[allow(clippy::disallowed_methods)]` only inside `auth/`. Kiln already bans `reqwest::Client::new` this way.

Either way, a new handler that forgets to authorize doesn't compile, or fails CI's clippy.

### 3. An exhaustive `Action` enum and the permission table

```rust
pub enum Action { RunRead, RunTrigger, RunCancel, RunRerun, ProjectSettings, SecretWrite,
                  ScheduleWrite, RunnerManage, MemberManage, TokenCreate, … }

pub fn required(action: Action) -> Need {
    match action {               // no `_` arm: a new Action won't compile until it has a rule
        Action::RunRead => Need::Project(ProjectRole::Read),
        Action::RunTrigger | Action::RunCancel | Action::RunRerun => Need::Project(ProjectRole::Run),
        Action::SecretWrite | Action::ScheduleWrite | Action::ProjectSettings => Need::Project(ProjectRole::Manage),
        Action::RunnerManage | Action::MemberManage => Need::Org(Role::Owner),
        …
    }
}
```

- **Roles are ordered** (`#[derive(PartialOrd, Ord)]`), so "highest grant wins" is `max()`, and a check is `have >= need`.
  - A member's effective project role is `max(org default for members, direct project role, mapped role)`.
  - A token's role is `min(user's role, token cap)`.
- **The table is data,** so it can be:
  - **snapshotted** (insta) as a Markdown table of action × role, which is also the user documentation, like GitLab's permissions page;
  - **property-tested:**
    - raising a role never removes an action (monotonicity);
    - a token never exceeds its user;
    - a non-member of an org gets nothing in it.

### 4. Lists filter in SQL, not after

"Runs I can see" must filter in the query, or pagination and counts break. Store list functions take a filter that the auth module builds:

```rust
pub enum Visible { All, Projects(Vec<ProjectId>) /* or a member's user id for a join */ }
```

- `Visible::All` is for org owners, server admins, and org-wide `read` defaults.
- Otherwise it's a join on `project_members` and the member's default. Grafana and Buildkite filter by team and pipeline access the same way.
- The event stream checks each topic subscription the same way (ui.md, section 4).

### 5. 404 or 403

- A caller who can't read a project gets **404**, as if it didn't exist. GitHub does this for private repositories.
- A caller who can read it but not do the action gets **403**, with a problem body naming the role needed (`"needs the run role on acme/app"`).
- The order is fixed in `caller.project`: read first, then the action.

### 6. No permission cache at first

- **One query per request** loads the session, the user, the org membership and the project role. It's a few index lookups.
- **Revocation takes effect on the next request.** Woodpecker caches forge permissions for up to an hour, and Kiln shouldn't.
- **A per-process cache can come later,** with a short TTL and invalidation over the existing `pg_notify` wake-ups, if profiling asks for it.

### 7. Sign-in state lives in Postgres

- **The pending attempt** (OAuth state, PKCE verifier, OIDC nonce, return path) is a `login_attempts` row: keyed by a hash of the state, used once, 10 minutes long.
  - Any server can finish the callback, which matters for multi-server (milestone 4).
  - Nothing secret sits in a cookie.
- **On success:**
  - find or create the user by `(issuer, subject)`;
  - apply the mapping rule;
  - create a new session row, so the session ID changes at login (OWASP).
- **The forge's access token is dropped** after `GET /user` and the teams call.

### 8. Step-up re-authentication

- **Sessions record `authenticated_at`.** Sensitive actions require it to be under 10 minutes old, otherwise 401 with `reauth` and the UI sends the user through sign-in again (OIDC `max_age=0` / `prompt=login`). The sensitive actions:
  - creating runner registration tokens;
  - writing secrets;
  - minting personal tokens;
  - changing members.
- **This is CircleCI's 2023 lesson in code:** a stolen session cookie alone shouldn't be able to mint long-lived credentials.

### 9. CLI login

- **`kiln login <server>`:**
  1. binds `127.0.0.1:0`;
  2. opens `<server>/login?cli_port=…&code_challenge=…`, a PKCE challenge Kiln itself checks;
  3. the server signs the user in through the provider, then redirects to the loopback with a one-time code;
  4. the CLI trades the code and verifier for a `kpat_` token with an expiry, saved in `hosts.yaml` as today.
- **This is RFC 8252:** a loopback IP literal, not `localhost`, and the port opened only for the request. `argocd login --sso` and `gh` do much the same.
- **Pasting a token stays** for headless machines.

### 10. Testing that every route checks

- **Every route refuses anonymous callers.**
  - A test walks `api/openapi.json` (already generated by utoipa) and calls every operation without credentials, expecting 401.
  - The routes meant to be public (`healthz`, `readyz`, login, webhooks with their own signatures, OIDC discovery) are listed in the test. Anything else that answers fails it.
- **A role matrix test:**
  - For a sample of operations, sign in as owner, member, viewer, non-member, a capped token and a token for another org.
  - Assert the status against `kiln_auth::required`, so the table and the handlers can't drift apart.
- **cargo-mutants on `kiln-auth`:** a surviving mutant in `authorize` is a missing test.
- **Fuzzing:** the token parser (prefix and checksum) and the claim-mapping input get a fuzz target, like `proto_decode`.

## Not in the first phase

- **Postgres row-level security** as a second wall behind `OrgId`. What it would take, from the PostgreSQL docs (checked 2026-11-30):
  - **Kiln's role would bypass it as things stand.** "Table owners normally bypass row security as well", and "superusers and roles with the `BYPASSRLS` attribute always bypass" it. The server runs its own migrations on its own pool (`Store::migrate`), so its role owns every table.
    - Either each table gets `ALTER TABLE … FORCE ROW LEVEL SECURITY` ("policies will be applied when the user is the table owner"),
    - or migrations run as a separate owner role and the server connects as one without ownership.
  - **The org must be set per transaction.** With `set_config('kiln.org', …, true)`, "the new value will only apply during the current transaction". With `false` it lasts "for the rest of the current session", which on a pooled connection reaches the next user of that connection. *(That last step is our inference, not stated in the docs. `Store::migrate` already `detach()`es its connection so its session `SET`s don't go back to the pool.)*
    - So every org-scoped query would have to run inside a transaction.
    - `SET LOCAL` outside a transaction "emits a warning and otherwise has no effect". The docs say this of `SET LOCAL`, and we assume `set_config(…, true)` behaves the same.
  - **Policies read the setting** with `current_setting('kiln.org', true)`, which returns NULL when it's unset ("missing_ok"), so an unset org sees no rows instead of an error.
  - **Performance:** a policy "will be evaluated for each row prior to any conditions or functions coming from the user's query". Only `leakproof` functions can be pushed ahead of it. Policies that look only at the current row are "the simplest and best-performing case", and `org_id = current_setting(…)::uuid` is one.
  - **Foreign keys skip it:** "referential integrity checks … always bypass row security".
  - **The server's own cross-org loops** (advance, schedules, sweeps) would need a `BYPASSRLS` role or a separate pool.

  `OrgId` already makes a query without an org a compile error, so RLS would guard against bugs inside `kiln-store`'s SQL, not in handlers. It's worth revisiting for the SaaS. (The AWS article on multi-tenant RLS didn't render, so its pooling advice isn't included.)
- **Audit log** (`audit_events`: who, what, when, from where). Cheap to add with the `Caller` in hand. It could come in the same phase if wanted.
- **SCIM, SAML, Kiln teams, custom roles, service accounts:** see auth.md.

## Sources

- **Sign-in crates:**
  - [`oauth2`](https://docs.rs/oauth2/latest/oauth2/)
  - [`jsonwebtoken`](https://docs.rs/jsonwebtoken/latest/jsonwebtoken/) and [its Cargo.toml](https://docs.rs/crate/jsonwebtoken/latest/source/Cargo.toml)
  - [`openidconnect`](https://docs.rs/openidconnect/latest/openidconnect/), [its Cargo.toml](https://docs.rs/crate/openidconnect/latest/source/Cargo.toml) and [its repository](https://github.com/ramosbugs/openidconnect-rs)
  - [RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html)
- **Session crates:** [`axum-login`](https://docs.rs/axum-login/latest/axum_login/), [`tower-sessions`](https://crates.io/api/v1/crates/tower-sessions).
- **Other crates:** [`openid`](https://crates.io/api/v1/crates/openid), [`jwt-simple`](https://docs.rs/crate/jwt-simple/latest/source/Cargo.toml), [`josekit`](https://crates.io/api/v1/crates/josekit), [`oidc-jwt-validator`](https://crates.io/api/v1/crates/oidc-jwt-validator).
- **Prior art:**
  - [Vaultwarden `auth.rs`](https://github.com/dani-garcia/vaultwarden/blob/main/src/auth.rs)
  - [Meilisearch API keys](https://www.meilisearch.com/docs/content/reference/api/keys)
  - [GitHub's token formats](https://github.blog/engineering/platform-security/behind-githubs-new-authentication-token-formats/)
  - [cedar-agent](https://github.com/permitio/cedar-agent)
- **Postgres:** [row security policies](https://www.postgresql.org/docs/current/ddl-rowsecurity.html), [ALTER TABLE](https://www.postgresql.org/docs/current/sql-altertable.html), [set_config](https://www.postgresql.org/docs/current/functions-admin.html), [SET](https://www.postgresql.org/docs/current/sql-set.html).
- **Standards and guidance:** [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252), [OIDC Core](https://openid.net/specs/openid-connect-core-1_0.html), [OWASP Session Management](https://cheatsheetseries.owasp.org/cheatsheets/Session_Management_Cheat_Sheet.html).
