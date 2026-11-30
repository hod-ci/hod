# Users, groups and roles: prior art for Kiln

Research for KIL-46 (users, org memberships and org-scoped tokens), started 2026-11-30. How to build it in Rust (crates, crate split, patterns) is in [auth-implementation.md](auth-implementation.md). It covers how twelve CI systems and self-hosted tools model people, groups, roles and tokens, the authorization engines a Rust server could use, and the identity incidents that should shape Kiln's design. **Decided 2026-11-30:** see "Decisions" at the end; the open choices are kept above them for the record. Kiln's current design is in [ADR-0011](../adr/0011-multi-org.md) (multi-org), [rest-api.md](../design/rest-api.md) (section 7, browser sessions), [cli.md](../design/cli.md) (`kiln login`) and ARCHITECTURE.md (Security model, Identity).

Claims come from vendor docs read on 2026-11-30, unless marked otherwise. A claim marked *(not checked)* comes from general knowledge and needs a source before a design relies on it.

## Kiln today

- **One admin token** (`KILN_ADMIN_TOKEN`, at least 32 characters) authorizes every API route in every org. The server keeps only its SHA-256 hash and compares in constant time (`crates/kiln-server/src/auth.rs`).
- **Browser sessions** (UI phase 3) are `HttpOnly` cookies. `kiln ui` creates them with a one-time code, or you paste the admin token on `/login`. A session lasts 7 days idle or 30 days at most. Each session records which admin token signed it in, so rotating the token ends them all. Cross-site writes are refused through `Sec-Fetch-Site`/`Origin` checks (`ui_sessions` and `ui_login_codes`, migration `20261129000005`).
- **The CLI** saves the server URL and a pasted token in `~/.config/kiln/hosts.yaml` (mode 0600). `KILN_TOKEN` takes precedence. Browser login "waits for the server to support OAuth" (cli.md).
- **Machine credentials are already scoped to one org:**
  - runner registration and access tokens (`kreg_`, `kacc_`);
  - job tokens (`kjob_`);
  - push tokens (`kpush_`).

  They are all opaque, hashed and prefixed ([ADR-0013](../adr/0013-runner-identity-and-job-tokens.md)).
- **A run's actor is a string:** `ir::Actor { login }`.
  - Forge events record the forge username.
  - Manual triggers record `"admin"` and schedules record `"schedule"`.
  - No forge user ID is kept, and nothing links a login to a person.
- **No approvals, protected refs or fork runs yet.** Fork pull requests are dropped "until they can be approved" (forges.md). Secret release rules are CEL over the event (`event.is_default_branch`), not over who triggered the run.
- **ADR-0011:** users are admin-created by default. Signup, billing and quotas go behind traits that a private `kiln-cloud` crate implements later.

## The questions

1. Who are users, and how do they sign in: passwords, forge OAuth, generic OIDC/SAML?
2. Where do permissions come from: Kiln's own roles, the forge's repository permissions, or the IdP's groups?
3. What are the roles, and at what scopes: server, org, project?
4. Are groups (teams) needed now, and can they nest?
5. What tokens do people and automation get, and how are they scoped and expired?
6. How does a fresh install get its first admin?
7. How does the CLI log in?
8. How are permissions checked in code: hand-written, or with a policy engine?

## Prior art, tool by tool

### GitHub (Actions)

- **Org roles:** Owner, Member, Moderator, Billing manager, Security manager, App manager, and **CI/CD admin**. CI/CD admin "grants admin access to manage Actions policies, runners, runner groups, hosted compute network configurations, secrets, variables, and usage metrics for an organization". It sits beside owner rather than below it. GitHub recommends "no less than two" owners.
- **Repository roles:** Read, Triage, Write, Maintain, Admin. For Actions:
  - viewing runs and logs needs Read;
  - "Create, edit, run, re-run, and cancel GitHub Actions workflows" needs Write;
  - creating, updating and deleting repository **secrets also needs only Write**;
  - configuring environments needs Admin.
- **Base permissions:** org members get a default role on every repository ("Read" by default, or none). A higher role granted on a repository overrides it.
- **Custom roles** are Enterprise Cloud only. A custom repository role is a base role plus added permissions. Custom org roles are capped at 20 per org.
- **Teams** nest: "Child teams inherit the parent's access permissions." Team maintainers manage membership. Team sync with an IdP is Enterprise Cloud only:
  - up to five IdP groups per team, of up to 5,000 members each;
  - parent teams can't be synced;
  - once a team is synced, its membership changes only in the IdP.
- **Environments:**
  - required reviewers: "up to 6 people or teams", and one approval is enough;
  - "prevent self-review" stops a user approving a run they triggered;
  - branch and tag rules, a wait timer, and an "allow administrators to bypass" checkbox.
- **Fine-grained PATs:**
  - "limited to access resources owned by a single user or organization", and optionally to chosen repositories;
  - a read or write level per permission;
  - org owners can require approval before a token works;
  - expiry is optional, with a 30-day default, unless the org sets a maximum lifetime;
  - 50 per user. GitHub recommends Apps for long-lived integrations.

