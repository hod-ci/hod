// One job of a run: its steps beside its log. `?attempt=` picks an
// attempt; the latest by default.
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { useState } from 'react'
import { jobQuery } from '~/api/queries'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import { type LogFocus, LogView } from '~/log/LogView'
import { type LogTarget, StepsPanel } from '~/run/StepsPanel'

export const Route = createFileRoute('/$org/$project/runs/$number/jobs/$job')({
  validateSearch: (s: Record<string, unknown>): { attempt?: number } => {
    const a = Number(s.attempt)
    return Number.isSafeInteger(a) && a > 0 ? { attempt: a } : {}
  },
  loader: ({ context, params }) =>
    context.queryClient.ensureQueryData(
      jobQuery(params.org, params.project, params.number, params.job),
    ),
  component: JobPage,
})

function JobPage() {
  const { org, project, number, job: name } = Route.useParams()
  const { attempt: wanted } = Route.useSearch()
  const job = useQuery(jobQuery(org, project, number, name))
  const qc = useQueryClient()
  const [target, setTarget] = useState<LogTarget>({ kind: 'job' })
  const [focus, setFocus] = useState<LogFocus | null>(null)
  // The page stays mounted from job to job and attempt to attempt: a step
  // or service picked in one isn't the next one's.
  const shown = `${name}\n${wanted ?? ''}`
  const [shownFor, setShownFor] = useState(shown)
  if (shownFor !== shown) {
    setShownFor(shown)
    setTarget({ kind: 'job' })
    setFocus(null)
  }
  if (job.error && !job.data) return <ErrorPanel error={job.error} />
  if (!job.data) return null
  const attempts = job.data.attempts ?? []
  const attempt = attempts.find((a) => a.attempt === wanted) ?? attempts.at(-1)
  const j = job.data
  const base = `/api/v1/orgs/${enc(org)}/projects/${enc(project)}/runs/${number}/jobs/${enc(name)}`
  const service = target.kind === 'service' ? target.name : null
  const src = {
    base: service ? `${base}/services/${enc(service)}` : base,
    attempt: attempt?.attempt,
  }
  const failed =
    !service &&
    attempt?.attempt === attempts.at(-1)?.attempt &&
    j.status === 'ended' &&
    !j.allowed &&
    (j.result === 'failure' || j.result === 'error' || j.result === 'timed_out')
  const failedStep =
    attempt?.steps.find((s) => s.outcome === 'failure' || s.outcome === 'timed_out')?.index ?? null
  const step =
    target.kind === 'job' && target.step !== undefined ? attempt?.steps[target.step] : undefined
  const onTarget = (t: LogTarget) => {
    setTarget(t)
    if (t.kind === 'job') setFocus((f) => ({ step: t.step ?? null, nonce: (f?.nonce ?? 0) + 1 }))
  }
  return (
    <div className="grid min-h-0 flex-1 grid-cols-1 gap-4 lg:grid-cols-[300px_minmax(0,1fr)]">
      <StepsPanel
        org={org}
        project={project}
        number={number}
        job={job.data}
        attempt={attempt}
        target={target}
        onTarget={onTarget}
      />
      {attempt ? (
        <LogView
          src={src}
          title={service ? `service ${service}` : (step?.name ?? j.name)}
          failed={failed}
          failedStep={failedStep}
          t0={Date.parse(attempt.started_at ?? attempt.assigned_at) || 0}
          focus={service ? null : focus}
          raw={`${src.base}/log?attempt=${attempt.attempt}`}
          onEnd={() =>
            void qc.invalidateQueries({ queryKey: jobQuery(org, project, number, name).queryKey })
          }
        />
      ) : (
        <EmptyState title="Not started yet">{j.reason || 'The job hasn’t run.'}</EmptyState>
      )}
    </div>
  )
}

const enc = encodeURIComponent
