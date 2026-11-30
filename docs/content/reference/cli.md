---
title: kiln command reference
description: "Every kiln command and its options, as kiln <command> --help prints them."
---

# kiln command reference

The same text as `kiln <command> --help`. `just cli-docs` generates this page from the command tree: don't edit it by hand.

## kiln

```text
Kiln CI: validate, plan and run pipelines

Usage: kiln <COMMAND>

Pipelines, on this machine:
  validate    Compile a pipeline and report problems; -o json prints the compiled pipeline (kiln.v1.Pipeline)
  plan        Show what a pipeline would do for an event, without running it
  schema      Print a file's JSON Schema, for editors to complete and check it
  local       Run a pipeline on this machine, in Docker containers: `kiln local run`
  component   Write, test and publish step components, and lock the published ones a pipeline uses (kiln.lock)

Runs on a server:
  login       Log in to a server through the browser and save a personal token, so other commands need neither --server nor KILN_TOKEN
  logout      Forget a saved server and revoke its personal tokens
  token       Personal tokens: create one through the browser, list and revoke them
  ui          Open the server's web UI in a browser, already signed in
  run         List, follow, trigger, rerun and cancel a server's runs
  view        Show a run's jobs and, for failed ones, the failing step (kiln run view)
  watch       Follow a run until it ends, then exit with its result (kiln run watch)
  logs        Print a run's job logs; -f follows them until the run ends (kiln run logs)
  schedule    Run a project's pipeline on a cron: create, list, pause and run schedules
  secret      Store secrets on a server for pipelines to use: set, list and delete them; values are never shown

Server admin:
  runner      Run jobs for a server, and manage runner registration tokens
  github      Connect a Kiln server to GitHub: `kiln github setup` registers its GitHub App
  webhook     See the webhook deliveries a server received

Other:
  completion  Print the line that turns on shell completion, with run numbers and job names from the server
  version     Print the version
  help        Print this message or the help of the given command

Options:
  -h, --help     Print help
  -V, --version  Print version
```

## kiln validate

```text
Compile a pipeline and report problems; -o json prints the compiled pipeline (kiln.v1.Pipeline)

Usage: kiln validate [OPTIONS]

Options:
  -f, --file <FILE>
          Pipeline file [default: .kiln/pipeline.yaml in the current directory or the repository root]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Examples:
  kiln validate
  kiln validate -o json | jq '.jobs[].name'
```

## kiln plan

```text
Show what a pipeline would do for an event, without running it

Usage: kiln plan [OPTIONS]

Options:
  -f, --file <FILE>
          Pipeline file [default: .kiln/pipeline.yaml in the current directory or the repository root]

      --expand
          Also show what cache presets and templates expand to: a template's inputs, and which of its steps came from the pipeline

      --event-file <FILE>
          JSON file with a kiln.v1.Event; overrides the event flags below

      --event <EVENT>
          Event type

          [default: push]
          [possible values: push, pull_request, tag, manual, schedule]

      --ref <REF>
          Branch or tag name, or a full ref (manual: a tag needs refs/tags/) [default: the current git branch]

      --base <BASE>
          pull_request: the base branch

          [default: main]

      --changed <FILES>
          Comma-separated changed files [default: none for push and tag; for pull_request, `git diff --name-only BASE...HEAD`]

      --from-fork
          pull_request: the head branch is in a fork

      --schedule <NAME>
          schedule: the schedule's name (event.name)

  -h, --help
          Print help

Examples:
  kiln plan                                     a push of this branch
  kiln plan --event pull_request --base main    a pull request into main
  kiln plan --event tag --ref v1.2.0 --expand   a tag, with cache presets and templates expanded
```

## kiln schema

```text
Print a file's JSON Schema, for editors to complete and check it

Usage: kiln schema <FILE>

Arguments:
  <FILE>
          Which file's schema

          Possible values:
          - pipeline: .kiln/pipeline.yaml

Options:
  -h, --help
          Print help (see a summary with '-h')

Examples:
  kiln schema pipeline > .kiln/pipeline.schema.json
      then start .kiln/pipeline.yaml with
      # yaml-language-server: $schema=pipeline.schema.json
```

## kiln local

```text
Run a pipeline on this machine, in Docker containers: `kiln local run`

Usage: kiln local <COMMAND>

Commands:
  run   Run a pipeline on this machine, in Docker containers
  help  Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help
```

