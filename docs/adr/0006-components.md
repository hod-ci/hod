# 0006. Components are the reuse mechanism

**Status:** Accepted · **Date:** 2026-11-18

## Context
Teams need to share steps and whole pipelines, and Kiln itself needs a way to ship toolchain setup, registry auth and similar features outside the core ([0005](0005-core-primitives.md)). GitHub actions are opaque, untyped and get the job's whole token. Prior art: Drone and Woodpecker plugins (container images with settings as env vars), GitLab CI/CD components (typed templates), Tekton bundles (OCI distribution), CircleCI orbs (registry, and a security incident vector).

## Decision
Kiln has **components** (not "actions"), in two kinds:
- **Step components:** a typed `component.yaml` declaring inputs, outputs, exports, needed secrets, network and identity, whether the step is cacheable, and an optional `post:` cleanup, plus the component's files. The manifest declares how it runs:
  - `runs: container` (the default): a container of its own from the component's image, with the job's workspace mounted, so a granted secret is out of reach of earlier steps;
  - `runs: job`: inside the job's container, for setup and auth components that change the job.
- **Template components:** a `component.yaml` with `jobs:` and typed inputs (including a `steps` input), expanded structurally into the IR at compile time. Every job they make records its origin, and a caller maps the template's secret names to its own; nothing is inherited or merged.

Step components can't use other step components; templates compose them.

Components come from local paths in the repo (`./.kiln/components/<name>`) or from OCI registries, never from git. Published ones are OCI artifacts (one manifest: `component.yaml` as config, a tar of the files as the layer), pinned by digest in `kiln.lock`, and verified with Sigstore (keyless from known issuers, or org keys). Org policy limits sources, signers and who may ship `runs: job` components, and holds third-party versions back for a cooldown, counted from the verified signature's time (or the server's first sight of the digest), never from a date the publisher writes. Runners fetch component files through the server. Components reach forges only through Kiln's API.

Kiln maintains popular components and the data presets in **`components/`** in the Kiln repo, each versioned (`setup-go/v1.4.2`) and released independently of Kiln, signed with a Kiln project key whose public half is built into Kiln. Only the `kiln/` name prefix is built in; org policy can add others, and any other component is named by a full reference with its registry host.

The core provides components with: declared exports (`PATH`, env vars and files for later steps, checked at compile time; files that hold a secret exist only in steps granted it), inputs as env vars and files (never pasted into scripts), a cache interface, SARIF and JUnit reports, native execution on macOS and host executors, `post:` steps that always run, and compile-time checks of grants against `needs`.

Delivery order ([docs/design/components.md](../design/components.md)): C1 the contract and local components; C2 publishing, the lock, trust and the first-party set; C3 templates and guard components: a pipeline-declared egress guard that is the job's gateway. The job sits on a network of its own with the guard as its only route out and its only DNS, and the guard filters in its own namespace, where nothing in the job can reach its rules. A guard in the job's own namespace would be bypassed by any `docker: true` step, which can start a privileged container there. Third-party components work from C2, under policy.

## Consequences
- Components are typed, least-privilege, cacheable when pure, and work offline and air-gapped.
- Templates keep everything visible in `kiln plan` and the UI.
- First-party components prove the format and give third parties real examples.
- Pulling images for short steps is slow, so runners need aggressive image caching. `runs: job` components avoid the pull.
- `runs: job` components have the job's full access, like `run:` steps: the job stays the security boundary.
- Setup components on macOS and host executors must run as native binaries in the job's own environment.

See [docs/design/components.md](../design/components.md) and [docs/design/pipeline-format.md](../design/pipeline-format.md), sections 7 and 10. Research: [docs/research/components.md](../research/components.md).
