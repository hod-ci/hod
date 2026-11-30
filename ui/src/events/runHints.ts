// Applying hints to a cached run with its jobs (the run page's data). A
// hint older than what the cache holds changes nothing; one the cache
// can't apply (a new attempt, a job it doesn't know) asks for a refetch.
import type { Schemas } from '~/api/client'

type Run = Schemas['Run']
type RunHint = Schemas['RunHint']
type JobHint = Schemas['JobHint']

/** What to do with a cached run: keep it, replace it, or fetch it again. */
export type Applied = { kind: 'same' } | { kind: 'set'; run: Run } | { kind: 'refetch' }

export function applyRunHintToRun(run: Run, hint: RunHint): Applied {
  if (run.id !== hint.id || (run.version ?? 0) >= hint.version) return { kind: 'same' }
  // A new attempt resets jobs the hint says nothing about.
  if (hint.attempt !== run.attempt) return { kind: 'refetch' }
  return {
    kind: 'set',
    run: {
      ...run,
      status: hint.status,
      result: hint.result ?? null,
      started_at: hint.started_at ?? null,
      finished_at: hint.finished_at ?? null,
      version: hint.version,
    },
  }
}

export function applyJobHint(run: Run, hint: JobHint): Applied {
  if (run.id !== hint.run) return { kind: 'same' }
  const jobs = run.jobs ?? []
  const i = jobs.findIndex((j) => j.id === hint.id)
  if (i < 0) return { kind: 'refetch' }
  const old = jobs[i] as Schemas['Job']
  if ((old.version ?? 0) >= hint.version) return { kind: 'same' }
  const next = jobs.slice()
  next[i] = {
    ...old,
    status: hint.status,
    result: hint.result ?? null,
    attempt: hint.attempt,
    started_at: hint.started_at ?? null,
    finished_at: hint.finished_at ?? null,
    version: hint.version,
  }
  return { kind: 'set', run: { ...run, jobs: next } }
}
