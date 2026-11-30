---
title: Users and roles
description: "Signing in, org and project roles, role rules, public projects and the audit log."
---

# Users and roles

People get org roles (`owner`, `member`, `viewer`) and project roles (`manage`, `run`, `read`); the admin token may do anything.

**Signing in.** People sign in through an OIDC identity provider (Okta, Entra ID, Google, Keycloak, Dex, and GitLab or Forgejo as OIDC providers) or with GitHub, through Kiln's GitHub App. There are no passwords. Each provider is a `[[auth.providers]]` table in the config file; its redirect URI at the provider is `<KILN_PUBLIC_URL>/login/<name>/callback`:

```toml
[auth]
# Server admins, by provider and their stable ID there: never by login or
# email. Also KILN_AUTH_SERVER_ADMINS (comma-separated). Taking one out
# of the list takes the role away when the server restarts.
server_admins = ["github:12345", "okta:00u1ab2c"]

[[auth.providers]]
name = "okta"                            # /login/okta, and the login page's button
issuer = "https://example.okta.com"      # exactly as its discovery document says
client_id = "..."
client_secret_file = "/run/credentials/kiln/okta"   # or client_secret
scopes = ["openid", "profile", "email", "groups"]   # default: openid profile email
```

Someone who signs in for the first time gets an account with no access: "You're not a member of any org yet". Granting them a role is the invitation. An org can also give roles at every sign-in with a **role rule**, CEL over the sign-in's claims (the ID token's and userinfo's; for GitHub, `id`, `login`, `name`, `email`, `orgs` (orgs they're an active member of, not an outside collaborator, among those where the App is installed), `org_roles` (`{"acme": "admin"}`), and `teams` as `org/slug`, read only when the rule names `teams`):

```sh
API=localhost:8080/api/v1; AUTH="Authorization: Bearer $KILN_ADMIN_TOKEN"
curl -H "$AUTH" -X PATCH $API/orgs/default -H 'content-type: application/json' \
  -d '{"role_rule": "\"platform\" in claims.groups ? \"owner\" : \"eng\" in claims.groups ? \"member\" : \"\""}'
```

The rule's role replaces the one it gave before; `""` takes it away. A role granted by hand stays, and the person gets the higher of the two. A rule that fails (a missing claim, say) changes nothing and is logged. Users can also be created and given roles with the admin token:

```sh
curl -H "$AUTH" -X POST $API/users -d '{"name": "alice"}' -H 'content-type: application/json'
curl -H "$AUTH" -X PUT $API/orgs/default/members/<user id> -d '{"role": "member"}' -H 'content-type: application/json'
```

Members get the org's default project role, `run` unless changed (`PATCH /orgs/default` with `{"default_project_role": "read"}`). A project can be made **public**: anyone, signed in or not, may then read its runs, logs and files, but not trigger, cancel or see its settings and secrets:

```sh
curl -H "$AUTH" -X PATCH $API/orgs/default/projects/app -d '{"public": true}' -H 'content-type: application/json'
```

Changes are recorded in the org's audit log (`GET /orgs/default/audit`).
