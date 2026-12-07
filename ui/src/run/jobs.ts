// What the job graph says about a job.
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

/** A short note beside a step's name. In a job that ran out of memory
 * (`code` `oom`), the step that exited non-zero with a reason is the one:
 * its reason says what the kernel killed. A step that couldn't run (a bad
 * `dir:`) also ends `failure` with a reason, but without an exit code. */
export function stepTag(
  s: { outcome?: string | null; reason: string; exit_code?: number | null },
  code: string | null | undefined,
) {
  if (s.outcome === 'cached') return 'cached'
  if (code === 'oom' && s.outcome === 'failure' && s.exit_code != null && s.reason)
    return 'out of memory'
  return undefined
}