### GitLab

- **Roles:** Minimal Access, Guest, Planner (17.7), Reporter, Security Manager (beta, 18.11), Developer, Maintainer, Owner. They are cumulative and "ordered from the fewest permissions to the most".
- **Minimum role for CI/CD actions:**

  | Action | Minimum role |
  |---|---|
  | View pipelines, logs, artifacts | Guest (anyone, on a public project) |
  | Run, rerun or retry a pipeline or job | Developer (Maintainer on a protected branch) |
  | Cancel jobs | Maintainer |
  | Pipeline schedules | Maintainer (Developers only on branches they can merge to) |
  | Delete job logs and artifacts | Maintainer |
  | Manage CI/CD variables | Owner |
  | Manage runners | Owner |
  | Manage protected environments | Owner |
  | Delete pipelines | Owner |

- **Inheritance:** members of a group are members of its subgroups and projects. "Users always retain the permissions for their highest role", so a lower direct role doesn't remove a higher inherited one.
- **Protected environments:** "allowed to deploy" can be a role, users or invited groups, with approval rules. With rules on both a project and its group, a deployer must pass both.
- **A job runs with the triggering user's permissions.** For example, a schedule run by hand "executes with the triggering user's permissions instead of the schedule owner's". Developers may act only on jobs they triggered on unprotected branches.
- **Custom roles** (Ultimate) start from a base role and only add permissions, up to 10 per instance or top-level group. Custom admin roles exist on self-managed.
- **Project and group access tokens** are bot users with a role and scopes. Expiry defaults to 365 days and can't exceed it unless the admin raises the cap. A token can't create other tokens.
- **SAML group sync** (Premium) maps an IdP group to a role in a GitLab group. If several groups match, the user gets the highest role. Users not in a mapped group are removed, except the last Owner.

### Buildkite

- **Org level:** an admin "manages all teams and resource permissions", plus settings, integrations and audit logs. Everyone else gets access only through teams.
- **Teams:**
  - two roles: maintainer, and member who "can use the team's resources but cannot manage the team";
  - enabling teams creates an "Everyone" team, and before that, everyone can see everything;
  - no nesting, and up to 250 teams per org;
  - per-team toggles for what members may create (pipelines, test suites, registries).
- **Pipeline access, per team:**
  - **Read Only:** view builds.
  - **Build & Read:** also create and rebuild builds, cancel, and retry or reprioritize jobs.
  - **Full Access:** also edit settings, archive or delete the pipeline, and grant access to other teams.

  The creator of a pipeline gets Full Access. With several teams, the highest level wins. Lowering your own access can lock you out of managing it.
- **Enterprise org toggles:** who may create or delete pipelines, change visibility, manage notification services, manage agent registration tokens, and stop agents.
- **Block steps:** unblocking needs write access to the pipeline, or membership of one of the step's `allowed_teams`. `allowed_teams` both narrows (writers outside the teams can't unblock) and widens (a read-only team member can).
- **API tokens:**
  - they belong to users, and each token reaches one org;
  - per-feature scopes (`read_builds`, `write_secrets`, …), with Read only, Read + Write and Full Access presets;
  - expiry defaults to **7 days**, and an IP allowlist is available on Enterprise;
  - an org admin can cut a token's access to the org, and removing a user from the org blocks their tokens.
- **SSO:**
  - Okta, GitHub, Google, OneLogin, Entra and custom SAML;
  - JIT provisioning;
  - IdP groups sync to teams through a SAML `teams` attribute holding team UUIDs;
  - SCIM for deprovisioning only;
  - sessions by default never expire, and can be set from 6 hours to 1 year.

### Concourse

- **Teams are the unit of ownership:** "a conceptual owner and a separate namespace, tied to an authorization config".
- **Five ordered roles:**
  - **Admin:** owners of the `main` team; can do anything on any team.
  - **Owner:** `set-team`, rename or destroy the team.
  - **Member:** `set-pipeline`, `fly execute`, `fly intercept` into containers, and pipeline management.
  - **Pipeline-operator:** trigger, abort and rerun builds, pause, pin resources. It "cannot update pipeline configurations".
  - **Viewer:** read only.
- **Customizable:** `--config-rbac` moves individual actions to another role, for example aborting a build up to member.
- **Roles are granted per team** to users and groups from the auth providers: local users, GitHub, GitLab, Gitea, Bitbucket, LDAP, Microsoft, generic OIDC, OAuth and SAML. Each team's config is checked against the user at login.
- **Bootstrap:** `CONCOURSE_ADD_LOCAL_USER=user:pass` and `CONCOURSE_MAIN_TEAM_LOCAL_USER`, or the main team's other auth flags, applied whenever the web node starts.

### Woodpecker and Drone (forge-derived permissions)

- **Woodpecker trusts the forge:** it "uses what the forge reports" about repository access. It caches a user's permissions **for up to an hour**, and drops the user to read access when fetching fails.
- **Permission levels:**
  - Push access can "start, restart, cancel, approve and decline pipelines, and manage crons".
  - Repository admins on the forge change settings, secrets and registries.
  - Instance admins hold global secrets and "trusted" repositories (privileged mounts).
