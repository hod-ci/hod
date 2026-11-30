# 0016. Services share the job's network namespace

**Status:** Accepted · **Date:** 2026-11-24

## Context
Jobs with integration tests need a database, a cache or a queue beside them: service containers (`services:`). There are two common ways to connect a job to them (research: [design/research/services.md](../research/services.md)):
- **Separate containers on a per-job network, reached by name** (GitHub, GitLab on Docker, Drone, Woodpecker). On GitHub the address depends on where the job runs: the service's label works as a hostname in container jobs, but on the runner it is `localhost` and a published port. This is GitHub's most-asked service question. Each executor needs its own network, DNS and port mapping.
- **One network namespace for the job and its services, reached at `localhost`** (CircleCI's secondary images, Bitbucket, Tekton's sidecars, GitLab on Kubernetes). Containers in a Kubernetes pod work this way, and so does Kiln's `docker: true` sidecar ([ADR-0012](0012-docker-in-jobs.md)). Two services can't listen on the same port.

A hosted Kiln will run jobs in microVMs, and some users will want Kubernetes runners. The model should be the native shape of both.

## Decision
- A job and its services share **one network namespace**. Steps reach a service at **`localhost:<port>`**, and at **`<name>:<port>`** through an `/etc/hosts` entry pointing at `127.0.0.1`, so configs written for GitHub or GitLab keep working.
- Every executor fulfils the same contract: **services are reachable at both addresses, and ready before the first step.**
  - Docker: services join the namespace's owner with `--network container:<owner>`, where the owner is the dind sidecar with `docker: true`, else the job container. The owner gets `--add-host <name>:127.0.0.1` for each service; joined containers share its `/etc/hosts`. A job with services never uses the host's network.
  - Kubernetes (later): the job is a pod, services are native sidecar containers with a `startupProbe`, and names are `hostAliases`.
  - MicroVMs (later): one VM per job, with Docker and the Docker executor inside it.
- Readiness is a `ready:` script, else the image's HEALTHCHECK, else listening ports.

## Consequences
- One address works everywhere: in a container job, in `kiln local run` and on a laptop.
- Services aren't privileged and need no runner capability.
- Two services of one job can't use the same port; one needs `command:` to move. Two jobs on one runner can, since each has its own namespace.
- With `docker: true`, containers the job starts through its daemon reach services at `localhost` too, through ports published on the shared loopback.
- A per-job egress policy, when it comes, covers a job and its services with one rule.
