// Runs as the mockups' list (design/ui.md, section 5): a mark, the title,
// a line with the project, number, branch, commit and what started it, one
// pill per job, the duration and when. Lists group by day.
import { Link } from '@tanstack/react-router'
import { GitBranch, Tag } from 'lucide-react'
import { useEffect, useRef } from 'react'
import type { Schemas } from '~/api/client'
import { useNow } from '~/lib/clock'
import { cn } from '~/lib/cn'
import { between, duration } from '~/lib/duration'
import { shortRef, triggerText } from '~/lib/runFilters'
import { ago } from '~/lib/time'
import { iconTones, jobLook, runLook, StatusIcon } from './StatusBadge'

type Run = Schemas['Run']

export { shortRef }

export function RunList({
  org,
  runs,
  showProject = false,
  groupByDay = false,
  selected = -1,
  onSelect,
}: {
  org: string
  runs: readonly Run[]
  /** Org-wide lists name each run's project. */
  showProject?: boolean
  groupByDay?: boolean
  /** The row the keys have selected. */
  selected?: number
  onSelect?: (i: number) => void
}) {
  const live = runs.some((r) => r.status !== 'ended')
  const now = useNow(live)
  const groups = groupByDay
    ? byDay(runs, now)
    : [{ label: '', runs: runs.map((r, i) => ({ r, i })) }]
  return (
    <div className="overflow-hidden rounded-xl border border-subtle bg-surface">
      {groups.map((g) => (
        <section key={g.label || 'all'} aria-label={g.label || undefined}>
          {g.label && (
            <div className="flex items-baseline gap-2 border-subtle border-b bg-canvas px-4 py-1.5 text-[11px]">
              <span className="font-medium text-secondary uppercase tracking-wide">{g.label}</span>
              <span className="text-faint">{groupSummary(g.runs.map((x) => x.r))}</span>
            </div>
          )}
          <ul className="divide-y divide-subtle">
            {g.runs.map(({ r, i }) => (
              <RunRow
                key={r.id}
                org={org}
                run={r}
                now={now}
                showProject={showProject}
                selected={i === selected}
                onFocus={() => onSelect?.(i)}
              />
            ))}
          </ul>
        </section>
      ))}
    </div>
  )
}

/** When the run last went back to the queue: a rerun re-queues its jobs, so
 * the newest `queued_at` among unfinished jobs, else when it was created. */
export function queuedSince(run: Run): string {
  let since = run.created_at
  for (const j of run.jobs ?? []) {
    if (j.status !== 'ended' && j.queued_at && Date.parse(j.queued_at) > Date.parse(since)) {
      since = j.queued_at
    }
  }
  return since
}

