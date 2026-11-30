// Which job a run page opens on when the URL names none: the first that
// failed, else one that's running, else the first (docs/design/ui.md,
// section 3).
import type { Schemas } from '~/api/client'

type Job = Schemas['Job']

const failed = (j: Job) =>
  j.status === 'ended' &&
  (j.result === 'failure' || j.result === 'error' || j.result === 'timed_out') &&
  !j.allowed

const running = (j: Job) => j.status === 'running' || j.status === 'assigned'

export function pickJob(jobs: readonly Job[]): Job | undefined {
  return jobs.find(failed) ?? jobs.find(running) ?? jobs[0]
}