## kiln local run

```text
Run a pipeline on this machine, in Docker containers

Usage: kiln local run [OPTIONS]

Options:
  -f, --file <FILE>
          Pipeline file [default: .kiln/pipeline.yaml in the current directory or the repository root]

      --event-file <FILE>
          JSON file with a kiln.v1.Event; overrides the event flags below

      --event <EVENT>
          Event type

          [default: push]
          [possible values: push, pull_request, tag, manual, schedule]

      --ref <REF>
          Branch or tag name, or a full ref (manual: a tag needs refs/tags/) [default: the current git branch]

      --base <BASE>
          pull_request: the base branch

          [default: main]

      --changed <FILES>
          Comma-separated changed files [default: none for push and tag; for pull_request, `git diff --name-only BASE...HEAD`]

      --from-fork
          pull_request: the head branch is in a fork

      --schedule <NAME>
          schedule: the schedule's name (event.name)

      --job <NAME>
          Run only this job and the jobs it needs; repeat for several

  -j, --parallel <N>
          How many jobs run at once [default: the number of CPUs, up to 4]

      --no-cache
          Run every step: don't use or fill the step cache

      --keep-workspaces
          Keep job workspaces in the run directory, for debugging

      --files <DIR>
          Copy each job's `files:` into DIR/<job>/, and its `outputs:` into DIR/<job>.outputs.json, when the run ends

      --default-image <IMAGE>
          Image for jobs without `image:` (that don't target macOS or Windows)

          [default: debian:12-slim]

      --network <NAME>
          Docker network for job containers, e.g. `host` when containers on the default bridge network can't reach the internet

      --dind-image <IMAGE>
          Image of the Docker daemon that `docker: true` jobs get

          [env: KILN_DIND_IMAGE]
          [default: docker:29.9.2-dind]

      --secret <NAME=SOURCE>
          Where a secret the pipeline grants comes from: NAME=env:VAR, NAME=file:PATH or NAME=cmd:COMMAND; repeat for several. A granted secret without one is asked for on a terminal. Values must be 8 bytes or more, to be masked in the logs

      --identity <NAME=SOURCE>
          Where an OIDC token a step is granted with `identity:` comes from: NAME=cmd:COMMAND, run again before the token expires, or NAME=file:PATH, read again; NAME is the grant's name, `token` by default. Nothing signs tokens locally, so every grant needs one

      --service-logs
          Print services' output as it comes. Without it, a service's last lines are printed when its job fails; all of it is in the run's logs

  -h, --help
          Print help

Examples:
  kiln local run                   every job a push of this branch would run
  kiln local run --job test        test and the jobs it needs
  kiln local run --network host    when containers can't reach the internet
```

## kiln login

```text
Log in to a server through the browser and save a personal token, so other commands need neither --server nor KILN_TOKEN

Usage: kiln login [OPTIONS] [URL]

Arguments:
  [URL]
          The server's URL [default: --server or KILN_SERVER]

Options:
      --with-token
          Read a token from stdin instead of getting one through the browser: a personal token (kiln_pat_) or the admin token

      --web
          Get a token through the browser even without a terminal

      --role <ROLE>
          The most the token may do [default: the most your org role allows]

          Possible values:
          - read:   Read runs, logs and files
          - run:    Also trigger, cancel and rerun runs
          - manage: Also change project settings, secrets and schedules
          - owner:  Also the org's secrets, runners, members and settings

      --days <DAYS>
          How many days it lasts [default: 30, at most what the org allows]

      --no-open
          Print the address to open instead of opening a browser

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln login https://ci.example.com                     approve a token in the browser
  kiln login https://ci.example.com --org beta --role read
  echo "$TOKEN" | kiln login https://ci.example.com --with-token
```

## kiln logout

```text
Forget a saved server and revoke its personal tokens

Usage: kiln logout [URL]

Arguments:
  [URL]
          The server to forget [default: the current one]

Options:
  -h, --help
          Print help
```

## kiln token

```text
Personal tokens: create one through the browser, list and revoke them

Usage: kiln token [OPTIONS] <COMMAND>

Commands:
  create  Get a personal token through the browser and print it, once
  list    List your personal tokens in the org, without their secrets
  revoke  Revoke a personal token: it stops working at once
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln token create

```text
Get a personal token through the browser and print it, once

