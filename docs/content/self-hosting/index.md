---
title: Quick start
description: "Run kiln-server, a runner and Postgres with Docker Compose, and start a first run."
---

# Quick start

Kiln's server isn't ready for other people yet. This is how it runs today, for development and for early testing.

A Kiln install has three parts:

- **`kiln-server`**: plans runs, schedules jobs, keeps logs and caches, and talks to forges.
- **Postgres**: all of the server's state.
- **Runners** (`kiln-runner`, started with `kiln runner start`): run the jobs, on any machine that can reach the server.

```sh
cp .env.example .env          # set KILN_ADMIN_TOKEN and KILN_RUNNER_TOKEN (openssl rand -hex 32)
docker compose up --build     # Kiln, a runner and Postgres
curl localhost:8080/readyz    # ok
```

Start a run by hand:

```sh
echo "$KILN_ADMIN_TOKEN" | kiln login http://localhost:8080 --with-token   # saved in ~/.config/kiln/hosts.yaml
kiln run trigger --repo https://github.com/acme/app --sha <full SHA> [--ref main]
kiln run list                # recent runs
kiln logs app#1 -f            # follow a run's job logs until it ends
kiln run cancel app#1
kiln run rerun app#1         # rerun its failed jobs as attempt 2 (--all: every job)
kiln webhook deliveries      # webhook deliveries, and the run (or reason) of each
```

In a checkout of a repository the server builds, the CLI works out the project from the `origin` remote, and the branch and commit from git, so most commands need no arguments:

```sh
git push && kiln watch        # follow the run of HEAD (waiting for its webhook), exit with its result
kiln view                     # the newest run on this branch: its jobs, and where failed ones failed
kiln logs --job test          # its log
kiln run rerun               # rerun its failed jobs
kiln run trigger             # a manual run of HEAD on this branch
kiln run list -o json        # this project's runs, as the REST API's JSON (-o yaml too); --all for the org
```

Outside a checkout, a command that needs a run offers a list of recent ones on a terminal, and when piped says which to pass; it never waits for input.

`kiln run trigger` asks the server for a manual run. The server fetches `.kiln/pipeline.yaml` at that commit, compiles it, and stores the run with its jobs. The project is created on the first trigger for a repository URL, and the ref defaults to the repository's default branch. `kiln login` saves the server and its token (mode 0600) and makes it the current server; `kiln logout` forgets it. `--server` or `KILN_SERVER`, and `KILN_TOKEN`, win over what's saved, so CI sets those instead. Scripts can log in with `echo $TOKEN | kiln login URL --with-token`.
