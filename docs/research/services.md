# Service containers: prior art, pain points and patterns

Research for the service-containers phase of the pipeline-engine track (ARCHITECTURE.md, milestones), 2026-11-24. `services` is reserved in pipeline-format.md and listed as not built in execution.md, section 10. The decisions, made with the user on 2026-11-24, are in [pipeline-format.md](../design/pipeline-format.md), section 14, and [ADR-0016](../adr/0016-services-share-the-jobs-network.md): one shared namespace with name aliases, live logs per service, the short form, services per job, Compose later.

## What a service is

A service is a container that runs next to a job for as long as the job runs, usually a database, cache or queue for integration tests. Steps don't run in it. Kiln's `docker: true` sidecar ([ADR-0012](../adr/0012-docker-in-jobs.md)) is already a hard-coded service: a container started before the first step, sharing the job's network namespace, waited on, and removed with the job.

## How others do it

| | Scope | Address | Waits for ready | Logs |
|---|---|---|---|---|
| **GitHub Actions** `services:` | job | container job: the service's label as hostname. Job on the runner: `localhost` and a published port | only if the image or `options: --health-cmd` has a health check; otherwise not at all | not in the step log; users add `docker logs` steps |
| **GitLab** `services:` | job | alias, from the image name by default (`postgres`); services can reach each other only with `FF_NETWORK_PER_BUILD` | TCP check on the exposed ports (`Waiting for services to be up and running`) | opt-in `CI_DEBUG_SERVICES` (15.7), which could leak masked variables |
| **GitLab on Kubernetes** | job | `localhost`: services are containers in the job's pod | same as above | same |
| **CircleCI** secondary images | job | `localhost`: all images share one network namespace | no; docs recommend `dockerize -wait tcp://localhost:5432` | step "Container …" tabs |
| **Bitbucket** `definitions: services` | step | `localhost` | no, documented as a limitation | in the step UI |
| **Drone / Woodpecker** `services:` | pipeline | service name; `localhost` doesn't work | no; `sleep` or a retry loop in the step | own log tab |
| **Buildkite** | step | whatever the plugin sets up: docker-compose plugin, or `docker-service` plugin | compose `depends_on: condition: service_healthy` | compose logs on failure |
| **Semaphore** `sem-service start postgres 16` | a command in the script | `0.0.0.0:5432` on the VM | the command waits | in the step |
| **Tekton** `sidecars:` | task (pod) | `localhost` | the first step waits for sidecars' readiness probes | per container |
| **Dagger** `asService` + `withServiceBinding` | lazy, shared by clients | the binding's alias | TCP check on `withExposedPort` ports; [issue 8037](https://github.com/dagger/dagger/issues/8037) asks for custom checks | per span |
| **Testcontainers** (library) | test | random published port | per-module wait strategies (log line, port, HTTP) | in the test output |

