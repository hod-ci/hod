// The run's jobs as a list: the graph's accessible twin, and what screen
// readers and keyboards use (design/ui.md, section 6). Arrow keys,
// Home and End move between jobs; Enter opens one.
import { Link } from '@tanstack/react-router'
import type { KeyboardEvent } from 'react'
import type { Schemas } from '~/api/client'
import { jobLook, type Look, StatusIcon } from '~/components/StatusBadge'
import { useNow } from '~/lib/clock'
import { cn } from '~/lib/cn'
import { isLive, jobDetail } from './jobs'

type Run = Schemas['Run']

/** The open job's bar on the row's left edge, in its tone. */
const toneBar: Record<Look['tone'], string> = {
  failed: 'shadow-failed',
  running: 'shadow-running',
  passed: 'shadow-passed',
  waiting: 'shadow-waiting',
  skipped: 'shadow-strong',
  flaky: 'shadow-flaky',
}

export function JobList({ org, run, selected }: { org: string; run: Run; selected?: string }) {
  const jobs = run.jobs ?? []
  const now = useNow(jobs.some(isLive))
  const onKeyDown = (e: KeyboardEvent<HTMLUListElement>) => {
    const links = [...e.currentTarget.querySelectorAll<HTMLAnchorElement>('a[data-job]')]
    const i = links.indexOf(document.activeElement as HTMLAnchorElement)
    const to =
      e.key === 'ArrowDown'
        ? Math.min(links.length - 1, i + 1)
        : e.key === 'ArrowUp'
          ? Math.max(0, i - 1)
          : e.key === 'Home'
            ? 0
            : e.key === 'End'
              ? links.length - 1
              : -1
    if (to < 0) return
    e.preventDefault()
    links[to]?.focus()
  }
  return (
    <ul
      aria-label="Jobs"
      className="grid gap-1 sm:grid-cols-2 lg:grid-cols-3"
      onKeyDown={onKeyDown}
    >
      {jobs.map((j) => {
        const look = jobLook(j.status, j.result, j.allowed)
        const on = j.name === selected
        return (
          <li key={j.id}>
            <Link
              data-job={j.name}
              to="/$org/$project/runs/$number/jobs/$job"
              params={{ org, project: run.project, number: run.number, job: j.name }}
              aria-current={on ? 'page' : undefined}
              tabIndex={on || (!selected && j === jobs[0]) ? 0 : -1}
              className={cn(
                'flex h-9 items-center gap-2 rounded-md px-2 text-[13px] hover:bg-hover',
                on && `bg-raised shadow-[inset_2px_0_0] ${toneBar[look.tone]}`,
              )}
            >
              <StatusIcon look={look} />
              <span className="min-w-0 truncate">{j.name}</span>
              <span className="ml-auto shrink-0 font-mono text-[11px] text-faint">
                {jobDetail(j, now)}
              </span>
            </Link>
          </li>
        )
      })}
    </ul>
  )
}
