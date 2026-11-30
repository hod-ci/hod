// The run's jobs, above the selected job's steps and log. `j` and `k`
// move to the next and previous job from anywhere on the page.
import { useNavigate } from '@tanstack/react-router'
import { useEffect } from 'react'
import type { Schemas } from '~/api/client'
import { JobList } from './JobList'

type Run = Schemas['Run']

export function JobsPanel({ org, run, selected }: { org: string; run: Run; selected?: string }) {
  useJobKeys(org, run, selected)
  return (
    <section aria-label="Jobs" className="rounded-xl border border-subtle bg-canvas p-2">
      <JobList org={org} run={run} {...(selected ? { selected } : {})} />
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
