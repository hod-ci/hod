# 0012. Docker in jobs: a daemon per job

**Status:** Accepted · **Date:** 2026-11-21

## Context
Jobs that build images or run integration tests need a Docker daemon. Hod's own `test` job is one: its tests start Postgres and job containers. They publish ports on `127.0.0.1` and bind-mount the workspace and temp directories.

There are three common ways to give a job a daemon:
- **The host's socket** (GitLab "socket binding", Forgejo `docker_host: automount`). It is the simplest, but every job gets root on the runner machine and sees every container on it. Bind-mount paths resolve on the host, and published ports land on the host's loopback, not the job's. Hod's own tests break on both, and GitLab documents both problems.
- **A privileged `docker:dind` sidecar per job** (GitLab's recommended setup). Each job gets its own daemon, isolated from the host's containers and from other jobs, but the sidecar is privileged.
- **Sysbox or rootless Docker.** These run Docker inside unprivileged containers, but need a runtime installed on every runner host.

## Decision
- `docker: true` on a job gives it a **Docker daemon of its own and the `docker` CLI**, with its Compose and Buildx plugins. The daemon runs in a privileged `docker:dind` sidecar container named `<job container>-dind`.
- The job container **joins the sidecar's network namespace** (`--network container:<sidecar>`), the way containers in a Kubernetes pod share one. The daemon listens on `tcp://127.0.0.1:2375` (`DOCKER_HOST`), which only the job can reach, so it needs no TLS. Ports that the job's containers publish on `127.0.0.1` are reachable from the job.
- **Paths are the same on both sides.** The sidecar mounts the workspace at `/workspace` and the same per-job volume at `/tmp` as the job container. Bind mounts of the workspace or of temp directories in `docker run -v` then work as they do on a laptop.
- The sidecar never runs in the host's network namespace. With the runner's network set to `host` or unset, each job gets a network of its own, removed with it.
- The CLI comes from the dind image. It is copied once per image into a volume, and job containers mount it at `/usr/local/bin/docker`. Job images don't need Docker installed.
- **Runners opt in** with `hod runner start --allow-docker`, which adds the capability `dind`. Jobs with `docker: true` need that capability, so they are only dispatched to such runners. A job process on a runner without it refuses the job. `hod local run` allows it by default: it runs your own pipeline on your own machine.

## Consequences
- Hod's own tests run in CI unchanged, with `HOD_REQUIRE_DOCKER` and `HOD_REQUIRE_DB` set.
- A privileged container can take over its runner host. Pull requests' jobs run only on unprotected runners ([ADR-0003](0003-explicit-environments-and-runner-pools.md), KIL-198), so a job that takes over its host finds no release job's secrets or tokens there; an unprotected runner should allow Docker only on a machine of its own. Fork pull requests don't run at all yet (design/forges.md).
- Each job's daemon starts with no images, so the images a job uses are pulled on every run. This adds a few seconds, more for big images. A shared registry mirror or a pull-through cache is the fix, together with the dependency caches (execution.md).
- The daemon takes a second or two to start before the job's first step.
- Sysbox (`--runtime=sysbox-runc`) can replace `--privileged` later as a runner setting, with no change to pipelines.
