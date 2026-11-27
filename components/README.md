# Kiln's first-party components

Published as `kiln/<name>@v<major>` (docs/design/components.md, section 8),
each versioned on its own: the tag `<name>/v1.2.0` publishes
`components/<name>` as version 1.2.0, signed with the Kiln project key
(`kiln component publish`, the `publish-components` job in
`.kiln/pipeline.yaml`).

| Component | Runs | What it does |
|---|---|---|
| `install-release` | job | Downloads a release binary, checks its SHA-256, puts it on PATH |
| `setup-go` | job | Installs a Go toolchain, checked against go.dev's SHA-256 |
| `npm-auth` | job | `~/.npmrc` for a registry, only in the steps granted `NPM_TOKEN` |
| `oci-login` | job | `~/.docker/config.json` for a registry, only in the steps granted `OCI_PASSWORD` |
| `maven-settings` | job | `~/.m2/settings.xml` with a server's credentials, only in the steps granted `MAVEN_PASSWORD` |
| `slack-notify` | container | Posts a message to Slack with `SLACK_TOKEN` |
| `aws-credentials` | job | Points the AWS SDKs and CLI at the step's OIDC token (web identity) |

Each has `examples:`: `kiln component test components/<name>`.
