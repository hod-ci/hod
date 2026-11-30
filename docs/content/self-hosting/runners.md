---
title: Runners
description: "Run kiln-runner on more machines: registration, identity, Docker in jobs and host jobs."
---

# Runners

The runner is its own binary, `kiln-runner`. The Compose runner is the image's (`kiln-runner start`): it starts job containers on the host's Docker through its socket, and keeps workspaces in `/var/lib/kiln-runner`. More runners can run on any Linux machine that reaches the server:

```sh
KILN_RUNNER_TOKEN=<token> kiln runner start --server https://ci.example.com
```

`kiln runner start` runs `kiln-runner start` with the rest of its arguments, and the server and TLS settings `kiln login` saved. See `kiln runner start --help` (or the [runner reference](../reference/runner.md)) for `--labels`, `--slots` and `--network host`. A runner also reads `KILN_GIT_PROTOCOLS` (`--git-protocols`, `https` by default): the URL schemes it may fetch jobs' repositories with.

- **Getting kiln-runner.** `kiln runner start` uses a `kiln-runner` on `PATH`. Without one, it installs the server's own build into `~/.local/share/kiln/runners`, after asking on a terminal; in scripts and services, run `kiln runner install` first. Each server hands out the builds of its own version, for x86_64 and aarch64 Linux, at `GET /api/v1/runner-downloads` (no token needed). The image has them in `/usr/share/kiln/runners/<target>/kiln-runner`; point `KILN_RUNNER_DOWNLOADS` at another directory laid out the same way. The release archives (`kiln-runner-<version>-<target>.tar.gz`) and the image's `/usr/local/bin/kiln-runner` work too, with `kiln-runner start --server URL` directly. An installed runner doesn't update itself: after upgrading the server, restart it with `kiln runner start` to install and run the new build. That asks on a terminal; a service runs `kiln runner install` before each start (systemd's `ExecStartPre=-…`, so a server that's down doesn't stop it), or it stops at the new version until someone does.
- **What runner machines need.** Docker, for job containers. Not git: the runner checks out jobs' commits itself. Jobs on the host executor that call git need it there, like any other tool they use.

- **Registration tokens.** `kiln runner tokens create [--pool P] [--one-time] [--expires-in 7d]`.
- **Identity.** A runner registers once and keeps its identity, an Ed25519 key, in `--state-dir` (`~/.local/state/kiln/runner`), so it needs the registration token only the first time. An admin removes a runner with `DELETE /api/v1/orgs/{org}/runners/{id}`.
- **Ephemeral runners.** `kiln runner start --ephemeral` takes one job and exits, keeping its key in memory. With a one-time token, no long-lived secret stays on the machine.
- **Docker in jobs.** Jobs with `docker: true` get a Docker daemon of their own in a privileged container, and only run on runners started with `--allow-docker`. The Compose runner allows it.
- **Lost jobs.** If a runner crashes or loses its network, its job goes back to the queue once its lease expires (about a minute), up to three attempts.
- **Host jobs and secrets.** Jobs that run on the host (macOS and Windows runners, `runs-on: [macos]` without an image) share the runner's OS user. A host job that has secrets runs alone on its runner, whatever its `--slots`. A host job without secrets can still run beside a Docker job that has some and reach its container through Docker: if that matters, keep host jobs on runners of their own (`--labels`).
