// Keeps the org's cached runs live from the event stream: a run hint
// updates the cached list in place (a new run is added at the top) and
// any cached run page; a job hint updates its run page's job and refetches
// the job's steps if they're shown; a project hint, for a project just
// created, refetches the project list and the repositories "Add
// repository" offers (KIL-166); and
// every (re)connect or `resync` refetches the org's queries, since nothing
// is replayed (design/ui.md, section 4).
import { type InfiniteData, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useEffect, useState } from 'react'
import type { Schemas } from '~/api/client'
import { forgesKey, projectsQuery, recentRunsQuery, runListKey } from '~/api/queries'
import { setServerTime } from '~/lib/clock'
import type { RunFilters } from '~/lib/runFilters'
import { patchHistory, patchJobInPages, patchRunInPages } from './listHints'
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
    // Refetches that wait a second, so a burst of new runs costs one each.
    const soon = new Map<string, ReturnType<typeof setTimeout>>()
    const later = (name: string, key: readonly unknown[]) => {
      if (soon.has(name)) return
      soon.set(
        name,
        setTimeout(() => {
          soon.delete(name)
          void qc.invalidateQueries({ queryKey: key })
        }, 1000),
      )
    }
    type Lists = InfiniteData<RunPage, unknown>
    // What a refetch has already been asked for: a run a list lacks is
    // fetched for once per state it reaches (it may match a status filter
    // only once it ends), and a run a history lacks once, so a busy org's
    // runs that a list or history leaves out don't refetch it on every hint.
    const listAsked = new Set<string>()
    const historyAsked = new Set<string>()
    /**
     * Applies `f` to every cached run list; with `hint`, refetches them if
     * one that could show the run lacks it and it is newer than its runs of
     * that project.
     */
    const forLists = (f: (data: Lists) => { data: Lists; known: boolean }, hint?: RunHint) => {
      let unknown = false
      for (const [key, data] of qc.getQueriesData<Lists>({ queryKey: runListKey(org) })) {
        if (!data) continue
        const p = f(data)
        if (p.data !== data) qc.setQueryData(key, p.data)
        if (p.known || !hint) continue
        const filters = key[3] as RunFilters | undefined
        if (filters?.project && filters.project !== hint.project) continue
        const newest = Math.max(
          0,
          ...data.pages
            .flatMap((pg) => pg.runs.filter((r) => r.project === hint.project))
            .map((r) => r.number),
        )
        if (hint.number > newest) unknown = true
      }
      if (!unknown || !hint) return
      const asked = `${hint.id}:${hint.status}:${hint.result ?? ''}`
      if (listAsked.has(asked)) return
      listAsked.add(asked)
      later('lists', runListKey(org))
    }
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
    const stop = follow({
      url: `/api/v1/orgs/${encodeURIComponent(org)}/events`,
      onStatus: setLive,
      onSync: (serverTime) => {
        setServerTime(serverTime)
        missing = false
        void qc.invalidateQueries({ queryKey: ['orgs', org] })
        // A stream also ends when roles change: the session says the new ones.
        void qc.invalidateQueries({ queryKey: ['session'] })
      },
      onHint: (kind, data) => {
        if (kind === 'project') {
          void qc.invalidateQueries({ queryKey: projectsQuery(org).queryKey })
          void qc.invalidateQueries({ queryKey: forgesKey(org) })
          return
        }
        if (kind === 'job') {
          const hint = data as JobHint
          if (!versions.accept(hint.id, hint.version)) return
          forLists((d) => patchJobInPages(d, hint))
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
        forLists((d) => patchRunInPages(d, hint), hint)
        // A project's first run creates it, and a new run may join its
        // history: list the projects again.
        const projectsKey = projectsQuery(org).queryKey
        const projects = qc.getQueryData(projectsKey)
        if (projects) {
          const p = patchHistory(projects, hint)
          if (p.data !== projects) qc.setQueryData(projectsKey, p.data)
          const project = projects.projects.find((x) => x.name === hint.project)
          const newest = project?.history?.[0]?.number ?? 0
          if (!project || (!p.known && hint.number > newest && !historyAsked.has(hint.id))) {
            historyAsked.add(hint.id)
            later('projects', projectsKey)
          }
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
    return () => {
      stop()
      for (const t of soon.values()) clearTimeout(t)
    }
  }, [org, qc, navigate])
  return live
}
