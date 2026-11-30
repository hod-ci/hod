// Keeps the org's cached runs live from the event stream: a run hint
// updates the cached list in place (a new run is added at the top) and
// any cached run page; a job hint updates its run page's job and refetches
// the job's steps if they're shown; and
// every (re)connect or `resync` refetches the org's queries, since nothing
// is replayed (docs/design/ui.md, section 4).
import { useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useEffect, useState } from 'react'
import type { Schemas } from '~/api/client'
import { projectsQuery, recentRunsQuery } from '~/api/queries'
import { setServerTime } from '~/lib/clock'
import { type Applied, applyJobHint, applyRunHintToRun } from './runHints'
import { follow } from './stream'
import { Versions } from './versions'

type RunPage = Schemas['RunPage']
type Run = Schemas['Run']
type RunHint = Schemas['RunHint']
type JobHint = Schemas['JobHint']

/** Applies a run hint to a cached page of runs, newest first. */
export function applyRunHint(page: RunPage, hint: RunHint, org: string): RunPage {
  const i = page.runs.findIndex((r) => r.id === hint.id)
  const fields = {
    status: hint.status,
    result: hint.result ?? null,
    attempt: hint.attempt,
    started_at: hint.started_at ?? null,
    finished_at: hint.finished_at ?? null,
    version: hint.version,
  }
  if (i >= 0) {
    const old = page.runs[i] as Run
    if ((old.version ?? 0) >= hint.version) return page
    const runs = page.runs.slice()
    runs[i] = { ...old, ...fields }
    return { ...page, runs }
  }
  // A run the list hasn't seen: shown at once with what the hint says; the
  // next refetch fills in the rest (its commit, ref and trigger).
  const added: Run = {
    id: hint.id,
    org,
    project: hint.project,
    number: hint.number,
    repo_url: '',
    sha: '',
    ref: '',
    trigger: '',
    created_at: hint.started_at ?? new Date().toISOString(),
    ...fields,
  }
  const runs = [added, ...page.runs].sort((a, b) => b.created_at.localeCompare(a.created_at))
  return { ...page, runs }
}

/** Follows `org`'s events while mounted; returns whether the stream is live. */
export function useOrgEvents(org: string): boolean {
  const qc = useQueryClient()
  const navigate = useNavigate()
  const [live, setLive] = useState(false)
  useEffect(() => {
    const versions = new Versions()
    const runsKey = recentRunsQuery(org).queryKey
    let missing = false
    /** Applies `f` to every cached run page of run `id`. */
    const forRunPages = (
      id: string,
      f: (run: Run) => Applied,
      after?: (key: readonly unknown[]) => void,
    ) => {
      const pages = qc.getQueriesData<Run>({
        queryKey: ['orgs', org, 'projects'],
        predicate: (q) => q.queryKey.at(-1) === 'run',
      })
      for (const [key, run] of pages) {
        if (!run || run.id !== id) continue
        const r = f(run)
        if (r.kind === 'set') qc.setQueryData(key, r.run)
        else if (r.kind === 'refetch') void qc.invalidateQueries({ queryKey: key })
        after?.(key)
      }
    }
    return follow({
      url: `/api/v1/orgs/${encodeURIComponent(org)}/events`,
      onStatus: setLive,
      onSync: (serverTime) => {
        setServerTime(serverTime)
        missing = false
        void qc.invalidateQueries({ queryKey: ['orgs', org] })
      },
      onHint: (kind, data) => {
        if (kind === 'job') {
          const hint = data as JobHint
          if (!versions.accept(hint.id, hint.version)) return
          forRunPages(
            hint.run,
            (run) => applyJobHint(run, hint),
            (key) => {
              // Its steps and attempts, where a page shows them.
              void qc.invalidateQueries({ queryKey: [...key.slice(0, -1), 'jobs', hint.name] })
            },
          )
          return
        }
        if (kind !== 'run') return
        const hint = data as RunHint
        if (!versions.accept(hint.id, hint.version)) return
        forRunPages(hint.id, (run) => applyRunHintToRun(run, hint))
        // A project's first run creates it: list the projects again.
        const projects = qc.getQueryData(projectsQuery(org).queryKey)
        if (projects && !projects.projects.some((p) => p.name === hint.project)) {
          void qc.invalidateQueries({ queryKey: projectsQuery(org).queryKey })
        }
        const page = qc.getQueryData(runsKey)
        if (!page) return
        const next = applyRunHint(page, hint, org)
        qc.setQueryData(runsKey, next)
        // A run new to the list: fetch its details soon, once.
        if (!page.runs.some((r) => r.id === hint.id) && !missing) {
          missing = true
          setTimeout(() => {
            missing = false
            void qc.invalidateQueries({ queryKey: runsKey })
          }, 1000)
        }
      },
      onUnauthorized: () => {
        const { pathname, search, hash } = window.location
        void navigate({ to: '/login', search: { next: pathname + search + hash } })
      },
    })
  }, [org, qc, navigate])
  return live
}
