// Applying hints to the cached run lists and project histories (design/ui.md,
// section 5). A list is patched in place by run ID; a run it hasn't seen
// may or may not match its filters, which only the server knows, so the
// caller refetches it.
import type { InfiniteData } from '@tanstack/react-query'
import type { Schemas } from '~/api/client'
import { applyJobHint } from './runHints'

type RunPage = Schemas['RunPage']
type RunHint = Schemas['RunHint']
type JobHint = Schemas['JobHint']
type ProjectList = Schemas['ProjectList']

export interface Patched<T> {
  data: T
  /** The hint's run was in it. */
  known: boolean
}

/** A run hint applied to the pages of a run list. */
export function patchRunInPages(
  data: InfiniteData<RunPage, unknown>,
  hint: RunHint,
): Patched<InfiniteData<RunPage, unknown>> {
  let known = false
  let changed = false
  const pages = data.pages.map((page) => {
    const i = page.runs.findIndex((r) => r.id === hint.id)
    if (i < 0) return page
    known = true
    const old = page.runs[i]
    if (!old || (old.version ?? 0) >= hint.version) return page
    changed = true
    const runs = page.runs.slice()
    runs[i] = {
      ...old,
      status: hint.status,
      result: hint.result ?? null,
      attempt: hint.attempt,
      started_at: hint.started_at ?? null,
      finished_at: hint.finished_at ?? null,
      version: hint.version,
    }
    return { ...page, runs }
  })
  return { data: changed ? { ...data, pages } : data, known }
}

/** A job hint applied to the job pills of a run list. */
export function patchJobInPages(
  data: InfiniteData<RunPage, unknown>,
  hint: JobHint,
): Patched<InfiniteData<RunPage, unknown>> {
  let known = false
  let changed = false
  const pages = data.pages.map((page) => {
    const i = page.runs.findIndex((r) => r.id === hint.run)
    const run = page.runs[i]
    if (!run) return page
    known = true
    const r = applyJobHint(run, hint)
    if (r.kind !== 'set') return page
    changed = true
    const runs = page.runs.slice()
    runs[i] = r.run
    return { ...page, runs }
  })
  return { data: changed ? { ...data, pages } : data, known }
}

/** A run hint applied to its project's history, if it holds that run. */
export function patchHistory(list: ProjectList, hint: RunHint): Patched<ProjectList> {
  let known = false
  const projects = list.projects.map((p) => {
    if (p.name !== hint.project || !p.history) return p
    const i = p.history.findIndex((h) => h.number === hint.number)
    if (i < 0) return p
    known = true
    const history = p.history.slice()
    history[i] = {
      number: hint.number,
      status: hint.status,
      result: hint.result ?? null,
      attempt: hint.attempt,
      started_at: hint.started_at ?? null,
      finished_at: hint.finished_at ?? null,
    }
    return { ...p, history }
  })
  return { data: known ? { ...list, projects } : list, known }
}
