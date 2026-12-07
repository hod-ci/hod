// The selected job's side panel (the mockups' left column): its name, the
// attempt shown and the others, its steps with how each ended and how
// long it took, and its services. A step or service picks what the log
// shows.
import { Link } from '@tanstack/react-router'
import type { Schemas } from '~/api/client'
import { jobLook, StatusIcon, stepLook } from '~/components/StatusBadge'
import { cn } from '~/lib/cn'
import { duration } from '~/lib/duration'
import { stepTag } from './jobs'

type Job = Schemas['Job']
type Attempt = Schemas['JobAttempt']

/** What the log shows: the job's own log, at a step, or a service's. */
export type LogTarget = { kind: 'job'; step?: number } | { kind: 'service'; name: string }

export function StepsPanel({
  org,
  project,
  number,
  job,
  attempt,
  target,
  onTarget,
}: {
  org: string
  project: string
  number: number
  job: Job
  attempt: Attempt | undefined
  target: LogTarget
  onTarget: (t: LogTarget) => void
}) {
  const attempts = job.attempts ?? []
  return (
    <aside
      aria-label={`Job ${job.name}`}
      className="flex min-h-0 flex-col overflow-hidden rounded-xl border border-subtle bg-surface"
    >
      <div className="space-y-1 border-subtle border-b px-4 py-3">
        <h2 className="flex items-center gap-2 font-semibold">
          <StatusIcon look={jobLook(job.status, job.result, job.allowed)} />
          <span className="min-w-0 truncate">{job.name}</span>
        </h2>
        <p className="truncate font-mono text-[11px] text-faint">
          {attempt?.runner_id ? `runner ${attempt.runner_id.slice(0, 8)}` : 'not assigned yet'}
          {job.reason && job.status !== 'ended' ? ` · ${job.reason}` : ''}
        </p>
        {attempts.length > 1 && (
          <nav aria-label="Attempts" className="flex flex-wrap gap-1 pt-1">
            {attempts.map((a) => (
              <Link
                key={a.attempt}
                to="/$org/$project/runs/$number/jobs/$job"
                params={{ org, project, number, job: job.name }}
                search={{ attempt: a.attempt }}
                aria-current={a.attempt === attempt?.attempt ? 'page' : undefined}
                className={cn(
                  'rounded-md px-2 py-0.5 font-mono text-[11px] text-secondary hover:bg-hover',
                  a.attempt === attempt?.attempt && 'bg-raised text-primary',
                )}
              >
                try {a.attempt}
              </Link>
            ))}
          </nav>
        )}
        {attempt?.reason && job.status === 'ended' && job.result !== 'success' && (
          <p className="text-[12px] text-secondary">{attempt.reason}</p>
        )}
      </div>
      <ol aria-label="Steps" className="min-h-0 flex-1 overflow-y-auto p-2">
        <li>
          <Row
            on={target.kind === 'job' && target.step === undefined}
            onClick={() => onTarget({ kind: 'job' })}
            label="Setup"
            faint
          />
        </li>
        {(attempt?.steps ?? []).map((s) => {
          const look = stepLook(s.outcome, s.allowed)
          return (
            <li key={s.index}>
              <Row
                on={target.kind === 'job' && target.step === s.index}
                onClick={() => onTarget({ kind: 'job', step: s.index })}
                icon={<StatusIcon look={look} size={13} />}
                label={s.name}
                tag={stepTag(s, attempt?.reason_code)}
                right={s.duration_ms != null ? duration(s.duration_ms) : look.label}
                title={s.reason || undefined}
              />
            </li>
          )
        })}
        {(attempt?.services ?? []).length > 0 && (
          <li className="px-2 pt-3 pb-1 text-[11px] text-faint uppercase tracking-wide">
            Services
          </li>
        )}
        {(attempt?.services ?? []).map((s) => (
          <li key={s.name}>
            <Row
              on={target.kind === 'service' && target.name === s.name}
              onClick={() => onTarget({ kind: 'service', name: s.name })}
              label={s.name}
              right={String(s.status)}
            />
          </li>
        ))}
      </ol>
    </aside>
  )
}

function Row({
  on,
  onClick,
  icon,
  label,
  tag,
  right,
  title,
  faint,
}: {
  on: boolean
  onClick: () => void
  icon?: React.ReactNode
  label: string
  tag?: string | undefined
  right?: string
  title?: string | undefined
  faint?: boolean
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-current={on ? 'step' : undefined}
      title={title}
      className={cn(
        'flex h-8 w-full items-center gap-2 rounded-md px-2 text-left text-[13px] hover:bg-hover',
        on && 'bg-raised',
        faint && 'text-secondary',
      )}
    >
      {icon ?? <span aria-hidden className="w-[13px]" />}
      <span className="min-w-0 truncate">{label}</span>
      {tag && (
        <span className="rounded bg-raised px-1 font-mono text-[10px] text-secondary">{tag}</span>
      )}
      {right && <span className="ml-auto shrink-0 font-mono text-[11px] text-faint">{right}</span>}
    </button>
  )
}