function RunRow({
  org,
  run,
  now,
  showProject,
  selected,
  onFocus,
}: {
  org: string
  run: Run
  now: number
  showProject: boolean
  selected: boolean
  onFocus: () => void
}) {
  const look = runLook(run.status, run.result)
  const ref = useRef<HTMLAnchorElement>(null)
  useEffect(() => {
    if (selected) ref.current?.scrollIntoView({ block: 'nearest' })
  }, [selected])
  const took = between(run.started_at, run.finished_at, now)
  const queued = run.status === 'queued' || run.status === 'waiting'
  const RefIcon = run.ref.startsWith('refs/tags/') ? Tag : GitBranch
  return (
    <li>
      <Link
        ref={ref}
        to="/$org/$project/runs/$number"
        params={{ org, project: run.project, number: run.number }}
        onFocus={onFocus}
        data-list-row
        data-selected={selected || undefined}
        className={cn(
          'grid grid-cols-[20px_minmax(0,1fr)_auto] items-center gap-x-3 px-4 py-2.5 outline-none transition-colors hover:bg-raised focus-visible:bg-raised sm:grid-cols-[20px_minmax(0,1fr)_auto_5.5rem_6.5rem]',
          selected && 'bg-raised shadow-[inset_2px_0_0_var(--color-accent)]',
        )}
      >
        <StatusIcon look={look} size={18} />
        <span className="min-w-0">
          <span className="block truncate font-medium text-[14px] text-primary">
            {run.title || `Run #${run.number}`}
          </span>
          <span className="mt-0.5 flex min-w-0 items-center gap-x-3 overflow-hidden whitespace-nowrap font-mono text-[12px] text-faint">
            {showProject && <span className="text-secondary">{run.project}</span>}
            <span>#{run.number}</span>
            {run.ref && (
              <span className="inline-flex min-w-0 items-center gap-1">
                <RefIcon size={11} aria-hidden className="shrink-0" />
                <span className="truncate">{shortRef(run.ref)}</span>
              </span>
            )}
            {run.sha && <span>{run.sha.slice(0, 7)}</span>}
            {run.trigger && <span className="truncate">{triggerText(run)}</span>}
          </span>
        </span>
        <JobPills jobs={run.jobs ?? []} />
        <span
          className={cn(
            'hidden text-right font-mono text-[12.5px] sm:block',
            run.status === 'running' ? 'text-running' : 'text-secondary',
          )}
        >
          {took == null ? '—' : duration(took)}
        </span>
        <span className="hidden text-right text-[12.5px] text-faint sm:block">
          {run.status === 'running'
            ? 'running'
            : queued
              ? `queued ${duration(between(queuedSince(run), null, now))}`
              : ago(run.finished_at ?? run.created_at, now)}
        </span>
      </Link>
    </li>
  )
}

const MAX_PILLS = 8

/** One pill per job, coloured by its state, its name in the tooltip. */
function JobPills({ jobs }: { jobs: readonly Schemas['Job'][] }) {
  if (jobs.length === 0) return <span />
  const summary = jobs.map((j) => `${j.name}: ${jobLook(j.status, j.result, j.allowed).label}`)
  return (
    <span className="flex items-center gap-[3px]" title={summary.join('\n')}>
      <span className="sr-only">{summary.join(', ')}</span>
      {jobs.slice(0, MAX_PILLS).map((j) => {
        const look = jobLook(j.status, j.result, j.allowed)
        return (
          <span
            key={j.id}
            aria-hidden
            className={cn(
              'h-[9px] w-[13px] rounded-[5px_3px_5px_3px] bg-current',
              iconTones[look.tone],
              look.tone === 'skipped' && 'opacity-40',
              look.tone === 'running' && 'animate-pulse',
            )}
          />
        )
      })}
      {jobs.length > MAX_PILLS && (
        <span aria-hidden className="ml-0.5 font-mono text-[11px] text-faint">
          +{jobs.length - MAX_PILLS}
        </span>
      )}
    </span>
  )
}

interface Group {
  label: string
  runs: { r: Run; i: number }[]
}

/** Runs by the day they were created, in the browser's time zone. */
export function byDay(runs: readonly Run[], now: number): Group[] {
  const day = (t: number) => new Date(t).toDateString()
  const today = day(now)
  const yesterday = day(now - 86_400_000)
  const groups: Group[] = []
  runs.forEach((r, i) => {
    const t = Date.parse(r.created_at)
    const d = day(t)
    const label =
      d === today
        ? 'Today'
        : d === yesterday
          ? 'Yesterday'
          : new Date(t).toLocaleDateString(undefined, {
              weekday: 'short',
              month: 'short',
              day: 'numeric',
            })
    const last = groups.at(-1)
    if (last?.label === label) last.runs.push({ r, i })
    else groups.push({ label, runs: [{ r, i }] })
  })
  return groups
}

function groupSummary(runs: readonly Run[]): string {
  const failed = runs.filter((r) => r.result === 'failure').length
  const n = `${runs.length} run${runs.length === 1 ? '' : 's'}`
  return failed ? `${n} · ${failed} failed` : n
}
