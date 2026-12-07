# Execution

How Hod runs a compiled pipeline: which jobs run, where, with which files, and when a step is skipped because its result is cached. `hod local run` and runners use the same engine (`crates/hod-engine`) and executors (`crates/hod-executor`), so there is one definition of what a run does ([pipeline-format.md](pipeline-format.md), section 8).

## 1. Jobs

Jobs form a DAG through `needs`. A job is decided once every job it needs has ended:

| Situation | Result | Reason code |
|---|---|---|
| The run was cancelled | `cancelled` | `cancelled` |
| A needed job didn't succeed, and the job's `if:` doesn't read a `jobs.<name>.result` | `skipped` ("needs X, which ended with failure") | `dependency` |
| `if:` is false | `skipped` | `condition` |
| `if:` fails to evaluate | `failure` | `expression` |
| Otherwise | runs; `success` if every step succeeds or is skipped, else `failure` | see below |

A job that runs and doesn't succeed ends with one of these reason codes:

| Code | When |
|---|---|
| `script` | a step failed (or couldn't run: a bad `dir:`) |
| `oom` | a step failed after the kernel's OOM killer killed a process of the job (below) |
| `expression` | the job's `image:` or `env:`, or a step's `if:` or `env:`, couldn't be evaluated |
| `missing_output` | a step's declared file or output doesn't exist |
| `bad_output` | a step wrote an output of the wrong type, or too large (section 5) |
| `secret` | a step is granted a secret it can't have: it isn't set, or the server doesn't release it to the run ([secrets.md](secrets.md), section 5) |
| `output_conflict` | two jobs it needs have the same path with different contents, or instances of a matrix it needs wrote different values for an output it reads (section 5) |
| `timeout` | the job, or one of its steps, ran out of time (`timed_out`; [pipeline-format.md](pipeline-format.md), section 13) |
| `config` | the job asks for something that can't work on any runner: an image tag its registry doesn't have, an invalid image reference, `docker: true` or services on a host job |
| `setup` | preparing the job failed on this machine: the image pull (a registry that didn't answer), the container, the workspace |
| `storage` | fetching the files of a job it needs, or storing its own, failed |
| `cancelled` | the run was cancelled while it ran |

The code is for programs, the reason text for people. On the server, `setup` and `storage` end the job as an `error` rather than a `failure`: it is Hod's or the infrastructure's fault, not the pipeline's (server-state.md, section 3). Runners add `checkout` and `runner_error`, the server `runner_lost` and `no_runner`.

**`oom` or `script`.** After a step fails, the executor asks each of the job's containers how many of its processes the OOM killer killed since it last asked (`JobEnv::oom_kills`): the job container, its services, its Docker daemon's sidecar and, before it is removed, a `runs: container` component's container. On cgroup v2 a cgroup's `memory.events` counts in `oom_kill` the processes in it, and in the cgroups below it, killed by any OOM killer, the machine-wide one included; `oom` counts the times a limit was reached, so `oom_kill` rising alone means the machine (or a cgroup above the container) ran out. Docker's `State.OOMKilled` only says whether anything was killed, and stays set. The runner may not see the host's cgroups (it runs in a container, or Docker is remote or rootless), so the counters are read from inside each container with `docker exec` and `sh` builtins, from the container's own cgroup: the namespace's root under Docker's default private cgroup namespace (not the exec's own cgroup, which in a dind sidecar is `/init`, below the containers' parent), or with `cgroupns=host` the cgroup in `/proc/self/cgroup` named after the container's ID. A container without `sh` (a scratch service image) falls back to `State.OOMKilled`. Any kill makes the step's failure `oom`: a `failure`, which `retry: when: oom` matches and `when: failure` still does. Its reason says what was killed, where, whether a limit or the machine ran out, and what to do; the step's reason and log carry the same. Steps that succeed aren't checked (it costs a `docker exec` per container), so a kill during one is reported at the next failure. Host jobs share the runner's cgroup, which can't tell jobs apart, and cgroup v1 isn't read: both report `script` as before. Prior art: CircleCI shows a bare exit code 137, Bitbucket "Container exceeded memory limit" for its own limit only, Kubernetes `OOMKilled` only when a container's main process is killed.

**`config` or `setup`.** The executor says whose fault a failure to start is (`hod_executor::ErrorKind`). A failed `docker pull` is classified from what Docker printed: `manifest unknown` (a tag the registry doesn't have) and `invalid reference format` are `config`; everything else is `setup`, so an unknown message is retried as before. That includes a pull the registry refuses (`unauthorized`, `pull access denied`, a credential helper that fails): logins are each runner's own, and Docker Hub says `pull access denied` both for a repository that doesn't exist and for a private one without a login, so another runner may pull it. `config` is a failure that neither `retry:` nor `allow_failure:` takes, as `bad_output`: the job would fail the same way again (GitLab keeps `script_failure` apart from `runner_system_failure` for the same reason).

A job whose `if:` reads a needed job's `result` decides for itself, so it can react to failures. Reading only outputs (`jobs.plan.outputs.publish`) doesn't count, as on GitHub: a job whose need failed is skipped, since that need has no outputs. For example:

```yaml
notify:
  needs: [deploy]
  if: jobs.deploy.result == "failure"
```

`jobs.<name>.result` is one of `success`, `failure`, `skipped` and `cancelled`. A job that ended with an `error` on the server reads as `failure`. The compiler only allows `jobs.<name>` in jobs that need `<name>`.

Jobs that are ready run in parallel, up to `-j` (the number of CPUs, at most 4, by default). When a job fails, independent jobs keep running; only the jobs that need it are affected.

**Matrices** ([pipeline-format.md](pipeline-format.md), section 11) are compiled into one job per instance, named `test (linux, 1.22)`. `needs: [test]` waits for every instance, and `jobs.test` reads their results as one. `hod local run --job test` runs every instance (and what they need); `--job 'test (linux, 1.22)'` runs one. A matrix's `max_parallel` caps how many instances run at once, within `-j`. With `fail_fast`, the first instance to fail cancels the others: pending ones end `cancelled` ("fail_fast: test (linux, 1.22) failed"), and running ones are stopped, Docker jobs by removing their container, host jobs at their next step. Directories and container names use `hod_pipeline::path_name`, a safe form of the name (`test.linux-1.22.<hash>`); `HOD_JOB` is the name itself.

**Timeouts, retries and allowed failures** ([pipeline-format.md](pipeline-format.md), section 13): each job has a watchdog that, at its time limit, interrupts it through its executor, as `fail_fast` does, and a step's limit stops just that step; host steps run in process groups of their own, and Ctrl-C reaches them through `hod`'s signal handler. `hod local run` retries a job in the same run, and `-j` slot, as the server would: its report counts `attempts`. An allowed failure reads as `success` to the jobs that need it.

**Concurrency groups** ([pipeline-format.md](pipeline-format.md), section 12) act between runs, so `hod local run` ignores the pipeline's group and the policies. Jobs whose own groups evaluate to the same name run one at a time, in pipeline order, as the server queues one run's members of a group; a group that doesn't evaluate fails its job (`expression`). On the server, a job that a newer member of its group supersedes ends `cancelled` with reason code `superseded`.

## 2. Steps

Steps run in order in the job's environment. A step with a false `if:` is skipped. When a step fails (non-zero exit), the rest of the job's steps are skipped and the job fails.

Each step's script runs with `bash -eo pipefail` if the environment has bash, else `sh -e`. stderr is merged into stdout so lines keep their order. Output is masked (secrets.md, section 3) and then split into lines, which are cut at 64 KiB. A step ends when its script exits: a process it left in the background (`server &`) keeps running, and its output is logged for up to 1 s more. `dir:` is a path inside the workspace; `..` and absolute paths are rejected.

Environment, in increasing precedence:

1. Hod's variables: `CI=true`, `HOD=true`, `HOD_RUN_ID`, `HOD_RUN_ATTEMPT`, `HOD_JOB`, `HOD_EVENT`, `HOD_REF`, `HOD_SHA`, `HOD_BRANCH`, `HOD_TAG`, `HOD_SCHEDULE` (a scheduled run's schedule), `HOD_BASE_BRANCH` (a pull request's base branch), `HOD_WORKSPACE`, `HOD_OUTPUTS` (the directory a step writes its outputs to), `HOD_SECRETS` (the directory of a step's granted secrets), `HOD_IDENTITY_TOKEN_FILE` (a step's first OIDC token), and `DOCKER_HOST` for `docker: true` jobs. `env:` can't set `HOD` or these `HOD_*` names (`hod_pipeline::BUILTIN_ENV`), nor the ones some steps get (`HOD_COMPONENT_DIR`, `HOD_INPUTS`, `HOD_EXPORTS`, `HOD_EXPORT_FILES`, `HOD_JOB_STATUS`: `hod_pipeline::STEP_ENV`); other `HOD_*` names, such as the CLI's `HOD_SERVER`, are free, and are part of a step's cache key like any other variable. `HOD_RUN_ATTEMPT` is the run's attempt, from 1: rerunning a run's failed jobs on the server starts its next attempt (server-state.md). It is always 1 for `hod local run`.
2. The job's `env:`.
3. The step's `env:`.

Expressions in `env:`, `image:` and `if:` are evaluated when the job starts, with the results of the jobs it needs. The host environment is not passed into containers; on the host executor, steps inherit the user's environment.

## 3. Where jobs run (executors)

| Job | Locally (`hod local run`) |
|---|---|
| has `image:` | a container from that image |
| no `image:`, `runs-on` names `macos` or `windows`, and that is this machine's OS | directly on this machine (host executor) |
| no `image:`, `runs-on` names `macos` or `windows`, another OS | fails: "can't run on this machine" |
| no `image:` otherwise | a container from the default image (`--default-image`, `debian:12-slim`) |

The **Docker executor** starts one container per job (`docker run`, kept alive with a sleep loop) and runs each step with `docker exec`, so state such as installed packages carries over between a job's steps but never between jobs. Images are pulled when missing. Containers are labelled `sh.hod.job=true`, with the process that made them (`sh.hod.pid`) and its host (`sh.hod.host`), and removed when the job ends. It uses the `docker` CLI rather than the Engine API, so Docker contexts, rootless Docker and `DOCKER_HOST` work exactly as they do for the user. The server's runners can switch to the Engine API (`bollard`) behind the same `Executor` trait.

**`docker: true`** gives a container job a Docker daemon of its own and the `docker` CLI ([ADR-0012](adr/0012-docker-in-jobs.md)):
- the daemon runs in a privileged `docker:dind` sidecar, `<container>-dind` (`--dind-image`, default `docker:29.9.2-dind`), started before the first step; the setup log says `starting Docker daemon (…)`, and a daemon that doesn't answer within 60 s is a `setup` error;
- the job container shares the sidecar's network namespace and reaches the daemon at `DOCKER_HOST=tcp://127.0.0.1:2375`. Ports published on `127.0.0.1` by the job's containers are reachable from its steps, and nothing outside the job can reach the daemon;
- `/workspace` and `/tmp` are the same in the job container and the sidecar (one volume for `/tmp`), so `docker run -v "$PWD:/src"` and bind mounts of temp directories work;
- the sidecar is never on the host's network: with `--network host` or no network, the job gets a Docker network of its own;
- the CLI and its plugins (Docker Compose and Buildx, from `/usr/local/libexec/docker/cli-plugins`) are copied out of the dind image once into a volume (`hod-docker-cli-<image ID>`). The CLI is mounted at `/usr/local/bin/docker`, and the volume at the plugin directory, so `docker compose up` works. Each binary is copied to a temporary name and renamed into place, so jobs that start at once never see half a binary;
- the daemon starts empty, so every image a job uses is pulled on each run;
- when the job ends, or is cancelled, the sidecar, its storage, the `/tmp` volume and the job's network are removed with the container. All of them carry the job labels.

The step cache key includes the daemon's image. On a server, only runners started with `--allow-docker` run such jobs (runner-protocol.md, capability `dind`). A host job with `docker: true` fails with `config`.

**Services** ([pipeline-format.md](pipeline-format.md), section 14) run beside a container job. The contract, for every executor: **a service is reachable at `localhost:<port>` and at `<name>:<port>`, and is ready before the first step** ([ADR-0016](adr/0016-services-share-the-jobs-network.md)). The Docker executor:
- pulls the services' images with the job's, then starts each service, `<container>-svc-<name>`, with `--network container:<owner>`: the owner is the dind sidecar with `docker: true`, else the job container. The owner is created with `--add-host <name>:127.0.0.1` for each service; containers that join a namespace share its `/etc/hosts` (Docker refuses `--add-host` on them);
- gives such a job a network of its own when the runner's is `host` or unset, as for `docker: true`: a service never listens on the host;
- waits for each service in order: its `ready:` script (`docker exec … sh -c`, every second), else its HEALTHCHECK's status, else its ports in `/proc/net/tcp` and `tcp6`, read in the job container with shell builtins. The setup log says what it waits for and when each is ready;
- follows each service's output (`docker logs --follow`) for the job's service log, and checks after each step whether one has stopped;
- labels services like the job's other containers, plus `sh.hod.job-name`, so the job's end, `fail_fast`, a timeout's stop and the orphan sweep remove them.

The step cache key includes each service's image ID and settings; dependency caches don't, so a new Postgres version keeps the cargo cache.

The **host executor** runs steps with the user's shell in the job's workspace directory. It provides no isolation beyond the separate directory and exists for macOS and Windows jobs, which have no container images. Jobs on it share the runner's OS user and can read each other's files, so the server runs a host job that has secrets alone on its runner: it is dispatched only to a runner with no other job, and nothing else is until it ends ([secrets.md](secrets.md), phase S5). A host job without secrets may still run beside a Docker job that has some, and can reach its container through Docker: give host jobs runners of their own when that matters.

## 4. Workspaces

Every job gets a fresh workspace, a copy of the source:

- **Locally**, the source is the working tree as it is on disk when the run starts: tracked files plus untracked files that aren't ignored. Uncommitted changes are included, so `hod local run` tests what you have. Ignored files (`target/`, `node_modules/`) are not copied.
- `hod local run` copies the source once, into `<run dir>/source/`, before any job starts, and every job's workspace is copied from there. Editing files or committing while a run goes on doesn't reach its later jobs (act does the same unless given `--bind`).
- The repository's `.git` is copied too, into `<run dir>/git/`, by Hod itself with no git binary: the git directory as it is (objects are hard links when the run directory is on the same file system, copies otherwise), with the original's `config`, `HEAD`, refs (files or reftable), index and submodules' git directories, so remotes, the current branch, `git status` and submodules look as they did. A worktree's own `HEAD` and index are used. The copy is mounted read-only at `<workspace>/.git` in containers, so tools like `git describe` and `buf breaking` work, and steps can't change the user's repository. If the copy fails (a broken repository), the live `.git` is mounted instead, with a warning.
- On a runner, the source is a shallow checkout of the run's commit, which the supervisor fetches through the server's git proxy with gitoxide ([ADR-0014](adr/0014-git-through-the-server.md); [pipeline-format.md](pipeline-format.md), section 6).

A pipeline at `<dir>/.hod/pipeline.yaml` belongs to `<dir>`. Workspaces are deleted after the job, and the copies of the source and `.git` after the run, unless `--keep-workspaces` is set.

## 5. Files

`files:` on a step lists paths (files or directories) the step produces. When the job ends, they are copied out of its workspace, and they are copied into the workspace of every job that **directly** needs it, at the same paths. Nothing else passes between jobs.

- **A job that succeeded** must have them all: a declared file that doesn't exist fails the job (`missing_output`), since the jobs that need it rely on it.
- **A job that failed, timed out or was cancelled** keeps the ones that exist, from every step whose `if:` let it run: a fuzzer's crash input, a test report, the log of a build that broke. A missing one is noted in the job's setup log and changes nothing, and neither does a storage error: the job ends as it did. Jobs that need a failed job are skipped, so these are for people to look at, unless the job is allowed to fail (`allow_failure:`, which reads as a success) or a dependent's `if:` reads its result: then they get them too.
- **A retried attempt's files are dropped**, and the attempt that isn't retried keeps its own. Files belong to the job, not to each attempt.
- **Not kept:** a job that never reached its steps (a setup error, a failed checkout), and one whose runner was stopped twice and abandoned it.
- **Links stay inside the job's directories.** The workspace, `$HOD_OUTPUTS` and the steps' directories are the host's, mounted into the job's containers, so a step can put links in them. The engine resolves every path there beneath its directory: a relative link that stays inside is followed (`files: [build/out]` with `build -> target` works), and one that leaves it fails the job, naming the path. An absolute target counts as leaving, even one that names a path inside: in a container it is the container's path, not the host's (`openat2`'s `RESOLVE_BENEATH` and Go's `os.Root` refuse them too), so make links relative (`ln -s ../dist latest`, not `ln -s "$PWD/dist" latest`). A step cache entry whose files would land on such a link isn't restored: the step runs. This holds for reading outputs and exports, copying `files:` out, and copying needed jobs' files and cache entries in, where nothing is written through a link that leads out. A declared path that is itself a link, and links inside a copied directory, are kept as links, not followed. It's the rule components follow ([components.md](components.md)), and the check is part of each open (`openat2` with `RESOLVE_BENEATH` on Linux), so a process still running can't swap a directory for a link in between. Prior art: GitLab Runner stopped following links out of the build directory, and Jenkins fixed the same in `archiveArtifacts` (CVE-2026-33001).

**Prior art:** Buildkite uploads a step's `artifact_paths` whatever its exit status, and a pattern that matches nothing is a warning; Hod does the same. GitHub's `upload-artifact` runs only on success unless it says `if: always()`, and GitLab's `artifacts:when` is `on_success` unless set to `on_failure` or `always`. Both make the crash that matters the one that is lost by default.

A job gets the files of all the jobs it needs, every instance of a matrix included, merged into one workspace. The same file from two of them is fine; the same path with different contents, or a file where another has a directory, fails the job before it starts, as `output_conflict` (a `failure`: the pipeline's fault), naming both jobs and the path. Before matrices, the later one silently won. So per-instance files go to per-instance paths, such as `dist/$TARGET/` with `TARGET: ${{ matrix.target }}`.

Locally they are kept in `<run dir>/files/<job>/`, laid out like the workspace (`<job>` in its `path_name` form). `hod local run --files <dir>` copies them into `<dir>/<job>/` when the run ends (replacing that job's directory from an earlier run), so a local build's artifacts are easy to get at. Since a job's directory is replaced, `<dir>` must be outside the project or ignored by git (`out/` in `.gitignore`): a job named `docs` must never replace the project's own `docs/`, and files inside the project would be copied into the next run.

### Outputs

A step's `outputs:` are typed values ([pipeline-format.md](pipeline-format.md), section 15), written to `$HOD_OUTPUTS/<name>`. Each job gets an empty outputs directory outside its workspace, `<run dir>/outputs/<job>/` on this machine, mounted at `/hod/outputs` in containers, and keeps it for all its steps. After a step succeeds (or is restored from the cache), the engine reads the outputs it declares and nothing else: a missing file is `missing_output`, a value of the wrong type or over the limits (16 KiB each, 64 KiB per job) is `bad_output`. A succeeded job's values go to the jobs that need it, as `jobs.<job>.outputs` in their expressions; scripts see them only through `env:`, like any expression value.

## 6. Step cache

A step with `cache.inputs` is skipped when a step with the same key already succeeded, and its declared files and outputs are restored. The key is a SHA-256 over:

- what runs it: the image ID (not the tag) or `host:<os>/<arch>`;
- the script and `dir`;
- the user's environment from `env:` (Hod's per-run variables such as `HOD_SHA` are left out, so a new commit alone doesn't invalidate cached steps);
- the declared files, and the declared outputs with their types;
- the paths and contents of the files matched by `cache.inputs`;
- the paths and contents of the files received from the jobs this one needs, per job, every instance of a matrix in order.

`cache.inputs` patterns are relative to the workspace root: `*` and `?` stay within a path segment, `**` crosses segments, and a pattern naming a directory (`proto/`) covers every file under it.

Correctness rests on the inputs being complete: a step that reads a file it doesn't declare can be wrongly skipped. Declare generously. `hod local run --no-cache` runs every step.

An entry holds `files/` (the step's files, laid out like the workspace) and `outputs/<name>` (each output as the step wrote it). The values a step reads from the jobs it needs reach it through `env:`, which is in the key. Locally, entries are stored in `~/.cache/hod/steps/<key>/` (`$HOD_CACHE_DIR` overrides), and an entry becomes visible atomically, by renaming it into place. On a runner, the same keys index the server's cache, in the scopes the server picks from the run ([runner-protocol.md](runner-protocol.md), section 8): a hit is downloaded, checked against its SHA-256 and unpacked; a miss runs the step and uploads its files. A job without cache scopes (a tag run) runs every step and stores nothing, as `--no-cache` does.

**Dependency caches** (job-level `cache:`, [pipeline-format.md](pipeline-format.md), section 7) restore folders instead of skipping steps:

- When the job's environment has started, its paths are expanded there with one `printf` in the job's shell and env, so `$HOME` and the image's variables (`CARGO_HOME`, `GOPATH`) mean what they mean to the steps. A path in the workspace is copied on this machine; any other is copied into and out of the container with `docker cp`, then handed to the container's user. On the host executor only workspace paths are cached.
- The entry's family is a hash of what the steps run on, the job's name, the preset and the expanded paths; its key adds the contents of the `key_files`.
- Just before the first step that runs, the entry for the key is restored, or else the newest entry of the family. A job whose steps all hit the step cache restores nothing.
- After the job succeeds, unless it restored its own key, the paths are saved as a new entry (`p0`, `p1`, … per path). A failed or cancelled job saves nothing.
- Every problem is a log line, never a failure: the job only gets slower.
- Locally they are kept in `~/.cache/hod/deps/<family>/<key>/`, only the newest of a family; on a runner they are server cache entries of kind `dependency`.

**Local retention.** At the end of each `hod local run`, local step and dependency cache entries unused for 7 days are deleted, as the server does. Then the least recently used entries go until together they hold at most 20 GiB (the server caps each scope at 10 GiB, but one machine holds the caches of all its projects). An entry's `done` file holds its size, and a hit touches a `used` file beside it. Entries still being built are never deleted.

## 7. Logs and run state

Each run gets a directory, `~/.cache/hod/runs/<id>/`, with `logs/<job>/NN.log` per step (`00-setup.log` for image pulls), `logs/<job>/service-<name>.log` per service, `files/<job>/` and `outputs/<job>/`. `hod local run` keeps the 20 newest run directories.

Run events (job started, step started, log line, service log line, service ready or stopped, step finished, job finished) go to a `Reporter`. The CLI prints them; on a runner they go to the server, which turns them into stored state and live log streams (runner-protocol.md, section 6).

## 8. Cancellation

The first Ctrl-C (or SIGTERM) cancels: running steps receive the interrupt, no new steps or jobs start, unfinished jobs end as `cancelled`, and containers are removed. A second Ctrl-C exits immediately and may leave containers behind. The next `hod local run` removes them: containers, networks and volumes labelled as a job's by a process on this host that no longer exists. The runner does the same when it starts and every 5 minutes, for job processes killed before they cleaned up. Image pulls stay in the job's process group, so a cancel stops them too. Leftovers from before the `sh.hod.host` label have to be removed by hand: `docker rm -fv $(docker ps -aq --filter label=sh.hod.job=true)`, then `docker volume rm` and `docker network rm` the rest with the same label.

## 9. One job at a time: the runner

The runner doesn't run whole pipelines: the server decides which jobs run and in what order, and each of a runner's job processes runs one job with `hod_engine::run_job` (a runner runs as many at once as it has `--slots`) ([ADR-0010](adr/0010-sync-engine-async-edges.md)). It gets the job's IR snapshot, the event and the results of the jobs it needs, and doesn't re-decide the job's `if:`.

Job files and step-cache entries go through the engine's `Storage` trait. Every operation exchanges directories: the engine stages what it stores, and reads what it gets back from a directory the storage provides. `hod local run` uses `LocalStorage`, the layout described in sections 5 and 6.

On a runner, each job runs in its own process, `hod-runner job`:

- The supervisor writes a `JobStart` (the assignment, a checked-out source directory, a work directory) to its stdin, framed as in `proto/hod/runner/internal/v1/job_process.proto`.
- The job writes `hod.runner.v1.JobEvent`s to stdout: steps started and finished, services ready and stopped, and log chunks with byte offsets in the job's log or a service's.
- Storage operations are requests to the supervisor, which moves the directories to and from blob storage, each in a task of its own, so events and cancels keep flowing during a large transfer. Archives are unpacked only inside their target directory: absolute paths, `..`, hard links out of the archive, devices and FIFOs are refused. The job process holds no credential of the runner's or the job's: not the runner's access token, not the job token. It holds the values of the secrets the server released to the job, and gives each step only those it is granted ([secrets.md](secrets.md), section 5). A step's OIDC tokens it asks the supervisor for, before the step starts and before they expire; the supervisor gets them with the job token ([secrets.md](secrets.md), phase S6).
- `JobDone` is the last message, with a succeeded job's outputs, which the supervisor sends to the server in `CompleteJob`. SIGTERM, or the supervisor closing the pipe, cancels the job as Ctrl-C does. The job process runs in a process group of its own, and the supervisor signals that group: SIGTERM, then SIGKILL after the cancel grace. Host steps run in groups of their own, which that doesn't reach, so the job process passes SIGTERM on to them and SIGKILLs what is left at nine tenths of the grace (Buildkite's signal grace, just inside its cancel grace). A job timeout on the host also ends with SIGKILL 10 s after the SIGTERM, as in a container.

## 10. Not yet

- `checkout: false` and `post:` steps.
- Matrices built from a job's output.
- Resource limits on containers.
- Images for `docker: true` jobs kept between runs: each job's daemon pulls what it uses.
