// A run's or job's state: always a mark and a word beside the colour, never
// colour alone (design/ui.md, section 2). The marks are brush-drawn, from
// the mockups' Soot and Clay tiles: ✓ passed, ✕ failed, an open ring
// running, three fading dots waiting.
import type { ReactNode } from 'react'
import type { Schemas } from '~/api/client'
import { cn } from '~/lib/cn'

export type Tone = 'passed' | 'failed' | 'running' | 'waiting' | 'skipped' | 'flaky'

/** Which brush mark a state draws. */
export type Mark = 'passed' | 'failed' | 'running' | 'waiting' | 'skipped' | 'cancelled' | 'warning'

export interface Look {
  label: string
  tone: Tone
  mark: Mark
  spin?: boolean
}

/** How a run looks: where it is, and once ended, how it ended. */
export function runLook(status: Schemas['RunStatus'], result?: Schemas['RunResult'] | null): Look {
  switch (status) {
    case 'queued':
      return { label: 'Queued', tone: 'waiting', mark: 'waiting' }
    case 'waiting':
      return { label: 'Waiting', tone: 'waiting', mark: 'waiting' }
    case 'running':
      return { label: 'Running', tone: 'running', mark: 'running', spin: true }
    case 'canceling':
      return { label: 'Canceling', tone: 'skipped', mark: 'cancelled' }
    case 'ended':
      switch (result) {
        case 'success':
          return { label: 'Passed', tone: 'passed', mark: 'passed' }
        case 'failure':
          return { label: 'Failed', tone: 'failed', mark: 'failed' }
        case 'cancelled':
          return { label: 'Cancelled', tone: 'skipped', mark: 'cancelled' }
        default:
          return { label: 'Ended', tone: 'skipped', mark: 'skipped' }
      }
    default:
      return { label: status, tone: 'skipped', mark: 'warning' }
  }
}

/** How a job looks. A failure its `allow_failure:` allows isn't red. */
export function jobLook(
  status: Schemas['JobStatus'],
  result?: Schemas['JobResult'] | null,
  allowed?: boolean,
): Look {
  switch (status) {
    case 'pending':
      return { label: 'Pending', tone: 'skipped', mark: 'skipped' }
    case 'waiting':
      return { label: 'Waiting', tone: 'waiting', mark: 'waiting' }
    case 'queued':
      return { label: 'Queued', tone: 'waiting', mark: 'waiting' }
    case 'assigned':
      return { label: 'Starting', tone: 'running', mark: 'running', spin: true }
    case 'running':
      return { label: 'Running', tone: 'running', mark: 'running', spin: true }
    case 'canceling':
      return { label: 'Canceling', tone: 'skipped', mark: 'cancelled' }
    case 'ended':
      switch (result) {
        case 'success':
          return { label: 'Passed', tone: 'passed', mark: 'passed' }
        case 'failure':
          return allowed
            ? { label: 'Failed, allowed', tone: 'skipped', mark: 'warning' }
            : { label: 'Failed', tone: 'failed', mark: 'failed' }
        case 'error':
          return { label: 'Error', tone: 'failed', mark: 'failed' }
        case 'timed_out':
          return { label: 'Timed out', tone: 'failed', mark: 'failed' }
        case 'cancelled':
          return { label: 'Cancelled', tone: 'skipped', mark: 'cancelled' }
        case 'skipped':
          return { label: 'Skipped', tone: 'skipped', mark: 'skipped' }
        default:
          return { label: 'Ended', tone: 'skipped', mark: 'skipped' }
      }
    default:
      return { label: status, tone: 'skipped', mark: 'warning' }
  }
}

/** How a step looks; `null` is a step still running. */
export function stepLook(
  outcome: Schemas['StepOutcome'] | null | undefined,
  allowed?: boolean,
): Look {
  switch (outcome) {
    case null:
    case undefined:
      return { label: 'Running', tone: 'running', mark: 'running', spin: true }
    case 'success':
      return { label: 'Passed', tone: 'passed', mark: 'passed' }
    case 'cached':
      return { label: 'Cached', tone: 'passed', mark: 'passed' }
    case 'failure':
      return allowed
        ? { label: 'Failed, allowed', tone: 'skipped', mark: 'warning' }
        : { label: 'Failed', tone: 'failed', mark: 'failed' }
    case 'timed_out':
      return { label: 'Timed out', tone: 'failed', mark: 'failed' }
    case 'cancelled':
      return { label: 'Cancelled', tone: 'skipped', mark: 'cancelled' }
    case 'skipped':
      return { label: 'Skipped', tone: 'skipped', mark: 'skipped' }
    default:
      return { label: outcome, tone: 'skipped', mark: 'warning' }
  }
}