Usage: kiln token create [OPTIONS]

Options:
      --name <NAME>
          What it is for [default: kiln token on <this machine>]

      --role <ROLE>
          The most the token may do [default: the most your org role allows]

          Possible values:
          - read:   Read runs, logs and files
          - run:    Also trigger, cancel and rerun runs
          - manage: Also change project settings, secrets and schedules
          - owner:  Also the org's secrets, runners, members and settings

      --days <DAYS>
          How many days it lasts [default: 30, at most what the org allows]

      --no-open
          Print the address to open instead of opening a browser

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln token create --role run --days 7 > token.txt
  kiln token create --name deploy-bot --role read
```

## kiln token list

```text
List your personal tokens in the org, without their secrets

Usage: kiln token list [OPTIONS]

Options:
      --all
          Everyone's tokens in the org (owners only)

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln token revoke

```text
Revoke a personal token: it stops working at once

Usage: kiln token revoke [OPTIONS] <ID>

Arguments:
  <ID>
          The token's ID, from `kiln token list`

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln ui

```text
Open the server's web UI in a browser, already signed in

Usage: kiln ui [OPTIONS]

Options:
      --no-open
          Print the sign-in link instead of opening a browser: it works once, within a minute

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln run

```text
List, follow, trigger, rerun and cancel a server's runs

Usage: kiln run [OPTIONS] <COMMAND>

Commands:
  list     List recent runs: this checkout's project, or with --all the org's
  view     Show a run's jobs and, for failed ones, the failing step
  watch    Follow a run until it ends, then exit with its result
  logs     Print a run's job logs; -f follows them until the run ends
  trigger  Start a run: in a checkout, of HEAD on this branch
  rerun    Rerun an ended run's failed jobs, or all of them, as its next attempt
  cancel   Cancel a run
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

To run the pipeline on this machine instead: kiln local run
```

## kiln run list

```text
List recent runs: this checkout's project, or with --all the org's

Usage: kiln run list [OPTIONS]

Options:
      --project <PROJECT>
          Only this project's runs [default: this checkout's project]

      --all
          The whole org's runs, not only this checkout's project

      --branch <BRANCH>
          Only runs for this branch, or a full ref such as refs/tags/v1.0

      --limit <LIMIT>
          How many runs to show, newest first

          [default: 20]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln run list                         this project's runs
  kiln run list --all --branch main     the org's runs on main
  kiln run list -o json | jq '.runs[0]'
```

## kiln run view

```text
Show a run's jobs and, for failed ones, the failing step

Usage: kiln run view [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the newest run on this checkout's branch; outside a checkout, a picker]

Options:
  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln view                 the newest run on this branch
  kiln view kiln#12 -o json
```

## kiln run watch

```text
Follow a run until it ends, then exit with its result

Usage: kiln run watch [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the run of HEAD on this checkout's branch, waiting up to 30s for it]

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  git push && kiln watch && ./deploy   follow the push's run; deploy if it passed
  kiln watch kiln#12                   follow run 12 of project kiln
```

## kiln run logs

```text
Print a run's job logs; -f follows them until the run ends

Usage: kiln run logs [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the newest run on this checkout's branch; outside a checkout, a picker]

Options:
      --job <JOB>
          Only this job's log

  -f, --follow
          Keep following until the run ends

      --service <NAME>
          A service's log instead of the job's, for each job that has it

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln logs --job test      the newest run on this branch, one job
  kiln logs kiln#12 -f      follow a run until it ends
```

## kiln run trigger

```text
Start a run: in a checkout, of HEAD on this branch

Usage: kiln run trigger [OPTIONS]

Options:
      --repo <REPO>
          Repository URL, for example https://github.com/acme/app [default: this checkout's origin]

      --sha <SHA>
          Full commit SHA to build [default: this checkout's HEAD]

      --ref <REF>
          Branch or tag the run is for (main, refs/tags/v1.0) [default: this checkout's branch; with --repo, the repository's default branch]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln run trigger && kiln watch
  kiln run trigger --repo https://github.com/acme/app --sha <full SHA> --ref main
```

## kiln run rerun

