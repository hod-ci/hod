// What the job graph and list say about a job.
import type { Schemas } from '~/api/client'
import { between, duration } from '~/lib/duration'

type Job = Schemas['Job']

/** The second line under a job's name: how long, or why it isn't running. */
export function jobDetail(j: Job, now: number): string {
  switch (j.status) {
    case 'running':
    case 'assigned':
      return duration(between(j.started_at, null, now))
    case 'ended': {
      if (j.result === 'skipped' || j.result === 'cancelled') return j.reason || j.result
      const d = between(j.started_at, j.finished_at, now)
      return d == null ? (j.result ?? '') : duration(d)
    }
    default:
      return j.reason || j.status
  }
}

/** Whether `j` might still change, so its time counts up. */
export const isLive = (j: Job) => j.status !== 'ended'
