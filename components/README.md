# Hod's first-party components

Published as `hod/<name>@v<major>` (design/components.md, section 8),
each versioned on its own: the tag `<name>/v1.2.0` publishes
`components/<name>` as version 1.2.0, signed with the Hod project key
(`hod component publish`, the `publish-components` job in
`.hod/pipeline.yaml`).

| Component | Runs | What it does |
|---|---|---|
| `install-release` | job | Downloads a release binary, checks its SHA-256, puts it on PATH |
| `setup-go` | job | Installs a Go toolchain, checked against go.dev's SHA-256 |
| `npm-auth` | job | `~/.npmrc` for a registry, only in the steps granted `NPM_TOKEN` |
| `oci-login` | job | `~/.docker/config.json` for a registry, only in the steps granted its secret (`{name: YOURS, as: OCI_PASSWORD}`) |
| `maven-settings` | job | `~/.m2/settings.xml` with a server's credentials, only in the steps granted `MAVEN_PASSWORD` |
| `slack-notify` | container | Posts a message to Slack with `SLACK_TOKEN` |
| `aws-credentials` | job | Points the AWS SDKs and CLI at the step's OIDC token (web identity) |
| `egress-guard` | guard | The job's only way out: block mode allows only the hosts it lists; audit mode records every host each step reached ([README](egress-guard/README.md)). Its image is built from `crates/hod-egress-guard` (`just egress-guard-image`) and published with it (KIL-130) |

Each has `examples:`: `hod component test components/<name>`.

Templates (a `component.yaml` with `jobs:`, design/components.md,
section 9) are published the same way. Their steps may use published
components, which callers lock with the template, but not `./` ones:
`hod component publish` refuses them. An example is in
[docs/examples/templates/rust-service](../docs/examples/templates/rust-service).
