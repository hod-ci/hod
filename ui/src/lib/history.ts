// What a project's history says (design/ui.md, section 5): how often the
// default branch passes, how long it is failing for, how long a run takes.
import type { Schemas } from '~/api/client'
import { between } from './duration'

export type HistoryRun = Schemas['HistoryRun']

export interface HistoryStats {
  /** Ended runs that passed, in percent, rounded; `null` before any ended. */
  passing: number | null
  /** How many of the newest ended runs failed in a row. */
  failingFor: number
  /** The median duration of ended runs, in milliseconds. */
  median: number | null
}

const ended = (r: HistoryRun) => r.status === 'ended' && r.result !== 'cancelled'

/** Stats over `runs`, newest first. Cancelled runs say nothing either way. */
export function historyStats(runs: readonly HistoryRun[]): HistoryStats {
  const done = runs.filter(ended)
  const passed = done.filter((r) => r.result === 'success').length
  let failingFor = 0
  for (const r of done) {
    if (r.result !== 'failure') break
    failingFor++
  }
  const durations = done
    .map((r) => between(r.started_at, r.finished_at, 0))
    .filter((d): d is number => d != null)
    .sort((a, b) => a - b)
  const mid = durations.length >> 1
  const at = (i: number) => durations[i] ?? 0
  const median =
    durations.length === 0 ? null : durations.length % 2 ? at(mid) : (at(mid - 1) + at(mid)) / 2
  return {
    passing: done.length ? Math.round((passed / done.length) * 100) : null,
    failingFor,
    median,
  }
}

/** A project's state from its history: what its status pill says. */
export function projectState(
  runs: readonly HistoryRun[] | null | undefined,
): 'failing' | 'running' | 'waiting' | 'passing' | 'cancelled' | 'none' {
  const newest = runs?.[0]
  if (!newest) return 'none'
  if (newest.status === 'running' || newest.status === 'canceling') return 'running'
  if (newest.status === 'queued' || newest.status === 'waiting') return 'waiting'
  const last = runs.find(ended)
  if (!last) return 'cancelled'
  return last.result === 'failure' ? 'failing' : 'passing'
}
