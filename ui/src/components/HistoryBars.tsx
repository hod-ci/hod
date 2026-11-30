// A branch's last runs as glazed bars (design/ui.md, section 5): height
// from the duration, the status colour, near-matte with a slight darkening
// at the foot. The shelf under them turns red under the current failing
// stretch; the newest run glows. A run that passed only when rerun is green
// with a red base: Kiln shows retries, it doesn't judge flakiness.
import { useNavigate } from '@tanstack/react-router'
import { useId } from 'react'
import { useNow } from '~/lib/clock'
import { between, duration } from '~/lib/duration'
import type { HistoryRun } from '~/lib/history'
import { runLook } from './StatusBadge'

const toneVar: Record<string, string> = {
  passed: 'var(--color-passed)',
  failed: 'var(--color-failed)',
  running: 'var(--color-running)',
  waiting: 'var(--color-waiting)',
  skipped: 'var(--color-skipped)',
  flaky: 'var(--color-flaky)',
}

export function HistoryBars({
  runs,
  org,
  project,
  slots = 24,
  height = 64,
  className,
}: {
  /** Newest first, as the API gives them. */
  runs: readonly HistoryRun[]
  org: string
  project: string
  /** How many bars the strip has room for; empty ones are left blank. */
  slots?: number
  height?: number
  className?: string
}) {
  const id = useId()
  const navigate = useNavigate()
  const live = runs.some((r) => r.status === 'running')
  const now = useNow(live)
  const oldestFirst = [...runs].slice(0, slots).reverse()
  const durations = oldestFirst.map((r) => between(r.started_at, r.finished_at, now))
  const longest = Math.max(1, ...durations.map((d) => d ?? 0))

  // The newest runs that failed in a row, skipping one still going.
  let failing = 0
  for (const r of [...oldestFirst].reverse()) {
    // Cancelled runs say nothing either way, as in historyStats.
    if (r.status !== 'ended' || r.result === 'cancelled') continue
    if (r.result !== 'failure') break
    failing++
  }
  let failingFrom = oldestFirst.length
  for (let seen = 0, i = oldestFirst.length - 1; i >= 0 && seen < failing; i--) {
    failingFrom = i
    if (oldestFirst[i]?.status === 'ended' && oldestFirst[i]?.result !== 'cancelled') seen++
  }

  const w = 100 / slots
  const bar = w * 0.62
  const top = 6
  const shelf = height - 10
  const usable = shelf - top
  const offset = slots - oldestFirst.length

  return (
    <svg
      viewBox={`0 0 100 ${height}`}
      preserveAspectRatio="none"
      className={className}
      style={{ height }}
    >
      <title>{`Last ${runs.length} runs, newest last`}</title>
      <defs>
        <linearGradient id={`${id}-foot`} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0.6" stopColor="black" stopOpacity="0" />
          <stop offset="1" stopColor="black" stopOpacity="0.16" />
        </linearGradient>
        <filter id={`${id}-glow`} x="-200%" y="-50%" width="500%" height="200%">
          <feGaussianBlur stdDeviation="1.6" />
        </filter>
      </defs>
      <line
        x1="0"
        x2="100"
        y1={shelf + 1}
        y2={shelf + 1}
        stroke="var(--color-subtle)"
        strokeWidth="1.2"
        vectorEffect="non-scaling-stroke"
      />
      {failing > 0 && (
        <line
          x1={(offset + failingFrom) * w}
          x2="100"
          y1={shelf + 1}
          y2={shelf + 1}
          stroke="var(--color-failed)"
          strokeWidth="2"
          vectorEffect="non-scaling-stroke"
        />
      )}
      {oldestFirst.map((r, i) => {
        const look = runLook(r.status, r.result)
        const d = durations[i]
        const h = d == null ? 3 : Math.max(4, (d / longest) * usable)
        const x = (offset + i) * w + (w - bar) / 2
        const y = shelf - h
        const colour = toneVar[look.tone]
        const retried = r.result === 'success' && r.attempt > 1
        const newest = i === oldestFirst.length - 1
        const label = `#${r.number} · ${look.label}${retried ? ' on a rerun' : ''}${d != null ? ` · ${duration(d)}` : ''}`
        const href = `/${org}/${project}/runs/${r.number}`
        return (
          <a
            key={r.number}
            href={href}
            aria-label={label}
            onClick={(e) => {
              if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return
              e.preventDefault()
              void navigate({
                to: '/$org/$project/runs/$number',
                params: { org, project, number: r.number },
              })
            }}
          >
            <title>{label}</title>
            {newest && (
              <rect
                x={x - bar * 0.3}
                y={y}
                width={bar * 1.6}
                height={h}
                rx={bar / 3}
                fill="var(--color-fire-hot)"
                opacity="0.25"
                filter={`url(#${id}-glow)`}
              />
            )}
            <rect x={x} y={y} width={bar} height={h} rx={bar / 4} fill={colour} />
            {retried && (
              <rect
                x={x}
                y={shelf - Math.min(h, 4)}
                width={bar}
                height={Math.min(h, 4)}
                fill="var(--color-failed)"
              />
            )}
            <rect x={x} y={y} width={bar} height={h} rx={bar / 4} fill={`url(#${id}-foot)`} />
            {/* A barely visible reflection under the shelf. */}
            <rect
              x={x}
              y={shelf + 2.5}
              width={bar}
              height={Math.min(h * 0.25, 5)}
              rx={bar / 4}
              fill={colour}
              opacity="0.08"
            />
            {/* Room to hover and click, whatever the bar's height. */}
            <rect x={(offset + i) * w} y="0" width={w} height={height} fill="transparent" />
            {newest && (
              <circle
                cx={x + bar / 2}
                cy={height - 2.2}
                r="1.1"
                fill="var(--color-accent)"
                vectorEffect="non-scaling-stroke"
              />
            )}
          </a>
        )
      })}
    </svg>
  )
}
