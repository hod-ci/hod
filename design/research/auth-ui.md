# Research: the auth UI (phase A4)

Written 2026-12-02 for phase A4 of [auth.md](../auth.md): the pages for org members, project members and visibility, personal tokens and the audit log, plus Playwright coverage for sign-in and a viewer's read-only screens. A1 to A3 built the API. This looks at what the UI needs that the API doesn't give yet, and at what other tools do.

## 1. What exists today

- **Pages:** `/login` (providers, the admin token, codes), `/cli-login` (the consent page for `kiln login`), "not a member of any org yet" at `/`, and the org and project pages. There's no settings page of any kind.
- **The UI doesn't know the caller's role.** It reads `GET /sessions/current` (the user, `server_admin`, and `orgs: [{org, role}]`), but nothing about project roles. A viewer sees Rerun, Cancel and "Run pipeline", and gets a 403 when they press them.
- **Public projects can't be opened signed out.** `/$org` loads `GET /server` first, which needs a signed-in caller, so an anonymous visitor goes to `/login`. The API and the run page's first-screen data already allow anonymous reads of public projects (A1).
- **API routes A4 builds on:**

  | Route | Who | What it lacks for a page |
  |---|---|---|
  | `GET /orgs/{org}/members` | owner | login, provider, email, last sign-in, the rule's role beside a manual one |
  | `PUT/DELETE /orgs/{org}/members/{user}` | owner + step-up | needs a user ID. Owners can't look users up: `GET /users` is server admin only |
  | `GET/PUT/DELETE …/projects/{p}/members/{user}` | project manage | the same user-ID problem |
  | `GET/PATCH /orgs/{org}` | owner | – |
  | `PATCH …/projects/{p}` (`public`) | project manage | – |
  | `GET/POST/DELETE /orgs/{org}/tokens` | own; `?all=true` owner | – |
  | `GET /orgs/{org}/audit` | owner | filters (actor, action, target, time); only `limit` and `cursor` |
  | `GET/POST /users` | server admin | no route to disable a user (auth.md, section 9) |

## 2. Adding someone who isn't a member yet

The biggest gap. "Granting a role is the invitation" (decided 2026-11-30): the person signs in, gets an account with no access, and an owner gives them a role. But an owner has no way to find that account, since listing users is a server-admin route, and the person has to be told to sign in first.

| Tool | How someone joins an org |
|---|---|
| GitHub | invite by username or email; the invitee accepts |
| Buildkite | invite by email with a role and teams; with SSO the invite says SSO is required |
| Sentry | invite by email; join requests that owners approve; self-hosted can turn emails off and share the link instead |
| Linear, Slack, Discord | invite links an admin can make, turn off or reset |
| Grafana | org admins add an existing user by login or email (anyone who signed in once); OAuth role mapping can set the role |
| GitLab | add an existing user by name, or invite by email |
| Woodpecker, Drone | no members of their own: repository access comes from the forge |
| Concourse, Argo CD | config only (team auth, RBAC config map); no UI |

Options for Kiln:
- **A. Owners search users.** Grafana's and GitLab's model. Simple, but every owner can list every account on the server, which is fine on one company's server and wrong for SaaS (ADR-0011: per-org data in one server).
- **B. Invite links.** An owner makes a link carrying a role (and maybe projects), single-use or for N people, expiring in 7 days. Whoever opens it signs in through any provider and joins with that role. Needs no email sending (Kiln has none) and no user directory. It's a bearer secret, so: a `kiln_inv_` token in Kiln's format, step-up to create, shown once, audited, revocable, listed with who used it.
- **C. Grant by identity before sign-in.** `github:octocat` is resolved to the numeric ID at grant time (as `[auth] server_admins` names people by stable ID), so the grant waits for that identity. Works for GitHub only: an OIDC subject isn't something an owner knows, and email is unsafe as a key (nOAuth, research/auth.md).
- **D. Keep it as it is, and show the user ID** on the "not a member yet" page for them to send to an owner. Clumsy but needs nothing new.

**Recommendation: B, with C for GitHub logins later if asked for.** The role rule already covers the big case (whole IdP groups). Invite links cover one-off people without a directory or email. Members who already belong to the org are picked from the org's own member list (project members are always org members).

## 3. Telling the UI what the caller may do

| Tool | How the UI learns permissions |
|---|---|
| GitHub REST | each repository carries `permissions: {admin, maintain, push, triage, pull}` for the caller |
| GitLab REST | a project carries `permissions: {project_access, group_access}` |
| Buildkite GraphQL | per-action `{allowed, code, message}` objects (for example on a pipeline), so the UI can show why |
| Argo CD | `can-i` endpoint per action; a long-open request asks to show the effective roles in "User Info" |

