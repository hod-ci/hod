// One job of a run: its steps beside its log. `?attempt=` picks an
// attempt; the latest by default.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { useState } from 'react'
import { jobQuery } from '~/api/queries'
import { ErrorPanel } from '~/components/Panels'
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
  const [target, setTarget] = useState<LogTarget>({ kind: 'job' })
  if (job.error) return <ErrorPanel error={job.error} />
  if (!job.data) return null
  const attempts = job.data.attempts ?? []
  const attempt = attempts.find((a) => a.attempt === wanted) ?? attempts.at(-1)
  return (
    <div className="grid min-h-[480px] flex-1 grid-cols-1 gap-4 lg:grid-cols-[300px_minmax(0,1fr)]">
      <StepsPanel
        org={org}
        project={project}
        number={number}
        job={job.data}
        attempt={attempt}
        target={target}
        onTarget={setTarget}
      />
      <section
        aria-label="Log"
        className="grid min-h-0 place-items-center rounded-xl border border-subtle bg-surface text-secondary"
      >
        {attempt ? 'The log viewer comes next.' : 'No attempt yet: the job hasn’t started.'}
      </section>
    </div>
  )
}
