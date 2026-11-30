# 0010. The engine stays on threads; async lives at the network edges

**Status:** Accepted · **Date:** 2026-11-19

## Context
`kiln-engine` runs a pipeline with one OS thread per job (a few at a time), and its executors start `docker` and host processes and stream their output on threads (docs/design/execution.md). The server and the runner's network loop need async Rust, because connect-rust is built on hyper and tokio. Porting the engine to tokio would mean one concurrency model, but it buys little: the engine never has more than a handful of concurrent jobs, all heavy work happens in child processes, and `tokio::process` has the same cleanup problems as threads (grandchildren holding pipes, `Drop` skipped on SIGKILL), plus cancellation by dropping futures. Tokio's guidance is to keep bounded blocking work in `spawn_blocking` and long-lived blocking work on dedicated threads.

## Decision
- `kiln-engine` and `kiln-executor` stay synchronous, using threads, channels and the cancel flag they use today. `kiln local run` uses them unchanged.
- The **server** is async (tokio). It never runs the engine. Compiling and planning a pipeline is short, CPU-bound work and runs in `spawn_blocking`.
- The **runner** draws the async boundary at the process boundary:
  - `kiln-runner start`, the supervisor, is async. It does all network calls and holds the credentials.
  - Each job runs in a child process, `kiln-runner job`, that uses the synchronous engine. It has no network access and no credentials.
  - The two talk over a pipe with length-prefixed protobuf messages. The job sends run events, and asks for step-cache lookups and blob uploads and downloads. The supervisor answers those requests.
  - Cancellation is SIGTERM to the job process, which takes the engine's existing Ctrl-C path.
- The engine gets one new trait for step-cache and output storage. The local implementation is today's disk store. In the runner, the implementation asks the supervisor over the pipe.

## Consequences
- The engine that `kiln local run` uses and the one CI uses stay the same code, with no rewrite.
- User code in a job can't read the runner credential, because the job process doesn't have it.
- Two concurrency models in one workspace, and a small protocol between the supervisor and the job process.
- We'll reconsider if the engine has to run many jobs inside one long-lived process, or gains network-heavy features (streaming caches, service containers talking to the server). The port would be confined to the engine, behind the `Executor`, `Reporter` and storage traits.
