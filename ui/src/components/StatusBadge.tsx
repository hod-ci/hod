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

interface Look {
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