- **`WOODPECKER_ADMIN`** is a list of logins that "become server admins when they sign in". It "only grants admin access, it never revokes it".
  - Logins are matched by name across every connected forge.
  - The same person on two forges gets two accounts.
  - *(Inference, not in the docs:)* a renamed forge login can be claimed by someone else, who then matches the list.
- **Fork approval:** the default `forks` mode holds fork pipelines until someone with push access approves. "An approved pipeline … gets the current secrets and the Git credentials of the user who approved it."
- **Drone:** admins are set with `DRONE_USER_CREATE=username:octocat,admin:true` or `drone user update --admin`. Admins "cannot enable repositories unless they have admin access to the repository" on the forge.

### CircleCI

- **Two models side by side:**
  - "github and bitbucket type organizations do not use CircleCI roles … the VCS provider determines user permissions".
  - Standalone orgs have Admin, Contributor and Viewer at org and project level. "The highest role always applies."
- **Contexts** (shared secrets) can be restricted in three ways, which combine with AND: security groups (the org's VCS teams, synced "every few hours"), projects, and CEL-like expressions that fail closed. Only org admins set restrictions, and only Admin manages runners.
- **Approval jobs:** "A restricted context on the approval job itself does not control who can approve it". You restrict the jobs after the approval instead. The gate is enforced on what the approval unlocks, not on the button.

### Jenkins

- **Permissions:** a flat list: Overall/Read, Overall/Manage, Overall/Administer, Job/Build, Job/Configure, Run/Replay, Credentials/View, and so on.
  - Overall/Administer is "**Everything**", and an instance where an untrusted user got it "should be considered fully compromised".
  - Run/Replay ("a new Pipeline build with an edited script") is implied by Job/Configure, so configuring a job is running code with its credentials.
  - Agent/Configure lets a user route jobs to their own machine and read "environment variables including credentials".
- **Role Strategy plugin:**
  - global roles "override anything you specify in the Item Roles";
  - item roles match job names by regular expression;
  - timer and SCM builds run as SYSTEM, which "will have all roles".
- **Security record:** the plugin has a run of advisories (caching, incorrect permission checks in 2020, 2021 and 2023). The CLI's `@file` expansion (CVE-2024-23897) let anyone with Overall/Read "read entire files", and anonymous users read a few lines. The lesson: fine-grained permission matrices are hard to get right, and "read" on a CI server isn't harmless.

### TeamCity

- **Roles per project:** System Administrator, Project Administrator, Project Developer, Project Viewer, Agent Manager.
  - Roles granted on a project "are automatically propagated in all the subprojects".
  - User groups nest, and child groups inherit their roles.
- **Project developers** start and stop builds, but also "customize build parameters" and run builds with a personal patch. TeamCity notes this "could give indirect access to altering a configuration/environment per build". Triggering with parameters is close to editing.

### Argo CD

- **Policy:** Casbin CSV (`p, role, resource, action, object` and `g, group, role`), with `role:readonly` and `role:admin` built in and `policy.default` for everyone else.
- **Groups** come from OIDC claims (`groups` by default, configurable through `scopes`).
- **Built-in admin:** `admin` is a superuser whose first password sits in `argocd-initial-admin-secret`. The docs say to delete that secret, and to disable `admin` once other users exist.
- **Local accounts** declare their capabilities: `apiKey` and/or `login`.
- **Projects** have roles with JWT tokens for CI: `argocd proj role create-token my-project ci-deploy --expires-in 24h`. These are project-scoped machine credentials that Argo CD doesn't store. Tokens have no expiry by default, which the docs advise against.
- **CLI:** `argocd login --sso` runs a local callback on port 8085. PKCE is an opt-in OIDC setting.

### Grafana

- **Roles:**
  - a server admin role, separate from org roles;
  - org roles Viewer, Editor, Admin, and None (10.2), which has no permissions and exists for RBAC;
  - folder and dashboard permissions (View, Edit, Admin) in the open-source edition, which override the org role for that object;
  - fixed and custom RBAC roles in Enterprise and Cloud only.
- **Teams** are permission groups with Member and Admin roles. Overlapping teams give the most permissive access. Team sync from an IdP is Enterprise, and runs only at login (LDAP also syncs in the background).
- **Role mapping from the IdP**, at every login unless `skip_org_role_sync` is set:
  - `role_attribute_path` is a JMESPath expression over the ID token, userinfo or access token, e.g. `contains(groups[*], 'admin') && 'Admin' || 'Viewer'`;
  - `org_mapping` maps groups to org and role triples;
  - `role_attribute_strict` refuses login when no role maps.
- **Service accounts** replaced API keys. They belong to an org, have a role, can hold several tokens (`glsa_` in examples), and are "not tied to a user". Tokens don't expire by default. `token_expiration_day_limit` caps them.
- **Bootstrap:** `admin`/`admin`, "set once on first-run". `auto_assign_org` puts new users into org 1 as Viewer.

### Sentry

- **Org roles:** Member, Admin (no longer assignable on Business and Enterprise plans), Manager ("full management access to all teams and projects"), Owner, and Billing.
- **Team roles** (Business and Enterprise): Contributor and Team Admin.
- **Membership is open by default:** anyone can join any team, and a toggle makes it invite-only.

### Forgejo (Gitea)

- **The first registered user becomes the admin.**
- **Teams grant per-unit access:** No Access, Read or Write for each of Code, Issues, Pull requests, Releases, Wiki, Projects, Packages and Actions. An admin team has everything, and a team can be allowed to create repositories.

## Side by side

**Role ladders.** The middle rung everyone ends up with is "can run, but can't change config or secrets".

| Tool | Read | Run (trigger, rerun, cancel) | Change pipeline config | Secrets, runners, settings |
|---|---|---|---|---|
| GitHub | Read | Write | Write | Write (repository secrets); Admin (environments); CI/CD admin (org) |
| GitLab | Guest / Reporter | Developer | Developer (in the repo) | Owner |
| Buildkite | Read Only | Build & Read | Full Access | Org admin (agents); Full Access (pipeline settings) |
| Concourse | Viewer | Pipeline-operator | Member | Owner (team auth) |
| Woodpecker | Read | Push | Push (in the repo) | Forge repository admin |
| CircleCI | Viewer | Contributor | Contributor | Admin |
| TeamCity | Viewer | Developer | Project admin | Project admin / system admin |
| Grafana (not CI) | Viewer | – | Editor | Admin |

**Scopes and groups.**

| Tool | Scopes for roles | Groups | Nesting | IdP group sync | Several grants |
|---|---|---|---|---|---|
| GitHub | org, repository (+ base permission) | teams | yes | Enterprise | highest wins |
| GitLab | group tree, project | groups are the hierarchy | yes (subgroups) | Premium | highest wins |
| Buildkite | org (admin/member), pipeline via team | teams | no | SAML `teams` attribute | highest wins |
| Concourse | team | IdP users and groups per team | no | at login, from the provider | – |
| Argo CD | global, project | OIDC groups | no | at login | union of policies |
| Grafana | server, org, folder/dashboard | teams | no | Enterprise, at login | highest wins |
| TeamCity | project tree | user groups | yes | LDAP plugin | union |
| Woodpecker | repository, from the forge | forge orgs | – | always (it's the forge) | – |

**Tokens.**

| Tool | Owner | Scope | Expiry |
|---|---|---|---|
| GitHub fine-grained PAT | user | one org, chosen repositories, per-permission | optional; org can cap and approve |
| GitLab project/group token | bot user | one project/group, role + scopes | default 365 days, capped |
| Buildkite API token | user | one org, scopes, IP allowlist | default 7 days |
| Grafana service account | org | role | none by default; can be capped |
| Argo CD project token | project role | project | none by default; docs say set one |
| Concourse `fly` token | user | user's teams | 1 day |

**Sign-in and the first admin.**

| Tool | Sign-in | First admin |
|---|---|---|
| Woodpecker / Drone | forge OAuth only | login list in config / `DRONE_USER_CREATE` |
| Concourse | local users + Dex-style connectors | `CONCOURSE_MAIN_TEAM_LOCAL_USER` at startup |
| Argo CD | local `admin` + OIDC/Dex | generated password in a secret; delete it, disable `admin` |
| Grafana | local + OAuth/OIDC/SAML/LDAP | `admin`/`admin`, changed on first login |
| Forgejo / Gitea | local + OAuth/OIDC/LDAP | first user to register |
| GitLab | local + OmniAuth | root, from an install-time password *(file details not checked)* |
| Buildkite / CircleCI (SaaS) | email + SSO / VCS OAuth | whoever creates the org |

## Authorization engines

| Engine | Model | Runs | Rust | Tenants | "List what I can see" | Licence |
|---|---|---|---|---|---|---|
| Hand-written checks | RBAC | in process | – | `org_id` everywhere already | SQL `WHERE` | – |
| **Cedar** (`cedar-policy` 4.15) | RBAC through groups, plus ABAC | in process | native | containers (`resource in Org::"acme"`) | experimental (`tpe`) | Apache-2.0 |
| **Casbin** (`casbin` 2.20) | ACL/RBAC/ABAC, RBAC with domains | in process | yes; sqlx and Diesel adapters | domains | none: "Casbin has no query planner" | Apache-2.0 (incubating) |
| **OpenFGA** | ReBAC (Zanzibar), CEL conditions | separate server | no official SDK *(not checked further)* | stores, or org objects | `ListObjects` | *(not checked)* |
| **SpiceDB** | ReBAC (Zanzibar) | separate server | *(not checked)* | root objects | `LookupResources`, heavy past ~10k results | *(not checked)* |
| **Oso** | Polar | Oso Cloud only | – | – | yes, in the cloud | the open-source library is archived: don't use |

- **Cedar** is the only embedded engine with a schema validator ("an entirely separate API which can be invoked when policies are loaded"). Amazon Verified Permissions runs it as a service.
- **CEL for authorization conditions** has prior art:
  - Google Cloud IAM Conditions use "a subset of the Common Expression Language", though not on the basic Owner/Editor/Viewer roles;
  - OpenFGA conditions are CEL;
  - Kubernetes admission policies are CEL.

  Kiln already evaluates CEL for secret release rules ([ADR-0002](../adr/0002-cel-expressions.md)).
- **A Zanzibar server is a second stateful service.** Kiln's rule is Postgres and nothing else for self-hosting (ADR-0011), and the CI-migration research found no project whose permissions need relationship graphs.

## Incidents and pitfalls

- **CircleCI, January 2023.** Malware on an engineer's laptop stole "a valid, 2FA-backed SSO session" cookie. The engineer could generate production access tokens, and the attacker used them to take customers' environment variables, keys and tokens. CircleCI revoked every project and personal API token and rotated the GitHub OAuth and Bitbucket tokens. Lessons CircleCI stated:
  - "reducing session trust" and "step-up authentication";
  - "more ephemeral" permissions;
  - moving "from OAuth to GitHub apps";
  - OIDC instead of stored long-lived credentials.
- **GitHub OAuth tokens stolen from Heroku and Travis CI, April 2022.** The integrators stored users' OAuth tokens, and an attacker used them to list and clone private repositories, including npm's. The lesson: don't keep forge user tokens. Kiln already uses a GitHub App for repository access; at sign-in it should read the identity and drop the token.
- **nOAuth, Descope, June 2023.** Apps that merged "Log in with Microsoft" accounts by the `email` claim could be taken over: in Entra the claim was "both mutable and unverified". The fix is to identify users by (issuer, `sub`). OIDC Core defines `sub` as "never reassigned … within the Issuer". Link accounts by email only after verifying the email.
- **GitLab CVE-2023-7028, January 2024** (CVSS 10). Password-reset emails could go to an unverified secondary address: "Account Takeover via Password Reset without user interactions". Kiln avoids this class of bug by having no passwords.
- **Renamed forge logins.** On GitHub, "your old username becomes available for anyone else to claim". Kiln's `Actor.login` and anything matched by login string can then point to a different person: Woodpecker's admin list, an approval allowlist, or a future "admins: [alice]" in Kiln's config. Key on the forge's numeric user ID. *(That GitHub user IDs never change is widely relied on but wasn't confirmed on the page read.)*
- **Jenkins CVE-2024-23897, January 2024.** The CLI's `@file` argument expansion let Overall/Read users "read entire files". "Read" on a CI server reaches logs, configs and sometimes the host, so anonymous read should be opt-in.
- **Device-code phishing (Storm-2372, Microsoft, 2025).** Attackers start a real device flow and get the victim to type the code. Microsoft's advice: "Only allow device code flow where necessary." RFC 8628 itself says it "is not intended to replace browser-based OAuth in native apps on capable devices", and points to RFC 8252: an external browser, a loopback redirect to `127.0.0.1` on a random port, and PKCE (mandatory for public clients).
- **OWASP session guidance.** Idle and absolute timeouts are mandatory. Regenerate the session ID "after any privilege level change". Ask for authentication again before sensitive changes.

## What the tools agree on

1. **People are server-wide; roles are per org.** GitHub, Buildkite, Grafana and Sentry all hold one account per person with a membership in each org. This matches ADR-0011's org-scoped data.
2. **A short fixed ladder of roles, cumulative, where the highest grant wins.** Custom roles come later and are a paid add-on everywhere (GitHub Enterprise, GitLab Ultimate, Grafana Enterprise), always built as a base role plus added permissions.
3. **CI's key split is "can run" versus "can change".**
   - Concourse's pipeline-operator and Buildkite's Build & Read let someone trigger, rerun and cancel without editing config.
   - Secrets and runners sit higher, usually admin or owner. GitHub's Write-can-manage-secrets is the outlier.
4. **Groups are where tools diverge most.** Most CI tools either delegate groups to the IdP or forge (Concourse, Argo CD, Woodpecker, CircleCI's security groups) or add flat teams (Buildkite, Grafana, Sentry). Only GitHub, GitLab and TeamCity nest them, and they're code hosts or old enterprise products.
5. **Login runs through someone else.** CI tools rarely keep passwords: Woodpecker and Drone use forge OAuth only, Concourse and Argo CD go through connectors, and Buildkite and CircleCI use SSO or VCS OAuth. Local accounts survive mostly as bootstrap or break-glass admins, which Argo CD says to disable.
6. **IdP groups are mapped to roles at login**, by config, not by a sync daemon: Grafana's `role_attribute_path`, Argo CD's `g` lines, Concourse's team configs, GitLab's SAML group links, Buildkite's `teams` attribute. SCIM is mostly about deprovisioning.
7. **Tokens are scoped to one org and expire.** Buildkite defaults to 7 days, Concourse to 1 day and GitLab caps at 365. Tools that let tokens never expire (Grafana, Argo CD, GitHub PATs) tell you not to. Machine identities are separate from people: GitLab bot users, Grafana service accounts, Argo CD project roles.
8. **Approval is a permission on the gate, scoped by team.** Examples: Buildkite's `allowed_teams`, GitHub's required reviewers with prevent-self-review, and GitLab's protected environments. CircleCI enforces it on what the gate unlocks.

## What Kiln could take (recommendations, not decisions)

- **Identity.**
  - A `users` table, server-wide.
  - `identities (user_id, issuer, subject)`, unique on (issuer, subject), with one row per linked provider.
  - Email is for display and invitations, never a key.
  - `Actor` grows the forge's numeric user ID, so a run's actor can be linked to a Kiln user when that forge identity is linked.
- **Sign-in.**
  - The forges Kiln already talks to: the GitHub App's user authorization (the same app, no extra OAuth app), and GitLab and Forgejo OAuth2 applications.
  - Generic OIDC, which covers Okta, Entra, Google, Keycloak, Authentik and Dex.
  - No passwords. SAML later, if a customer needs it.
  - The forge token is used once at sign-in to read the user and their orgs and teams, then dropped (the 2022 Heroku/Travis lesson).
- **Bootstrap.**
  - Keep `KILN_ADMIN_TOKEN` as the break-glass server admin it already is, as Argo CD keeps `admin`.
  - Signing in with it on `/login` lets you invite people or assign roles.
  - Optionally, config can name initial server admins by provider and numeric ID, never by login (Woodpecker's pitfall).
- **Roles,** cumulative, highest wins:
  - **Org:** `owner` (members, roles, org settings, runners, org secrets, OIDC), `member` (gets the org's default project role), `viewer`.
  - **Project:** `read` → `run` (trigger, rerun, cancel, approve) → `manage` (settings, project secrets, schedules, delete). These are Buildkite's three levels with Concourse's pipeline-operator as `run`.
  - An org-wide default project role for members, as GitHub's base permissions.
  - A server-wide `admin` above orgs (Grafana's server admin, Concourse's main-team owner).
- **Groups: not in the first phase.**
  - Map IdP or forge groups to roles at sign-in instead, with a rule per org. It could be in CEL over the claims, as Grafana's `role_attribute_path` (`"kiln-admins" in claims.groups ? "owner" : "member"`), since Kiln already ships CEL.
  - Flat Kiln-native teams (Buildkite-style, no nesting) come when someone needs a group that isn't in their IdP.
- **Forge-derived permissions as an option, not the model.**
  - Reading repository permissions from the forge (Woodpecker, CircleCI) is attractive for "anyone who can push can rerun". It ties Kiln to one forge's model, needs a cache (Woodpecker: up to an hour stale), and breaks with several forges per org.
  - A middle path: a project-role rule may use `forge.permission` at sign-in or on demand.
- **Tokens.**
  - **Personal tokens:** one org; a role no higher than the user's; required expiry (default 30 days, maximum set by the org); a `kpat_` prefix; listed and revocable by org owners.
  - **Org-owned service accounts** for automation, later.
  - CLI login: loopback with PKCE (RFC 8252) to Kiln's own `/login`, which issues a personal token. Pasting a token stays for headless use. No device flow unless asked for.
- **Sessions.**
  - Keep 7 days idle and 30 days absolute. Bind sessions to the user, not to the admin token.
  - Regenerate the session on role change.
  - Ask for a fresh sign-in (or a re-auth through the IdP with `max_age`) before revealing or rotating secrets, creating runner registration tokens, or minting long tokens. This is CircleCI's step-up lesson.
- **Checks in code.**
  - One `authorize(principal, action, resource) -> Result` in `kiln-server`, with actions as an enum and fixed roles as a `match`.
  - List endpoints filter in SQL through a `visible_projects(principal)` subquery.
  - No engine now. If custom roles or conditions arrive, Cedar slots in behind the same function: embedded, Apache-2.0, schema-checked. Casbin lacks query planning, and Zanzibar servers break the Postgres-only rule.
- **Later phases this unblocks:**
  - approvals (fork pull requests, `environment:` gates) with Buildkite-style `allowed_teams` and GitHub's prevent-self-review;
  - secret release rules over `actor` (`actor.role == "manage"`);
  - per-viewer event stream topics (ui.md, section 4);
  - KIL-18.

## Open choices

1. **Sign-in providers in the first phase.** The forges Kiln already integrates (GitHub App, GitLab, Forgejo) plus generic OIDC, or OIDC only (forges through Dex)? Recommended: both, with no passwords.
2. **Where permissions come from.** Kiln-native roles, forge-derived (Woodpecker), or native with mapping rules from IdP and forge claims? Recommended: native roles plus a per-org mapping rule.
3. **The role set.** Org `owner/member/viewer` with project `read/run/manage`? Is there a separate "CI/CD admin" for runners and secrets (GitHub), or does that stay with owner?
4. **Groups now or later.** Later and flat, with IdP mapping first? Or Kiln teams in phase 1?
5. **Mapping rule language.** CEL (already in Kiln) or JMESPath (Grafana)? Recommended: CEL.
6. **Token shapes.** Personal tokens only at first, or service accounts too? A required expiry, and its default?
7. **The first admin.** The admin token only, or also admins named in config by provider and numeric ID?
8. **Public and anonymous read.** Can a project be visible without signing in (GitHub public repositories, Concourse `expose-pipeline`, Woodpecker public visibility)? Recommended: off by default, per project.
9. **Step-up re-authentication** for secrets and runner tokens: in the first phase, or later?
10. **The run's actor.** Link forge actors to Kiln users (by forge user ID) in this phase, so "my runs" and approvals work?

## Decisions (2026-11-30)

1. **Sign-in:** generic OIDC plus sign-in through Kiln's GitHub App. GitLab and Forgejo come in as OIDC providers. No passwords. Concourse-style local users from config may come in a later phase.
2. **Permissions:** Kiln's own roles, plus a per-org CEL rule that maps sign-in claims to an org role at every sign-in. Manual grants still apply, and the highest role wins.
3. **Roles:**
   - server `admin`;
   - org `owner > member > viewer`;
   - project `manage > run > read`;
   - members get an org-wide default project role, and a project can raise it.
4. **Groups:** none of Kiln's own in these phases. Identity-provider groups reach roles through the mapping rule. Flat, Buildkite-style teams come later.
5. **Tokens:**
   - personal `kpat_` tokens, one org each;
   - a role capped at the user's own;
   - expiry required (30 days by default, with an org-set maximum);
   - org owners can list and revoke them;
   - `kiln login` mints one through the browser;
   - service accounts later.
6. **The run's actor:** record the forge's numeric user ID. A run is linked to the Kiln user who linked that identity. Manual runs record the real user.
7. **The first admin:** `KILN_ADMIN_TOKEN` stays as break-glass. Config can also name server admins by provider and stable ID, never by login, and taking one out of the list revokes it.
8. **Anonymous read:** in these phases, opt-in per project and off by default. A public project shows runs, job graphs, logs and job files, never secrets, settings or members. Actions still need a role.
9. **Step-up re-authentication:** in phase A3, with tokens. A sign-in under 10 minutes old is required to write secrets, create runner registration tokens, mint personal tokens or change members.
10. **A sign-in with no role:** the account is created with no access ("not a member of any org yet"), and granting a role is the invitation.
11. **Audit log:** a basic `audit_events` table in these phases, readable by org owners.

## Sources

- GitHub:
  - [repository roles](https://docs.github.com/en/organizations/managing-user-access-to-your-organizations-repositories/managing-repository-roles/repository-roles-for-an-organization)
  - [predefined org roles](https://docs.github.com/en/organizations/managing-peoples-access-to-your-organization-with-roles/permissions-of-predefined-organization-roles)
  - [custom repository roles](https://docs.github.com/en/enterprise-cloud@latest/organizations/managing-user-access-to-your-organizations-repositories/managing-repository-roles/managing-custom-repository-roles-for-an-organization)
  - [custom org roles](https://docs.github.com/en/organizations/managing-peoples-access-to-your-organization-with-roles/managing-custom-organization-roles)
  - [teams](https://docs.github.com/en/organizations/organizing-members-into-teams/about-teams)
  - [team sync](https://docs.github.com/en/enterprise-cloud@latest/organizations/organizing-members-into-teams/synchronizing-a-team-with-an-identity-provider-group)
  - [base permissions](https://docs.github.com/en/organizations/managing-user-access-to-your-organizations-repositories/managing-repository-roles/setting-base-permissions-for-an-organization)
  - [environments](https://docs.github.com/en/actions/managing-workflow-runs-and-deployments/managing-deployments/managing-environments-for-deployment)
  - [personal access tokens](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
  - [changing usernames](https://docs.github.com/en/account-and-profile/setting-up-and-managing-your-personal-account-on-github/managing-personal-account-settings/changing-your-github-username)
- GitLab:
  - [roles and permissions](https://docs.gitlab.com/user/permissions/)
  - [custom roles](https://docs.gitlab.com/user/custom_roles/)
  - [protected environments](https://docs.gitlab.com/ci/environments/protected_environments/)
  - [project access tokens](https://docs.gitlab.com/user/project/settings/project_access_tokens/)
  - [SAML group sync](https://docs.gitlab.com/user/group/saml_sso/group_sync/)
  - [CVE-2023-7028](https://docs.gitlab.com/releases/patches/patch-release-gitlab-16-7-2-released/)
- Buildkite:
  - [pipeline permissions](https://buildkite.com/docs/pipelines/permissions)
  - [team permissions](https://buildkite.com/docs/team-management/permissions)
  - [SSO](https://buildkite.com/docs/platform/sso)
  - [API tokens](https://buildkite.com/docs/apis/managing-api-tokens)
  - [block step](https://buildkite.com/docs/pipelines/configure/step-types/block-step)
  - [CLI](https://buildkite.com/docs/platform/cli)
- Concourse:
  - [user roles](https://concourse-ci.org/docs/auth-and-teams/user-roles/)
  - [auth and teams](https://concourse-ci.org/docs/auth-and-teams/)
  - [main team](https://concourse-ci.org/docs/auth-and-teams/main-team/)
  - [local users](https://concourse-ci.org/docs/auth-and-teams/configuring/local-user/)
  - [fly](https://concourse-ci.org/docs/fly/)
- Woodpecker:
  - [project settings](https://woodpecker-ci.org/docs/usage/project-settings)
  - [server config](https://woodpecker-ci.org/docs/administration/configuration/server)
  - [security boundaries](https://woodpecker-ci.org/docs/usage/security-boundaries)
  - [secrets](https://woodpecker-ci.org/docs/usage/secrets)
- Drone: [admins](https://docs.drone.io/server/user/admin/), [user management](https://docs.drone.io/server/user/management/).
- CircleCI: [contexts](https://circleci.com/docs/guides/security/contexts/), [roles and permissions](https://circleci.com/docs/guides/permissions-authentication/roles-and-permissions-overview/), [January 2023 incident report](https://circleci.com/blog/jan-4-2023-incident-report/).
- Jenkins:
  - [access control](https://www.jenkins.io/doc/book/security/access-control/)
  - [permissions](https://www.jenkins.io/doc/book/security/access-control/permissions/)
  - [Role Strategy plugin](https://plugins.jenkins.io/role-strategy/)
  - [2024-01-24 advisory](https://www.jenkins.io/security/advisory/2024-01-24/)
- TeamCity: [roles and permissions](https://www.jetbrains.com/help/teamcity/managing-roles-and-permissions.html).
- Argo CD:
  - [RBAC](https://argo-cd.readthedocs.io/en/stable/operator-manual/rbac/)
  - [user management](https://argo-cd.readthedocs.io/en/stable/operator-manual/user-management/)
  - [projects](https://argo-cd.readthedocs.io/en/stable/user-guide/projects/)
  - [getting started](https://argo-cd.readthedocs.io/en/stable/getting_started/)
  - [`argocd login`](https://argo-cd.readthedocs.io/en/stable/user-guide/commands/argocd_login/)
- Grafana:
  - [roles and permissions](https://grafana.com/docs/grafana/latest/administration/roles-and-permissions/)
  - [RBAC](https://grafana.com/docs/grafana/latest/administration/roles-and-permissions/access-control/)
  - [teams](https://grafana.com/docs/grafana/latest/administration/team-management/)
  - [team sync](https://grafana.com/docs/grafana/latest/setup-grafana/configure-security/configure-team-sync/)
  - [service accounts](https://grafana.com/docs/grafana/latest/administration/service-accounts/)
  - [generic OAuth](https://grafana.com/docs/grafana/latest/setup-grafana/configure-security/configure-authentication/generic-oauth/)
  - [configuration](https://grafana.com/docs/grafana/latest/setup-grafana/configure-grafana/)
- Sentry: [membership](https://docs.sentry.io/organization/membership/).
- Forgejo: [installation](https://forgejo.org/docs/latest/admin/installation/), [repository permissions](https://forgejo.org/docs/latest/user/repo-permissions/).
- Engines:
  - [Cedar](https://docs.cedarpolicy.com/), [Cedar validation](https://docs.cedarpolicy.com/policies/validation.html), [Cedar roles](https://docs.cedarpolicy.com/bestpractices/bp-implementing-roles.html), [`cedar-policy`](https://docs.rs/cedar-policy/latest/cedar_policy/), [Verified Permissions](https://docs.aws.amazon.com/verifiedpermissions/latest/userguide/what-is-avp.html)
  - [OpenFGA concepts](https://openfga.dev/docs/concepts)
  - [SpiceDB schema](https://authzed.com/docs/spicedb/concepts/schema), [SpiceDB querying](https://authzed.com/docs/spicedb/concepts/querying-data)
  - [Casbin](https://casbin.apache.org/docs/overview/), [Casbin list filtering](https://casbin.apache.org/docs/list-filtering/), [`casbin`](https://docs.rs/casbin/latest/casbin/)
  - [Oso (archived library)](https://github.com/osohq/oso)
  - [Zanzibar](https://research.google/pubs/pub48190/)
  - [GCP IAM Conditions](https://docs.cloud.google.com/iam/docs/conditions-overview)
  - [Kubernetes ValidatingAdmissionPolicy](https://kubernetes.io/docs/reference/access-authn-authz/validating-admission-policy/)
- Identity and sessions:
  - [RFC 8628](https://www.rfc-editor.org/rfc/rfc8628), [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252)
  - [Storm-2372](https://www.microsoft.com/en-us/security/blog/2025/02/13/storm-2372-conducts-device-code-phishing-campaign/)
  - [stolen OAuth tokens, 2022](https://github.blog/2022-04-15-security-alert-stolen-oauth-user-tokens/)
  - [nOAuth](https://www.descope.com/blog/post/noauth)
  - [OIDC Core](https://openid.net/specs/openid-connect-core-1_0.html)
  - [RFC 7644 (SCIM)](https://datatracker.ietf.org/doc/html/rfc7644)
  - [OWASP Session Management](https://cheatsheetseries.owasp.org/cheatsheets/Session_Management_Cheat_Sheet.html)
  - [`gh auth login`](https://cli.github.com/manual/gh_auth_login)