Options:
- **A. A role on each object:** `my_role` on `Project` (`read`/`run`/`manage`) and on `Org` (`viewer`/`member`/`owner`, or admin), computed by the same `authorize()`. The UI maps actions to roles with the permission table it already shares through `kiln-api`. Small, and covers every page.
- **B. Per-action answers:** `can: {RunTrigger: true, ProjectSettings: false, …}` or Buildkite's objects with a reason. More exact (step-up, token caps), but bigger responses and a second copy of the table on the wire.
- **C. Nothing:** show every button and handle 403. What the UI does now.

**Recommendation: A.** The roles are ordered, so one field is enough, and the 403 body already names the role needed for the rare miss.

**Hidden or disabled** (the rule in Smashing Magazine's and UX Tigers' guides: hide what this user can never use, disable with a reason what they could use with a different role):
- Settings, Members, Audit and token-admin pages are **hidden** from those who can't open them (GitHub and GitLab hide settings tabs).
- Run actions (Rerun, Cancel, Run pipeline, `r`, ⌘K actions) stay **visible but disabled**, with a tooltip on focus and hover: "Needs the run role on app. Ask an owner of acme." ⌘K leaves them out of results.

## 4. Where the pages go

Constraints already decided: org pages live at `/acme` with a short reserved list of top-level words, app pages nest under namespace words such as `/account/…` and `/admin/…`, and org tabs show only pages that exist (url-and-domain-layout, 2026-12-02). `/acme/runs` set the precedent that an org page can shadow a project of the same name.

| Tool | Org settings | Personal tokens |
|---|---|---|
| GitHub | `/organizations/acme/settings/…`, people at `/orgs/acme/people` | account settings, one list |
| Buildkite | `/organizations/acme/settings`, users, teams, audit log | personal settings, each token picks orgs |
| GitLab | group Settings > Members; Secure > Audit events | user settings, one list |
| Grafana | Administration > Users and access | per service account |