```text
Rerun an ended run's failed jobs, or all of them, as its next attempt

Usage: kiln run rerun [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the newest run on this checkout's branch; outside a checkout, a picker]

Options:
      --all
          Rerun every job, not only the ones that didn't succeed and the jobs that need them

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln run cancel

```text
Cancel a run

Usage: kiln run cancel [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the newest run on this checkout's branch; outside a checkout, a picker]

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln logs

```text
Print a run's job logs; -f follows them until the run ends (kiln run logs)

Usage: kiln logs [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the newest run on this checkout's branch; outside a checkout, a picker]

Options:
      --job <JOB>
          Only this job's log

  -f, --follow
          Keep following until the run ends

      --service <NAME>
          A service's log instead of the job's, for each job that has it

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln logs --job test      the newest run on this branch, one job
  kiln logs kiln#12 -f      follow a run until it ends
```

## kiln watch

```text
Follow a run until it ends, then exit with its result (kiln run watch)

Usage: kiln watch [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the run of HEAD on this checkout's branch, waiting up to 30s for it]

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  git push && kiln watch && ./deploy   follow the push's run; deploy if it passed
  kiln watch kiln#12                   follow run 12 of project kiln
```

## kiln view

```text
Show a run's jobs and, for failed ones, the failing step (kiln run view)

Usage: kiln view [OPTIONS] [PROJECT#NUMBER]

Arguments:
  [PROJECT#NUMBER]
          The run, as <project>#<number>, for example kiln#12 [default: the newest run on this checkout's branch; outside a checkout, a picker]

Options:
  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln view                 the newest run on this branch
  kiln view kiln#12 -o json
```

## kiln runner

```text
Run jobs for a server, and manage runner registration tokens

Usage: kiln runner [OPTIONS] <COMMAND>

Commands:
  start    Run jobs for a Kiln server with kiln-runner (needs KILN_RUNNER_TOKEN to register)
  install  Install the server's own kiln-runner for this machine, for `kiln runner start`
  tokens   Create, list and revoke runner registration tokens
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln runner start

```text
Run jobs for a Kiln server with kiln-runner (needs KILN_RUNNER_TOKEN to register)

Usage: kiln runner start [OPTIONS] [ARGS]...

Arguments:
  [ARGS]...
          Arguments for `kiln-runner start`, such as --labels, --slots and --ephemeral

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Arguments after `start` go to `kiln-runner start`; `kiln runner start --help` lists them. Without kiln-runner on PATH, this installs the server's own build first: it asks on a terminal, and elsewhere needs `kiln runner install` first.

Examples:
  KILN_RUNNER_TOKEN=kiln_reg_… kiln runner start --server https://ci.example.com
  kiln runner start --labels linux,amd64,gpu --slots 2
  kiln runner start --ephemeral          take one job, then exit
```

## kiln runner install

```text
Install the server's own kiln-runner for this machine, for `kiln runner start`

Usage: kiln runner install [OPTIONS]

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln runner tokens

```text
Create, list and revoke runner registration tokens

Usage: kiln runner tokens [OPTIONS] <COMMAND>

Commands:
  create  Create a registration token and print its secret, once
  list    List registration tokens, without their secrets
  revoke  Delete a registration token; runners that used it keep running
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln runner tokens create

```text
Create a registration token and print its secret, once

Usage: kiln runner tokens create [OPTIONS]

Options:
      --pool <POOL>
          The pool runners join with it

          [default: default]

      --one-time
          It registers one runner only

      --expires-in <EXPIRES_IN>
          How long it works, such as 30m, 12h or 7d [default: forever]

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln runner tokens list

```text
List registration tokens, without their secrets

Usage: kiln runner tokens list [OPTIONS]

Options:
  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln runner tokens revoke

```text
Delete a registration token; runners that used it keep running

Usage: kiln runner tokens revoke [OPTIONS] <ID>

Arguments:
  <ID>
          The token's ID, from `kiln runner tokens list`

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln github

```text
Connect a Kiln server to GitHub: `kiln github setup` registers its GitHub App

Usage: kiln github [OPTIONS] <COMMAND>

Commands:
  setup  Register a GitHub App for a Kiln server (GitHub's manifest flow) and write its credentials for the server's config. --server is the server's public URL, which GitHub sends webhooks to
  help   Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln github setup

```text
Register a GitHub App for a Kiln server (GitHub's manifest flow) and write its credentials for the server's config. --server is the server's public URL, which GitHub sends webhooks to

Usage: kiln github setup [OPTIONS]

Options:
      --github-org <ORG>
          Register the App under this GitHub organization [default: your personal account]

      --name <NAME>
          The App's name, unique on GitHub (you can change it before creating the App) [default: Kiln and the server's host]

      --webhook-url <URL>
          Send webhooks here instead of to the server, such as a relay that forwards them to a server GitHub can't reach

      --github-url <GITHUB_URL>
          GitHub's URL (a GitHub Enterprise Server's, untested)

          [default: https://github.com]

      --out <DIR>
          Where to write github-app.pem and github-app.env

          [default: .]

      --no-browser
          Don't open a browser; print the URL to open instead

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln webhook

```text
See the webhook deliveries a server received

Usage: kiln webhook [OPTIONS] <COMMAND>

Commands:
  deliveries  List the webhook deliveries the server received, and what each did
  help        Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln webhook deliveries

```text
List the webhook deliveries the server received, and what each did

Usage: kiln webhook deliveries [OPTIONS]

Options:
      --limit <LIMIT>
          How many deliveries to show, newest first

          [default: 20]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule

```text
Run a project's pipeline on a cron: create, list, pause and run schedules

Usage: kiln schedule [OPTIONS] <COMMAND>

Commands:
  list     List schedules: when each fires next and what its last fire did
  view     Show one schedule
  create   Create a schedule; every pipeline runs on its project's schedules
  edit     Change a schedule; flags not given stay as they are
  delete   Delete a schedule; its runs stay
  pause    Stop a schedule firing until it is resumed
  resume   Resume a paused schedule from its next slot; missed slots don't run
  run      Run a schedule now, paused or not
  history  A schedule's fires, newest first: skipped and failed slots too
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule list

```text
List schedules: when each fires next and what its last fire did

Usage: kiln schedule list [OPTIONS]

Options:
      --project <PROJECT>
          Only this project's schedules [default: this checkout's project]

      --all
          The whole org's schedules, not only this checkout's project

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule view

