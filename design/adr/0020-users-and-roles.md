# 0020. Users sign in through their provider, and Kiln's own roles decide access

**Status:** Accepted · **Date:** 2026-11-30

## Context
One admin token (`KILN_ADMIN_TOKEN`) authorizes every API route in every org, and nothing checks that a caller belongs to the org in the path ([ADR-0011](0011-multi-org.md)). Teams need accounts, and a SaaS needs org isolation for people as well as runners. The research is in [design/research/auth.md](../research/auth.md) and [design/research/auth-implementation.md](../research/auth-implementation.md). It found:

- **CI tools converge on a few patterns:**
  - one account per person, with a role per org;
  - a short, fixed, cumulative ladder of roles;
  - "can run" kept apart from "can change";
  - identity-provider groups mapped to roles at sign-in.

  Custom roles and nested teams are paid add-ons or code-host features.
- **The incidents point the same way:**
  - accounts merged by email were taken over (nOAuth);
  - renamed logins were claimed by others;
  - password resets went to unverified addresses (GitLab CVE-2023-7028);
  - stored forge OAuth tokens were stolen (Heroku and Travis CI, 2022);
  - a stolen session cookie minted production tokens (CircleCI, 2023).
- **Policy engines don't fit yet:**
  - Zanzibar-style servers (OpenFGA, SpiceDB) would be a second stateful service beside Postgres;
  - Cedar's list filtering is experimental;
  - Casbin has no query planner;
  - Oso's library is archived.

## Decision
- **People are server-wide users, keyed on `(issuer, subject)`.** Email and login are only displayed.
- **Sign-in through OIDC providers and Kiln's GitHub App. Kiln stores no passwords.** The provider's access token is used at sign-in, then dropped. `KILN_ADMIN_TOKEN` stays as the break-glass server admin.
- **Kiln's own roles:**
  - server `admin`;
  - org `owner > member > viewer`;
  - project `manage > run > read`, with an org default for members.

  The highest grant wins. An optional per-org CEL rule maps sign-in claims to org roles at each sign-in.
- **Personal tokens** are scoped to one org, capped at the user's role and at their own role (`read < run < manage < owner`), and always expire. They act without step-up re-authentication, as GitHub's tokens skip sudo mode; only a browser session signed in under 10 minutes ago mints one, so a stolen session cookie alone can't (the CircleCI lesson).
- **Authorization is one hand-written function** in a pure `kiln-auth` crate, `authorize(principal, grants, action)`, over an exhaustive `Action` enum. Handlers get an org or project only through a proof value that function's checks produce, so a missing check doesn't compile.
- **Public projects** are opt-in: anonymous visitors may read their runs, logs and files.

## Consequences
- **Upsides:**
  - Org isolation holds for people as it already does for runners.
  - A leaked token is limited to one org, one role and a lifetime.
  - Adding an action forces a decision about who may do it.
- **Costs:**
  - Every install that wants more than the admin token needs an OIDC provider or the GitHub App. Small or air-gapped installs without one wait for local users from config (a later phase), or run a small provider such as Dex, Authelia or Kanidm.
  - Groups exist only in the identity provider until Kiln has teams.
- **Cedar can later sit behind `authorize()`** if custom roles or conditions are needed. The proofs and the call sites stay the same.