Proposed:
- `/acme/settings` with sections **General** (default project role, token lifetime, the role rule), **Members** (with invite links), **Tokens** (everyone's, for owners) and **Audit log**. One "Settings" tab in the org header, shown to owners. A project named `settings` is then reachable only by its runs' paths, as `runs` is.
- `/acme/app/settings`: visibility and project members, for `manage`. It is the first tab of the project tab row (KIL-168).
- `/account`: your name and linked identities, your orgs and roles, and **your tokens across all orgs** with "New token" (an org picker, defaulting to the current org). GitHub, GitLab and Buildkite all put personal tokens in personal settings.
- `/admin/users`: server admins list users, make admins, and **disable or enable** them (closes auth.md section 9's open question: a route, not just `Store::set_user_disabled`).

## 5. The pages

**Members** (`/acme/settings/members`): a table of name, login and provider (`github · octocat`, `okta`), role, how they got it (manual, or "from the rule" with the rule's role shown when a manual grant beats it), and last sign-in. The role is a select. A member who has only a rule role gets a warning on removal: the rule adds them again at their next sign-in (Grafana has the same trap with `role_attribute_path`, and offers `skip_org_role_sync`). The last owner's select is locked, with the reason. Changes need step-up, which the UI already handles (`reauth`).

Needs from the API: `login`, `provider`, `email` and `last_sign_in_at` on members (a new `users.last_sign_in_at`, written at sign-in), and `rule_role`.

**The role rule** (in General): a CEL text area, checked when saved (already). Teleport's `tctl sso test` shows, after a test sign-in, the claims the provider sent and the roles they map to; Grafana has nothing and people debug through logs. Options: plain editor with examples; **"Try it with your sign-in"**, which runs the rule against the claims from the owner's own latest sign-in (kept on their session row, deleted with it, shown only to them) and shows the role it would give; or storing every member's claims to preview who would change, which keeps more personal data than Kiln needs. Recommendation: the second.

**Tokens:** a list with name, role cap, org, created, expires (amber under 7 days), last used, and Revoke. "New token" asks name, org, role (no higher than yours), days (30, at most the org's limit), then shows the token once with a copy button, as GitHub and GitLab do. No regenerate: make a new one and revoke the old. Owners' view adds the owner column. Expiry reminders by email wait for email.

**Audit log:** GitHub's org log is a search box with qualifiers (`actor:`, `action:`, `created:`) and no free text; GitLab's has a member filter and a date range of at most 30 days. Kiln's run lists already have a filter bar whose filters live in the URL, so the same bar: Actor, Action (grouped: members, settings, secrets, runners, runs), Target text, and a date range, filtered on the server. Each row is a sentence ("maya gave alex the owner role in acme", "maya made app public") with the time; the details JSON opens below. Needs `actor`, `action`, `target`, `before`/`after` query parameters and an index on `(org_id, action, id)`.

**Project settings:** a Public switch with a plain statement of what becomes visible (runs, logs, job files; never secrets, settings or members), confirmed in a dialog. Project members: people from the org, a role, and the effective role shown beside it (`org default: run`), since a direct `read` below the default changes nothing.

**Signed out on a public project:** the frame without the org's navigation, a "Sign in" button in the top bar, no ⌘K actions, and run actions hidden (they can never work signed out). `/$org` stops requiring `GET /server` to succeed.

## 6. Tests

- Playwright signs in through the fake OIDC provider (`kiln_server::testing::idp`), served by `examples/ui_e2e.rs` as a configured provider: sign-in, a step-up round trip on a member change, and the consent page of `kiln login`.
- A viewer's screens: Rerun disabled with its reason, no Settings tab, ⌘K without actions, a direct URL to settings gives the "not allowed" page.
- Signed out: a public project's run page opens; a private one sends to `/login`.
- Invite links: create, join through the fake provider, used up, expired.

## 7. Choices for the user

1. Adding people who haven't signed in: invite links (recommended), owners search users, GitHub-login pre-grants, or as is.
2. How the UI knows roles: `my_role` on orgs and projects (recommended), per-action answers, or nothing.
3. Read-only controls: hide pages, disable actions with a reason (recommended); or hide everything.
4. Where personal tokens live: `/account` across orgs (recommended), or per org under settings.
5. The role rule editor: try it against your own latest claims (recommended), plain editor, or store everyone's claims.
6. Disabling users: an admin route and `/admin/users` in A4 (recommended), or later.
7. Anonymous viewing of public projects in the UI: in A4 (recommended; the API already allows it).

## 8. Decided

With the user on 2026-12-02:
- Choice 1: **invite links** for people who aren't members yet.
- Choice 2: **`my_role`** on orgs and projects.
- Choice 5: **the role rule editor** tries the rule against the owner's own latest sign-in claims, kept on their session.

Still open: 4 (where tokens live). Assumed unless the user says otherwise: 3 (hide pages, disable actions with a reason), 6 and 7 (both in A4).

## Sources

- Buildkite: [invitations API](https://buildkite.com/docs/apis/rest-api/organizations/invitations), [SSO](https://buildkite.com/docs/platform/sso), [invites before joining with SSO](https://buildkite.com/changelog/50-upgrades-to-single-sign-on-support), [permissions](https://buildkite.com/docs/team-management/permissions).
- Grafana: [managing org users](https://grafana.com/docs/grafana/latest/administration/user-management/manage-org-users/), [adding users to orgs](https://grafana.com/docs/grafana/latest/administration/user-management/server-user-management/add-remove-user-to-org/), [OAuth users and orgs](https://community.grafana.com/t/assign-existing-user-from-oauth-to-org/12585).
- Sentry: [invites without email](https://forum.sentry.io/t/disable-email-invites/13287), [rethinking invitations](https://blog.sentry.io/how-we-grew-sentrys-monthly-active-users-by-rethinking-invitations/), [add a member API](https://docs.sentry.io/api/organizations/add-a-member-to-an-organization).
- GitHub: [org audit log search](https://docs.github.com/en/enterprise-server@3.21/organizations/keeping-your-organization-secure/managing-security-settings-for-your-organization/reviewing-the-audit-log-for-your-organization), [personal access tokens](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens), [expiry and revocation](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/token-expiration-and-revocation), [PAT policies](https://github.blog/changelog/2024-10-18-new-pat-rotation-policies-preview-and-optional-expiration-for-fine-grained-pats/).
- GitLab: [audit events](https://docs.gitlab.com/user/compliance/audit_events), [instance audit events](https://docs.gitlab.com/administration/audit_event_reports).
- Teleport: [OIDC and `tctl sso test`](https://goteleport.com/docs/zero-trust-access/sso/integrate-idp/oidc/).
- Argo CD: [request to show effective roles in User Info](https://issues.redhat.com/browse/RFE-6298).
- Hidden or disabled: [Smashing Magazine](https://smashingmagazine.com/2024/05/hidden-vs-disabled-ux/), [UX Tigers](https://www.uxtigers.com/post/inactive-buttons).
