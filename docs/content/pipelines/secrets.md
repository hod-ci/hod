---
title: Secrets and cloud identity
description: "Grant steps secrets by name, and short-lived OIDC tokens for AWS, GCP, Azure and Vault."
---

# Secrets and cloud identity

## Secrets

`secrets:` grants secrets by name, on a job (for every step) or on a step. Each grant is a name, or `{name, as, env}`: `as` gives the step the secret under another name, and `env` also puts the value in a variable.

```yaml
version: 0
on: [push]
jobs:
  build:
    image: node:22
    steps:
      - run: npm ci && npm run build
        files: [dist/]
  publish:
    needs: [build]
    image: node:22
    secrets: [NPM_TOKEN]
    steps:
      - run: npm publish --ignore-scripts
      - run: ./notify.sh
        secrets:
          - {name: SLACK, env: SLACK_TOKEN}
```

- Each granted secret is a file in `$HOD_SECRETS`, named after the secret or its `as`, readable only during the step, and with `env` also a variable, for that step only.
- Values are replaced by `***` in the logs, also when they are base64-, URL- or JSON-encoded. Values must be 8 bytes or more.
- There is no `secrets` in CEL: a value can't reach `env:`, `if:` or outputs.
- A step with secrets is never served from the step cache, and `cache:` on it is an error.
- On a server, a granted secret that isn't set, whose rule doesn't allow the run, or any secret on a fork's run, fails the job with reason `secret` before it starts. Storing secrets is in [Secrets](../self-hosting/secrets.md).

Steps of a job share a container, so the job, not the step, is the boundary: put a step that uses a valuable secret in a job of its own.

### Secrets for a component

A [step component](components.md#step-components) names the secrets it needs, and reads each from `$HOD_SECRETS/<name>`. Grant it one of yours under its name with `as`:

```yaml
steps:
  - uses: hod/oci-login@v1
    with: {registry: ghcr.io, username: acme-bot}
    secrets: [{name: GHCR_TOKEN, as: OCI_PASSWORD}]
  - run: docker push ghcr.io/acme/app:1.0
    secrets: [GHCR_TOKEN]
```

A file the component makes for its secret, such as oci-login's `~/.docker/config.json`, is there for the later steps granted the same secret, here `GHCR_TOKEN`, whatever name they get it under. A [seal](../self-hosting/components.md) and the [audit](../self-hosting/secrets.md) of who got a secret go by your secret's name too.

## Cloud identity

`identity:` gives a job's steps, or one step, short-lived OIDC tokens signed by the Hod server, which AWS, GCP, Azure and Vault can trust instead of a stored key. `identity: {audience: sts.amazonaws.com}` makes one token, named `token`; a list of `{name, audience}` makes several.

```yaml
version: 0
on: [push]
jobs:
  deploy:
    image: amazon/aws-cli:2.22.0
    identity: {audience: sts.amazonaws.com}
    env:
      AWS_ROLE_ARN: arn:aws:iam::123456789012:role/deploy
    steps:
      - run: |
          export AWS_WEB_IDENTITY_TOKEN_FILE="$HOD_IDENTITY_TOKEN_FILE"
          aws s3 sync dist/ s3://example-site/
```

- Each token is a file in `/run/hod/identity/<name>`, refreshed while the step runs and masked in the logs. `$HOD_IDENTITY_TOKEN_FILE` is the first one's path.
- A step with a token is never cached. Runs from forks get none.
- What the token's claims are, and how to set up the cloud side, is in [OIDC identity](../self-hosting/oidc.md).

## On your machine

`hod local run` asks where each secret comes from: `--secret NPM_TOKEN=env:NPM_TOKEN`, `=file:PATH` or `=cmd:"op read op://ci/npm/token"`, or a prompt on a terminal. It signs no tokens: say where each one comes from with `--identity token=cmd:"vault print token"` or `=file:PATH`.
