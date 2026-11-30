// A run list's filters (design/ui.md, section 5). They live in the URL's
// search params, so a filtered list can be shared, and go to the server as
// the run lists' query parameters: lists page by cursor through thousands
// of runs, so filtering in the browser wouldn't do.
import type { Schemas } from '~/api/client'

export const STATES = ['failed', 'running', 'waiting', 'passed', 'cancelled'] as const
export type State = (typeof STATES)[number]
export const TRIGGERS = ['push', 'pull_request', 'tag', 'schedule', 'manual'] as const
export type Trigger = (typeof TRIGGERS)[number]

export interface RunFilters {
  /** Text: `#12`, a SHA prefix, or part of a branch or title. */
  q?: string | undefined
  status?: State[] | undefined
  /** Only this branch. */
  branch?: string | undefined
  /** Leave out branches this glob matches, such as `renovate/*`. */
  not?: string | undefined
  trigger?: Trigger | undefined
  mine?: boolean | undefined
  /** On org-wide lists: only this project. */
  project?: string | undefined
}

const str = (v: unknown) => (typeof v === 'string' && v.trim() !== '' ? v.trim() : undefined)

/** `f` without its unset filters, for the URL. */
export function clean(f: RunFilters): RunFilters {
  return Object.fromEntries(
    Object.entries(f).filter(([, v]) => v !== undefined && !(Array.isArray(v) && v.length === 0)),
  ) as RunFilters
}

/** Filters from search params, dropping what isn't one. */
export function parseFilters(search: Record<string, unknown>): RunFilters {
  const f: RunFilters = {}
  const q = str(search.q)
  if (q) f.q = q
  const status = (Array.isArray(search.status) ? search.status : str(search.status)?.split(','))
    ?.map((s) => String(s).trim())
    .filter((s): s is State => (STATES as readonly string[]).includes(s))
  if (status?.length) f.status = [...new Set(status)]
  const branch = str(search.branch)
  if (branch) f.branch = branch
  const not = str(search.not)
  if (not) f.not = not
  const trigger = str(search.trigger)
  if (trigger && (TRIGGERS as readonly string[]).includes(trigger)) f.trigger = trigger as Trigger
  if (search.mine === true || search.mine === 'true') f.mine = true
  const project = str(search.project)
  if (project) f.project = project
  return f
}

/** The run list endpoint's query parameters for `f`. */
export function filtersToQuery(f: RunFilters) {
  return {
    ...(f.q ? { q: f.q } : {}),
    ...(f.status?.length ? { status: f.status.join(',') } : {}),
    ...(f.branch ? { ref: f.branch } : {}),
    ...(f.not ? { branch_not: f.not } : {}),
    ...(f.trigger ? { trigger: f.trigger } : {}),
    ...(f.mine ? { mine: true } : {}),
    ...(f.project ? { project: f.project } : {}),
  }
}

/** Whether any filter is set (a project scope alone isn't one). */
export function filtered(f: RunFilters): boolean {
  return Boolean(f.q || f.status?.length || f.branch || f.not || f.trigger || f.mine)
}

export const shortRef = (ref: string) => ref.replace(/^refs\/(heads|tags)\//, '')

/** The pull request number in a `refs/pull/<n>/head` or merge-request ref. */
export function pullNumber(ref: string): number | null {
  const m = /^refs\/(?:pull|merge-requests)\/(\d+)\//.exec(ref)
  return m ? Number(m[1]) : null
}

/** What started a run, in words: "push by maya", "pull request #418". */
export function triggerText(run: Pick<Schemas['Run'], 'trigger' | 'actor' | 'ref'>): string {
  const by = run.actor ? ` by ${run.actor}` : ''
  switch (run.trigger) {
    case 'push':
      return `push${by}`
    case 'tag':
      return `tag${by}`
    case 'pull_request': {
      const n = pullNumber(run.ref)
      return n ? `pull request #${n}` : 'pull request'
    }
    case 'schedule':
      return 'schedule'
    case 'manual':
      return `manual${by}`
    default:
      return run.trigger
  }
}

export const stateLabels: Record<State, string> = {
  failed: 'Failed',
  running: 'Running',
  waiting: 'Waiting',
  passed: 'Passed',
  cancelled: 'Cancelled',
}

export const triggerLabels: Record<Trigger, string> = {
  push: 'Push',
  pull_request: 'Pull request',
  tag: 'Tag',
  schedule: 'Schedule',
  manual: 'Manual',
}