Other details:
- **GitHub** added `entrypoint` and `command` for services only in April 2026. Until then you couldn't pass arguments to a service's process, a long-open runner issue (actions/runner#2139). Services need a Linux runner and can't be declared in composite actions. Credentials for private images are a `credentials:` map.
- **GitLab** has `alias`, `command`, `entrypoint`, `variables` (per service) and `pull_policy`. Job variables used to go to every service as well, so a job's `POSTGRES_PASSWORD` reached Redis too.
- **Bitbucket** gives each service its own `memory:` (dind defaults to 1 GB) out of the step's 4 or 8 GB, at most 5 services per step. "Container exceeded memory limit" is one of its most-asked questions.
- **Woodpecker** also has `detach: true` steps: a step that keeps running in the background while later steps run, for a service built in the pipeline itself.

## Pain points people report

1. **The address depends on where the job runs.** GitHub's top service question: the label works as a hostname in container jobs, but on the runner you need `ports:` and `localhost`. Tutorials mix the two and people try both with no luck ([community #26114](https://github.com/orgs/community/discussions/26114)). Drone's docs say outright that `localhost` doesn't work, and CircleCI's say it does.
2. **"Running" isn't "ready".** Steps start before Postgres accepts connections. GitHub waits only for a health check, and the official `postgres` and `redis` images have none, so every example copies four `--health-*` flags into `options:`. Bitbucket, CircleCI, Drone and Woodpecker don't wait at all, so people add `dockerize`, `wait-for-it` or `sleep 10`.
3. **Port checks pass too early.** GitLab and Dagger check that a port accepts connections. Some servers open the port before they can serve (Postgres during init, Elasticsearch, Kafka), and Dagger's issue 8037 asks for real health checks. GitLab's check also timed out when the service was up under `FF_NETWORK_PER_BUILD` (gitlab-runner#25660, #27686).
4. **A failed service is hard to debug.** When a service exits or never becomes ready, GitHub shows a health check failure without the service's output. The usual workaround is an `if: always()` step running `docker logs`. GitLab hid service logs until 15.7 and still puts them behind a variable.
5. **Configuring the service is awkward.** GitHub had no `command` until 2026. Init scripts, config files and flags such as `fsync=off` for fast test databases need a custom image or a long `options:` string.
6. **Memory.** A service shares the job's machine, and Elasticsearch or a JVM service can take most of it. Only Bitbucket lets you size it.
7. **Compose files go unused.** Teams already have a `docker-compose.yml` for local development and have to describe the same services again in CI. That's why Buildkite's main answer is the docker-compose plugin.
8. **Local runs don't match CI.** On GitHub, services exist only on GitHub. A team runs `docker compose up` locally and `services:` in CI, and the two drift.

## What people say about the alternatives

- **Testcontainers** is now common for JVM, Go and .NET teams: the tests start their own containers, the same way on a laptop and in CI, and clean up after themselves. Its cost is that the job needs a Docker daemon (on Kiln, `docker: true`). Its fans call CI services "a less capable docker-compose". Its critics say it slows tests and that emulators (DynamoDB Local, LocalStack) behave differently from the real thing.
- **Docker Compose in the job** (Buildkite, GitLab with dind) reuses the local setup, but needs a daemon and privilege.
- **Declarative services** need no privilege or daemon in the job, are visible to the CI system (so it can wait, log and clean up), and are what most pipelines that only need a Postgres use.

Kiln has the first two through `docker: true`, except that the dind image's CLI has no Compose plugin. Services would be the unprivileged option, and could run on runners without `--allow-docker`.

## Patterns worth taking

- **One network namespace per job, like a pod** (CircleCI, Bitbucket, Tekton, GitLab on Kubernetes, Kiln's own dind sidecar). `localhost:5432` works the same in the job, on a laptop and in the app's default config. Its one limit: two services can't listen on the same port (two Postgres versions in one job).
- **Hostnames that also work** (GitHub container jobs, GitLab, Drone). With a shared namespace, Kiln can add `--add-host postgres:127.0.0.1` to the job container, so both `postgres:5432` and `localhost:5432` work. Configs copied from GitHub or GitLab keep working.
- **Wait by default, with an explicit check when needed.** Wait for exposed ports as GitLab and Dagger do; use the image's `HEALTHCHECK` if it has one; and allow a `ready:` command run inside the service, as Tekton's readiness probes and Compose's `service_healthy` do. Fail with a clear message and the service's last log lines.
- **Service logs always captured, shown on failure.** A log section per service, with the same secret masking as steps, avoids both GitHub's `docker logs` step and GitLab's leak.
- **Matrix in the image.** `image: postgres:${{ matrix.pg }}` is the most common reason for a service matrix. Kiln's `image:` already takes expressions.
- **Per-service `env`, `command`, `entrypoint`** from the start, so nobody needs `options:`. Kiln doesn't take raw `docker run` flags anywhere, and shouldn't start here: it ties the format to the Docker CLI, and the runner may switch to the Engine API.

## How it fits Kiln

- **Executors:** services need the Docker executor. The host executor is only for macOS and Windows, where GitHub doesn't offer services either, so services on a host job are a compile or `setup` error.
- **With `docker: true`:** the dind sidecar already owns the job's network namespace, so services would join it too. The job's own containers would also reach services at `localhost`.
- **`--network host`** (the dev machine's workaround): the dind sidecar already gets a network of its own in this case, and services would do the same. A service never shares the host's ports.
- **Caching:** a step-cache key should include each service's image digest, as it includes the dind image today.
- **Cleanup:** the existing job labels and orphan sweep cover service containers and their volumes.
- **Server:** services need no new runner capability for Linux container jobs. Pull credentials for private service images come with secrets (milestone 3), the same as for job images.
- **Time:** starting services and waiting for them counts towards the job's `timeout:`, and shows as its own part of the job's setup log.

## How a shared network namespace works

On Linux, a container's network is a network namespace: its own interfaces, loopback, port table and routes. `docker run --network container:<owner>` puts a new container into the owner's namespace instead of making a new one. Filesystems, processes and users stay separate; only the network is shared.

```
 one network namespace (owned by the job container)
 ┌───────────────────────────────────────────────────┐
 │  lo 127.0.0.1        eth0 172.18.0.5 → outside      │
 │                                                     │
 │  job container       postgres          redis        │
 │  cargo test ──────▶  :5432             :6379        │
 │    localhost:5432    (own fs, procs)   (own fs)     │
 └───────────────────────────────────────────────────┘
```

- Postgres binds `:5432` in the shared port table, so `localhost:5432` in the job reaches it with no publishing, bridge or NAT.
- Nothing outside the namespace reaches those ports. Two jobs on one runner each have their own namespace, so both can run Postgres on 5432.
- Services reach the internet through the owner's interface, like the job.
- This is a Kubernetes pod: a "pause" container holds the namespace and the app containers join it. Kiln's `docker: true` already works this way, with the job container joining the dind sidecar.

Implementation details:
1. **The owner must outlive the others.** Containers that joined lose their network when the owner goes. The job container lives for the whole job (a sleep loop), so it can own the namespace; a separate "pause" container is the alternative.
2. **Hostnames go on the owner.** Docker rejects `--add-host` together with `--network container:`, and a joined container uses the owner's `/etc/hosts`. So the owner is created with `--add-host <service>:127.0.0.1` for each service. To confirm with a spike first.
3. **With `docker: true`** the dind sidecar is the owner: the aliases go on it and services join it. Containers the job starts through its daemon have their own namespaces inside dind; ports they publish land on the shared loopback, as today.

## Services in a hosted Kiln

ADR-0011: a hosted Kiln starts like Buildkite, with customers running their own runners; hosted runners need microVMs first.

1. **Customer runners.** Nothing changes. The server sends the compiled job with its services; the runner starts them with Docker as a self-hosted one does.
2. **Hosted runners in microVMs.** One VM per job, the VM is the boundary between customers. Inside it, Docker and the same executor code run services in a shared namespace as on a laptop. GitHub-hosted runners, CircleCI's machine executor and Namespace run a VM per job with containers inside. The privileged dind sidecar becomes safe (an escape lands in the customer's own VM), and a per-job egress policy at the VM's interface covers the job and its services with one rule. Two customers never share a VM.
3. **Kubernetes runners.** A job becomes a pod and its services containers in it, sharing the namespace natively, as in GitLab's Kubernetes executor. Aliases become `hostAliases`, `ready:` a `startupProbe`, and services native sidecars (Kubernetes 1.29+, init containers with `restartPolicy: Always`) that are ready before the first step.

The contract in execution.md is then executor-neutral: **services are reachable at `localhost:<port>` and `<name>:<port>`, and ready before the first step.** A shared namespace is the native shape of a pod and of a VM; GitHub's separate containers would need a per-job network, DNS and port mapping in every executor.

## Choices for planning

1. **Network:** a shared namespace with hostname aliases (recommended), separate containers on a per-job network (GitHub, GitLab, Drone), or both depending on the executor.
2. **Readiness:** wait for ports, `HEALTHCHECK`, `ready:` (recommended: all three, using `ready:` if given, else the image's `HEALTHCHECK`, else the exposed ports), or only explicit checks (GitHub).
3. **Scope:** per job (everyone, recommended), or also per step (Bitbucket, Woodpecker's `detach`).
4. **Map or list:** `services: {postgres: {image: …}}` with the key as hostname (GitHub, recommended), or a list with `alias` (GitLab).
5. **Short form:** allow `services: {redis: redis:7}`, like GitLab's string form? It saves a line in the common case.
6. **Workspace:** may a service mount the workspace read-only for init scripts and config files? GitHub and GitLab make this hard. It would also break the "services start before checkout" order.
7. **Compose:** add the Compose plugin to the `docker: true` CLI volume, a separate small change for teams who prefer their compose file.
8. **Resources:** per-service `memory:`/`cpus:` now, or later with job resources.

## Sources

- GitHub: [about service containers](https://docs.github.com/en/actions/tutorials/use-containerized-services/use-docker-service-containers), [Redis example](https://docs.github.com/en/actions/tutorials/use-containerized-services/create-redis-service-containers), [April 2026 changelog (entrypoint, command)](https://github.blog/changelog/2026-04-02-github-actions-early-april-2026-updates/), [runner#2139](https://github.com/actions/runner/issues/2139), [hostname confusion, #26114](https://github.com/orgs/community/discussions/26114), [service logs, #26282](https://github.com/orgs/community/discussions/26282), [brandur: Postgres logs in GitHub Actions](https://brandur.org/fragments/postgres-logs-in-github-actions)
- GitLab: [services](https://docs.gitlab.com/ci/services/), [service logs, runner#2119](https://gitlab.com/gitlab-org/gitlab-runner/-/issues/2119), [CI_DEBUG_SERVICES log access](https://gitlab.com/gitlab-org/gitlab/-/merge_requests/100349), [health check timeouts, runner#25660](https://gitlab.com/gitlab-org/gitlab-runner/-/issues/25660), [runner#27686](https://gitlab.com/gitlab-org/gitlab-runner/-/issues/27686)
- CircleCI: [databases](https://circleci.com/docs/guides/orchestrate/databases/), [waiting for a database](https://support.circleci.com/hc/en-us/articles/360006773953)
- Bitbucket: [services and databases](https://confluence.atlassian.com/bitbucket/using-services-and-databases-in-bitbucket-pipelines-874786688.html), [memory limits per service](https://www.atlassian.com/blog/bitbucket/configuring-multiple-docker-services-with-different-memory-limits)
- Drone: [services](https://docs.drone.io/pipeline/kubernetes/syntax/services/); Woodpecker: [services](https://woodpecker-ci.org/docs/usage/services)
- Buildkite: [docker-compose plugin](https://buildkite.com/resources/plugins/buildkite-plugins/docker-compose-buildkite-plugin), [docker-service plugin](https://buildkite.com/resources/plugins/improbable-eng/docker-service-buildkite-plugin)
- Semaphore: [databases and services](https://docs.semaphore.io/using-semaphore/languages/databases)
- Tekton: [additional configs (await-sidecar-readiness)](https://tekton.dev/docs/pipelines/additional-configs)
- Dagger: [services](https://docs.dagger.io/api/services/), [custom health checks, #8037](https://github.com/dagger/dagger/issues/8037)
- Testcontainers: [introduction](https://testcontainers.com/guides/introducing-testcontainers/), [on GitLab CI](https://www.docker.com/blog/running-testcontainers-tests-on-gitlab-ci/), [a case against containers in tests](https://dev.to/mihailthebuilder/my-case-against-running-containers-in-tests-49m1)