/** Worse first: the order a group of jobs shows its state in. */
export const toneRank: Record<Tone, number> = {
  failed: 0,
  running: 1,
  waiting: 2,
  flaky: 3,
  passed: 4,
  skipped: 5,
}

/**
 * A brush mark in an 18×18 box, drawn in `currentColor`. The strokes are
 * the mockups' vector paths; round caps stand in for their ink brush.
 */
export function BrushMark({
  mark,
  size = 16,
  className,
  label,
}: {
  mark: Mark
  size?: number
  className?: string
  /** For screen readers; without it the mark is decoration. */
  label?: string
}) {
  return (
    <svg
      role="img"
      aria-label={label ?? ''}
      aria-hidden={label ? undefined : true}
      viewBox="0 0 18 18"
      width={size}
      height={size}
      className={cn('shrink-0', className)}
      fill="none"
      stroke="currentColor"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      {markShapes[mark]}
    </svg>
  )
}

const ink = { strokeWidth: 2.6 }

const markShapes: Record<Mark, ReactNode> = {
  failed: (
    <>
      <path {...ink} d="M3 3C7.5 6.5 11 10.5 15 15" />
      <path {...ink} d="M15 3C11 7 7 11 3 15" />
    </>
  ),
  passed: <path {...ink} d="M2 9.5C3.5 10.5 5 12.5 6.5 15.5C8 11 11.5 6.5 16.5 2.5" />,
  running: (
    <path
      {...ink}
      d="M10 1.5C14.5 1.5 16.5 5 16.5 9C16.5 13.5 13 16.5 9 16.5C4.5 16.5 1.5 13 1.5 9C1.5 5 4 2 7 1.8"
    />
  ),
  waiting: (
    <g stroke="none" fill="currentColor">
      <circle cx="3" cy="9" r="2" />
      <circle cx="9" cy="9" r="2" opacity="0.7" />
      <circle cx="15" cy="9" r="2" opacity="0.4" />
    </g>
  ),
  skipped: <path {...ink} d="M4 9.2C7 8.8 11 8.8 14 9.2" />,
  cancelled: (
    <>
      <circle cx="9" cy="9" r="7.2" strokeWidth={1.6} opacity={0.6} />
      <path {...ink} d="M4.5 13.5C7.5 10.5 10.5 7.5 13.5 4.5" />
    </>
  ),
  warning: (
    <>
      <path {...ink} d="M9 3C9 6 9 8 9 10.5" />
      <circle cx="9" cy="14.8" r="1.4" fill="currentColor" stroke="none" />
    </>
  ),
}

const spinning = 'animate-spin [animation-duration:1.6s]'

/** A state's mark alone, coloured, with its label for screen readers. */
export function StatusIcon({
  look,
  size = 14,
  className,
}: {
  look: Look
  size?: number
  className?: string
}) {
  return (
    <BrushMark
      mark={look.mark}
      label={look.label}
      size={size}
      className={cn(iconTones[look.tone], look.spin && spinning, className)}
    />
  )
}

export const iconTones: Record<Tone, string> = {
  passed: 'text-passed',
  failed: 'text-failed',
  running: 'text-running',
  waiting: 'text-waiting',
  skipped: 'text-skipped',
  flaky: 'text-flaky',
}

const tones: Record<Tone, string> = {
  passed: 'text-passed',
  failed: 'text-failed border-failed/40 bg-failed-bg',
  running: 'text-running border-running/40 bg-running-bg',
  waiting: 'text-waiting',
  skipped: 'text-skipped',
  flaky: 'text-flaky',
}

export function StatusBadge({ look, className }: { look: Look; className?: string }) {
  return (
    <span
      className={cn(
        'inline-flex h-6 items-center gap-1.5 rounded-full border border-transparent px-2 text-[12px] font-medium',
        tones[look.tone],
        className,
      )}
    >
      <BrushMark mark={look.mark} size={13} className={cn(look.spin && spinning)} />
      {look.label}
    </span>
  )
}
