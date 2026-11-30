---
title: REST API
description: "Call the server's REST API from scripts."
---

# REST API

The CLI uses the server's REST API, and scripts can too (the [API reference](../reference/api.mdx) lists every operation, and every server serves its OpenAPI document at `/api/v1/openapi.json`):

```sh
curl -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/runs
curl -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/projects/app/runs/1
curl -X POST -H "Authorization: Bearer $KILN_TOKEN" localhost:8080/api/v1/orgs/default/projects/app/runs/1/cancel
```
