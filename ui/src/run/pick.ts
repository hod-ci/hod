// Which job a run page opens on when the URL names none: the first that
// failed, else one that's running, else the first; and, in follow mode,
// which job it moves to as the run goes on (design/ui.md, section 3).
import type { Schemas } from '~/api/client'

type Job = Schemas['Job']

const failed = (j: Job) =>
  j.status === 'ended' &&
  (j.result === 'failure' || j.result === 'error' || j.result === 'timed_out') &&
  !j.allowed

const running = (j: Job) => j.status === 'running' || j.status === 'assigned'

/** The job follow mode moves to: the first that failed, else one that's
 * running, else none, so a page whose jobs are all queued or passed
 * stays where it is. */
export function followJob(jobs: readonly Job[]): Job | undefined {
  return jobs.find(failed) ?? jobs.find(running)
}

export function pickJob(jobs: readonly Job[]): Job | undefined {
  return followJob(jobs) ?? jobs[0]
}
