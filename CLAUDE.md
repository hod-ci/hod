# Notes for Claude Code

Start with CONTRIBUTING.md (setup, tests, dev environment) and ARCHITECTURE.md.

## Parallel sessions: one worktree each

Several sessions often work on this repo at once. Each one works in its own git worktree, never in another session's tree.

- Start a task with [worktrunk](https://worktrunk.dev): `wt switch -c <task> -x claude`. It creates a sibling worktree (`../modern-jenkins.<task>`) branched from local `main`.
- Finish with `wt merge` from inside the worktree: it rebases onto local `main`, fast-forwards it, and removes the worktree. Merges keep every commit (`[merge] squash = false` in the worktrunk user config), one commit per step.
- Before committing, run `git status` and stage your own files by path. `wt merge` commits everything left in the tree.
- Each worktree has its own `target/`. Never point two trees at one `CARGO_TARGET_DIR` or `build-dir`: build-script output holds absolute paths and leaks between trees. Sharing compiled dependencies is sccache's job, set up per machine.
- Shared per machine: the test services (`dev/start-test-services.sh`) are fine to share, because tests make their own databases and users. The dev stack (`just db`, `just dev`, `just dev-runner`, `.dev/`) runs from one tree only. Don't run the full `just test` in two trees at once: the runner e2e tests are timing-sensitive under load.
- Builds share memory and job slots across trees. On the maintainer's machine, `cargo` on PATH is a wrapper that runs every build in one memory-capped systemd slice and draws from one 8-slot jobserver, so don't call `~/.cargo/bin/cargo` directly or start long builds in several trees at once. If builds stall waiting for jobs, slots leaked from a killed build: `systemctl --user restart cargo-jobserver` while nothing is building.
- After a rebase, regenerate `.sqlx/` (`just sqlx-prepare`) and `api/openapi.json` (`just openapi`) instead of merging them by hand.
