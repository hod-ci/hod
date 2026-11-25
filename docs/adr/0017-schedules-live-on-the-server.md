# 0017. Schedules live on the server, not in the pipeline

**Status:** Accepted · **Date:** 2026-11-25

## Context
Nightly builds, ecosystem runs and scans need runs that start from a clock. CI tools put schedules in one of two places (research for [scheduling.md](../design/scheduling.md), 2026-11-25):

- **In the pipeline file, synced from git.** GitHub Actions (default branch only), Azure Pipelines (re-read on pushes and new branches) and Jenkins (`triggers { cron() }`). The server has to learn of a schedule from a push, and each tool has failure modes for it: Jenkins registers a cron only when the job runs, and keeps firing a removed one until the next build; GitHub's schedules go missing without a sign and are tied to whoever last edited the cron; in Azure, schedules in the UI override the file's and the file's return only after a push.
- **On the server, created through the UI or API.** GitLab, Buildkite, Woodpecker, Drone, and CircleCI, which moved its schedules out of `config.yml` into "schedule triggers" because the actor and the restricted contexts couldn't be controlled from the file. The pipeline file only says what a scheduled run does (`$CI_PIPELINE_SOURCE == "schedule"`). The cost is that schedule changes aren't reviewed in git; teams that want them as code use Terraform.

Kiln's server reads a pipeline only when an event comes. Schedules in the file would need a sync on every push to every branch that may hold one, a check at fire time, and a way to seed repositories that never push.

## Decision
- **A schedule is a server object**, per org and project like other per-org data ([ADR-0011](0011-multi-org.md)): created, changed, paused and deleted through the API and `kiln schedules`. `on: schedule` in a pipeline is an error that says so.
- **Every pipeline runs on its project's schedules**, like a manual run. Jobs pick what runs with `event.type == "schedule"` and `event.name`, the schedule's name.
- Fire times are five-field cron in an IANA time zone, with Jenkins' `H`. A schedule's `overlap` is its runs' concurrency group, and the server fires each slot once across servers.

## Consequences
- Nothing to sync: no push is needed for a schedule to exist, change or stop, and any branch can have one.
- Schedule changes aren't reviewed in pull requests. The org config repo can later declare schedules that the server applies into the same table, as forge connections will be (forges.md, section 1), so there is still one source.
- A name in `event.name == "..."` isn't checked against the server's schedules when the pipeline compiles; a typo means the job never runs on that schedule. `kiln schedules` shows each schedule's last fire, and creating one compiles the pipeline and warns about what would stop its runs.
- Scheduled runs act as `schedule`, not as whoever created the schedule, so nothing stops when that person leaves (GitLab's "take ownership"). Service accounts come with RBAC (KIL-46).