```text
Show one schedule

Usage: kiln schedule view [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule create

```text
Create a schedule; every pipeline runs on its project's schedules

Usage: kiln schedule create [OPTIONS] --cron <CRON> <NAME>

Arguments:
  <NAME>
          Its name: event.name and KILN_SCHEDULE in its runs

Options:
      --cron <CRON>
          When it fires: five fields (minute hour day-of-month month day-of-week), H for a hashed value, or @hourly, @daily, @weekly, @monthly, @yearly

      --timezone <TIMEZONE>
          The IANA time zone the cron is read in

          [default: UTC]

      --branch <BRANCH>
          The branch it runs [default: the repository's default branch]

      --overlap <OVERLAP>
          What a run does while the previous one still runs

          [default: skip]

      --catch-up <CATCH_UP>
          How late a slot may still fire after the server was down: 1m to 7d

          [default: 1h]

      --only-if-changed
          Skip a slot when the branch hasn't moved since the last run

      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln schedule create nightly --cron '0 3 * * *'
  kiln schedule create nightly --cron 'H 3 * * 1-5' --timezone Europe/Berlin
  kiln schedule create release-check --cron @daily --branch release/1.x --only-if-changed

H in a field is one value hashed from the schedule, the same every time:
'H 3 * * *' fires at one fixed minute past 3, so schedules spread out.
```

## kiln schedule edit

```text
Change a schedule; flags not given stay as they are

Usage: kiln schedule edit [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --cron <CRON>
          When it fires

      --timezone <TIMEZONE>
          The IANA time zone

      --branch <BRANCH>
          The branch; "" for the repository's default branch

      --overlap <OVERLAP>
          What a run does while the previous one still runs

      --catch-up <CATCH_UP>
          How late a slot may still fire

      --only-if-changed <BOOL>
          Skip a slot when the branch hasn't moved

          [possible values: true, false]

      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule delete

```text
Delete a schedule; its runs stay

Usage: kiln schedule delete [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule pause

```text
Stop a schedule firing until it is resumed

Usage: kiln schedule pause [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule resume

```text
Resume a paused schedule from its next slot; missed slots don't run

Usage: kiln schedule resume [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule run

```text
Run a schedule now, paused or not

Usage: kiln schedule run [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln schedule history

```text
A schedule's fires, newest first: skipped and failed slots too

Usage: kiln schedule history [OPTIONS] <NAME>

Arguments:
  <NAME>
          The schedule's name

Options:
      --limit <LIMIT>
          How many fires to show, newest first

          [default: 20]

      --project <PROJECT>
          The project [default: this checkout's project]

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln secret

```text
Store secrets on a server for pipelines to use: set, list and delete them; values are never shown

Usage: kiln secret [OPTIONS] <COMMAND>

Commands:
  list    List secrets, without values: what this checkout's project sees, or the whole org's
  set     Store a secret, or replace its value
  edit    Change a secret's rule, keeping its value
  delete  Delete a secret
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln secret list

```text
List secrets, without values: what this checkout's project sees, or the whole org's

Usage: kiln secret list [OPTIONS]

Options:
      --project <PROJECT>
          What this project's runs see: its secrets and the org's [default: this checkout's project]

      --all
          The whole org's secrets

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln secret set

```text
Store a secret, or replace its value

Usage: kiln secret set [OPTIONS] <NAME>

Arguments:
  <NAME>
          The secret's name, as pipelines grant it: secrets: [NAME]

Options:
      --file <PATH>
          Read the value from this file, as it is

      --rule <CEL>
          Release it only to runs this CEL rule holds for, such as 'event.is_default_branch'; "" for none [default: the current rule]

      --component <NAME>
          Release it only to steps running this published component (such as kiln/deploy), with no env: or dir: of their own; repeat for several [default: the current ones]

      --no-components
          Release it to any step granted it again

      --project <PROJECT>
          The project [default: this checkout's project]

      --org-wide
          An org-wide secret, for every project that has none of the same name

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

The value is read from --file, else from stdin, else asked for:
  kiln secret set NPM_TOKEN < token.txt
  gh auth token | kiln secret set GH_TOKEN --org-wide
  kiln secret set DEPLOY_KEY --file deploy_key --rule 'event.is_default_branch'

From stdin, one trailing newline is dropped; a --file is taken as it is.
A rule is CEL over the run's event; the secret is released only to runs it
holds for.
```

## kiln secret edit

```text
Change a secret's rule, keeping its value

Usage: kiln secret edit [OPTIONS] <--rule <CEL>|--no-rule> <NAME>

Arguments:
  <NAME>
          The secret's name

Options:
      --rule <CEL>
          The new rule: CEL over the run's event

      --no-rule
          Remove the rule: release it to every run of its projects

      --project <PROJECT>
          The project [default: this checkout's project]

      --org-wide
          An org-wide secret, for every project that has none of the same name

  -o, --output <OUTPUT>
          Output format

          Possible values:
          - table: Columns for people
          - json:  The API's JSON
          - yaml:  The API's fields as YAML

          [default: table]

  -h, --help
          Print help (see a summary with '-h')

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln secret delete

```text
Delete a secret

Usage: kiln secret delete [OPTIONS] <NAME>

Arguments:
  <NAME>
          The secret's name, such as NPM_TOKEN

Options:
      --project <PROJECT>
          The project [default: this checkout's project]

      --org-wide
          An org-wide secret, for every project that has none of the same name

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]
```

## kiln component

```text
Write, test and publish step components, and lock the published ones a pipeline uses (kiln.lock)

Usage: kiln component <COMMAND>

Commands:
  init     Write a new component: a component.yaml with an example, and an entrypoint script
  test     Run a component's examples (`examples:` in its component.yaml) on this machine, and check the outputs and exports they expect
  publish  Publish a component to an OCI registry, signed with a P-256 key (design/components.md, section 8)
  update   Resolve the published components the pipeline uses and write kiln.lock: the highest version in each range that is signed and, for third-party components, 3 days old
  help     Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help
```

## kiln component init

```text
Write a new component: a component.yaml with an example, and an entrypoint script

Usage: kiln component init [OPTIONS] <DIR>

Arguments:
  <DIR>
          The component's directory, in the repository

Options:
      --runs <RUNS>
          How it runs

          Possible values:
          - job:       Inside the job's container, so it can change the job (setup, auth)
          - container: In a container of its own, out of reach of the job's other steps

          [default: job]

  -h, --help
          Print help (see a summary with '-h')

Examples:
  kiln component init .kiln/components/setup-tool
  kiln component init .kiln/components/notify --runs container
```

## kiln component test

```text
Run a component's examples (`examples:` in its component.yaml) on this machine, and check the outputs and exports they expect

Usage: kiln component test [OPTIONS] [DIR]

Arguments:
  [DIR]
          The component's directory, in the repository

          [default: .]

Options:
      --image <IMAGE>
          The image the example jobs run in

          [default: debian:12-slim]

      --network <NAME>
          Docker network for the containers, e.g. `host`

      --secret <NAME=SOURCE>
          Where a secret the component needs comes from: NAME=env:VAR, NAME=file:PATH or NAME=cmd:COMMAND; repeat for several

  -h, --help
          Print help

Examples:
  kiln component test .kiln/components/setup-tool
  kiln component test .kiln/components/notify --secret SLACK_TOKEN=env:SLACK_TOKEN
```

## kiln component publish

```text
Publish a component to an OCI registry, signed with a P-256 key (design/components.md, section 8)

Usage: kiln component publish [OPTIONS] --to <REPOSITORY:VERSION> [DIR]

Arguments:
  [DIR]
          The component's directory, in the repository

          [default: .]

Options:
      --to <REPOSITORY:VERSION>
          Where to publish: a repository with its registry host, and an exact semver version

      --key <FILE>
          A P-256 private key in PEM to sign with

      --no-sign
          Publish without a signature (for cosign sign, or a source policy allows unsigned)

  -h, --help
          Print help

Examples:
  kiln component publish components/setup-go --to ghcr.io/acme/components/setup-go:1.2.0 --key signing.pem
  kiln component publish . --to localhost:5000/tools/notify:0.1.0 --no-sign

The key is a P-256 key in PEM (openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256).
For a keyless signature, publish with --no-sign from GitHub or GitLab CI and run
`cosign sign` (v3) on the printed digest. Credentials come from ~/.docker/config.json
(without credential helpers), or KILN_REGISTRY_AUTH=user:token for the --to registry.
```

## kiln component update

```text
Resolve the published components the pipeline uses and write kiln.lock: the highest version in each range that is signed and, for third-party components, 3 days old

Usage: kiln component update [OPTIONS] [REFS]...

Arguments:
  [REFS]...
          Only these components (as `uses:` writes them); default: all

Options:
  -f, --file <FILE>
          Pipeline file [default: .kiln/pipeline.yaml in the current directory or the repository root]

      --signer <SIGNER>
          Who may sign the third-party components: key:<PEM file>, keyless:<issuer>=<identity glob>, or unsigned; repeat for several

      --now
          Take versions younger than the cooldown, for an urgent fix

      --reason <TEXT>
          Why the cooldown was skipped; recorded in kiln.lock

      --verify
          Change nothing; fail if kiln.lock isn't what update would write

  -h, --help
          Print help

Server options:
      --server <URL>
          Kiln server URL

          [env: KILN_SERVER]

      --org <ORG>
          Org [default: the server's org]

          [env: KILN_ORG]

      --ca-cert <FILE>
          A CA certificate (PEM) to trust for the server, besides the system's

          [env: KILN_CA_CERT]

      --insecure-http
          Allow plain http to a server on another machine. Tokens then cross the network in the clear: only for networks you trust

          [env: KILN_INSECURE_HTTP]

Examples:
  kiln component update
  kiln component update kiln/setup-go@v1
  kiln component update ghcr.io/acme/deploy@v3 --signer keyless:https://token.actions.githubusercontent.com=https://github.com/acme/*/.github/workflows/release.yml@refs/tags/*
  kiln component update --now --reason "CVE-2026-1234 fix"
  kiln component update --verify      in CI: fail if kiln.lock isn't current

A locked version whose tag now points at another digest is refused: a moved
tag is a probable compromise, not an update.
```

## kiln completion

```text
Print the line that turns on shell completion, with run numbers and job names from the server

Usage: kiln completion <SHELL>

Arguments:
  <SHELL>
          The shell

          [possible values: bash, zsh, fish, elvish, powershell]

Options:
  -h, --help
          Print help

Examples:
  source <(kiln completion bash)    try it in this shell
  kiln completion zsh >> ~/.zshrc   for every new shell
```

## kiln version

```text
Print the version

Usage: kiln version

Options:
  -h, --help
          Print help
```
