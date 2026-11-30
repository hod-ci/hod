---
title: Users and roles
description: "Org and project roles, public projects and the audit log."
---

# Users and roles

People get org roles (`owner`, `member`, `viewer`) and project roles (`manage`, `run`, `read`); the admin token may do anything. Sign-in through an identity provider isn't built yet, so for now the admin token creates users and grants roles:

```sh
API=localhost:8080/api/v1; AUTH="Authorization: Bearer $KILN_ADMIN_TOKEN"
curl -H "$AUTH" -X POST $API/users -d '{"name": "alice"}' -H 'content-type: application/json'
curl -H "$AUTH" -X PUT $API/orgs/default/members/<user id> -d '{"role": "member"}' -H 'content-type: application/json'
```

Members get the org's default project role, `run` unless changed (`PATCH /orgs/default` with `{"default_project_role": "read"}`). A project can be made **public**: anyone, signed in or not, may then read its runs, logs and files, but not trigger, cancel or see its settings and secrets:

```sh
curl -H "$AUTH" -X PATCH $API/orgs/default/projects/app -d '{"public": true}' -H 'content-type: application/json'
```

Changes are recorded in the org's audit log (`GET /orgs/default/audit`).
