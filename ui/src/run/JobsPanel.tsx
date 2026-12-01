// The run's jobs, above the selected job's steps and log. `j` and `k`
// move to the next and previous job from anywhere on the page. While the
// run is live, Follow keeps the job shown on the one running (or failed).
import { useNavigate } from '@tanstack/react-router'
import { LocateFixed } from 'lucide-react'
import { useEffect, useState } from 'react'
import type { Schemas } from '~/api/client'
import { cn } from '~/lib/cn'
import { JobGraph } from './graph/JobGraph'
import { JobList } from './JobList'

type View = 'graph' | 'list'
const VIEW_KEY = 'kiln.jobs.view'
const savedView = (): View => {
  try {
    return localStorage.getItem(VIEW_KEY) === 'list' ? 'list' : 'graph'
  } catch {
    return 'graph'
  }
}

type Run = Schemas['Run']

export function JobsPanel({
  org,
  run,
  selected,
  follow,
}: {
  org: string
  run: Run
  selected?: string
  follow: boolean
}) {
  useJobKeys(org, run, selected)
  const navigate = useNavigate()
  const live = run.status !== 'ended'
  const setFollow = (on: boolean) =>
    void navigate({
      to: '.',
      search: (s: Record<string, unknown>) => {
        const { follow: _, ...rest } = s
        return on ? { ...rest, follow: true } : rest
      },
      replace: true,
    })
  const [view, setView] = useState<View>(savedView)
  const pick = (v: View) => {
    try {
      localStorage.setItem(VIEW_KEY, v)
    } catch {}
    setView(v)
  }
  const sel = selected ? { selected } : {}
  return (
    <section
      aria-label="Jobs"
      className="relative overflow-hidden rounded-xl border border-subtle bg-canvas"
    >
      <div className="absolute top-2 right-2 z-10 flex items-center gap-2 text-[12px]">
        {live && (
          <button
            type="button"
            aria-pressed={follow}
            onClick={() => setFollow(!follow)}
            title="Show the running job, or the failed one, as the run goes on"
            className={cn(
              'inline-flex h-[26px] items-center gap-1 rounded-md border border-subtle bg-surface px-2 text-secondary hover:text-primary',
              follow && 'bg-raised text-running hover:text-running',
            )}
          >
            <LocateFixed size={12} aria-hidden />
            Follow
          </button>
        )}
        <fieldset className="flex rounded-md border border-subtle bg-surface p-0.5">
          <legend className="sr-only">Show jobs as</legend>
          {(['graph', 'list'] as const).map((v) => (
            <button
              key={v}
              type="button"
              aria-pressed={view === v}
              onClick={() => pick(v)}
              className={cn(
                'rounded px-2 py-0.5 text-secondary capitalize hover:text-primary',
                view === v && 'bg-raised text-primary',
              )}
            >
              {v}
            </button>
          ))}
        </fieldset>
      </div>
      {view === 'graph' ? (
        <JobGraph org={org} run={run} {...sel} />
      ) : (
        <div className={cn('p-2', live ? 'pr-48' : 'pr-28')}>
          <JobList org={org} run={run} {...sel} />
        </div>
      )}
    </section>
  )
}

/** Whether a key press belongs to a field, not to the page's shortcuts. */
export const typing = (e: KeyboardEvent) =>
  e.metaKey ||
  e.ctrlKey ||
  e.altKey ||
  (e.target instanceof HTMLElement &&
    (e.target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName)))

function useJobKeys(org: string, run: Run, selected?: string) {
  const navigate = useNavigate()
  useEffect(() => {
    const jobs = run.jobs ?? []
    const onKey = (e: KeyboardEvent) => {
      if (typing(e) || (e.key !== 'j' && e.key !== 'k')) return
      const i = jobs.findIndex((j) => j.name === selected)
      const next = jobs[Math.max(0, Math.min(jobs.length - 1, i + (e.key === 'j' ? 1 : -1)))]
      if (!next || next.name === selected) return
      e.preventDefault()
      void navigate({
        to: '/$org/$project/runs/$number/jobs/$job',
        params: { org, project: run.project, number: run.number, job: next.name },
      })
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [org, run, selected, navigate])
}
