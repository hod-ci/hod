// A run's or job's state: always an icon and a word beside the colour,
// never colour alone (docs/design/ui.md, section 2). Running is cyan, as
// ember is the accent.
import {
  Ban,
  CircleCheck,
  CircleDashed,
  CircleX,
  Clock,
  LoaderCircle,
  type LucideIcon,
  TriangleAlert,
} from 'lucide-react'
import type { Schemas } from '~/api/client'
import { cn } from '~/lib/cn'

export type Tone = 'passed' | 'failed' | 'running' | 'waiting' | 'skipped' | 'flaky'

export interface Look {
  label: string
  tone: Tone
  icon: LucideIcon
  spin?: boolean
}

/** How a run looks: where it is, and once ended, how it ended. */
export function runLook(status: Schemas['RunStatus'], result?: Schemas['RunResult'] | null): Look {
  switch (status) {
    case 'queued':
      return { label: 'Queued', tone: 'waiting', icon: Clock }
    case 'waiting':
      return { label: 'Waiting', tone: 'waiting', icon: Clock }
    case 'running':
      return { label: 'Running', tone: 'running', icon: LoaderCircle, spin: true }
    case 'canceling':
      return { label: 'Canceling', tone: 'skipped', icon: Ban }
    case 'ended':
      switch (result) {
        case 'success':
          return { label: 'Passed', tone: 'passed', icon: CircleCheck }
        case 'failure':
          return { label: 'Failed', tone: 'failed', icon: CircleX }
        case 'cancelled':
          return { label: 'Cancelled', tone: 'skipped', icon: Ban }
        default:
          return { label: 'Ended', tone: 'skipped', icon: CircleDashed }
      }
    default:
      return { label: status, tone: 'skipped', icon: TriangleAlert }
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
      return { label: 'Pending', tone: 'skipped', icon: CircleDashed }
    case 'waiting':
      return { label: 'Waiting', tone: 'waiting', icon: Clock }
    case 'queued':
      return { label: 'Queued', tone: 'waiting', icon: Clock }
    case 'assigned':
      return { label: 'Starting', tone: 'running', icon: LoaderCircle, spin: true }
    case 'running':
      return { label: 'Running', tone: 'running', icon: LoaderCircle, spin: true }
    case 'canceling':
      return { label: 'Canceling', tone: 'skipped', icon: Ban }
    case 'ended':
      switch (result) {
        case 'success':
          return { label: 'Passed', tone: 'passed', icon: CircleCheck }
        case 'failure':
          return allowed
            ? { label: 'Failed, allowed', tone: 'skipped', icon: TriangleAlert }
            : { label: 'Failed', tone: 'failed', icon: CircleX }
        case 'error':
          return { label: 'Error', tone: 'failed', icon: CircleX }
        case 'timed_out':
          return { label: 'Timed out', tone: 'failed', icon: CircleX }
        case 'cancelled':
          return { label: 'Cancelled', tone: 'skipped', icon: Ban }
        case 'skipped':
          return { label: 'Skipped', tone: 'skipped', icon: CircleDashed }
        default:
          return { label: 'Ended', tone: 'skipped', icon: CircleDashed }
      }
    default:
      return { label: status, tone: 'skipped', icon: TriangleAlert }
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
      return { label: 'Running', tone: 'running', icon: LoaderCircle, spin: true }
    case 'success':
      return { label: 'Passed', tone: 'passed', icon: CircleCheck }
    case 'cached':
      return { label: 'Cached', tone: 'passed', icon: CircleCheck }
    case 'failure':
      return allowed
        ? { label: 'Failed, allowed', tone: 'skipped', icon: TriangleAlert }
        : { label: 'Failed', tone: 'failed', icon: CircleX }
    case 'timed_out':
      return { label: 'Timed out', tone: 'failed', icon: CircleX }
    case 'cancelled':
      return { label: 'Cancelled', tone: 'skipped', icon: Ban }
    case 'skipped':
      return { label: 'Skipped', tone: 'skipped', icon: CircleDashed }
    default:
      return { label: outcome, tone: 'skipped', icon: TriangleAlert }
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

/** A state's icon alone, coloured, with its label for screen readers. */
export function StatusIcon({
  look,
  size = 14,
  className,
}: {
  look: Look
  size?: number
  className?: string
}) {
  const Icon = look.icon
  return (
    <Icon
      role="img"
      aria-label={look.label}
      size={size}
      className={cn('shrink-0', iconTones[look.tone], look.spin && 'animate-spin', className)}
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
  const Icon = look.icon
  return (
    <span
      className={cn(
        'inline-flex h-6 items-center gap-1 rounded-full border border-transparent px-2 text-[12px] font-medium',
        tones[look.tone],
        className,
      )}
    >
      <Icon aria-hidden size={13} className={cn(look.spin && 'animate-spin')} />
      {look.label}
    </span>
  )
}
