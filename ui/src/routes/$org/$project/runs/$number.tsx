// A run's page: its header and actions, its jobs, and below them the job
// the URL names (jobs/$job). Kept live by the org's event stream.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, Outlet, useParams } from '@tanstack/react-router'
import { runQuery } from '~/api/queries'
import { ErrorPanel } from '~/components/Panels'
import { JobsPanel } from '~/run/JobsPanel'
import { RunHeader } from '~/run/RunHeader'

export const Route = createFileRoute('/$org/$project/runs/$number')({
  params: {
    // Not a run number: no match, so the page says it doesn't exist.
    parse: (p) => {
      const number = Number(p.number)
      return /^[1-9]\d*$/.test(p.number) && Number.isSafeInteger(number) ? { ...p, number } : false
    },
    stringify: (p) => ({ ...p, number: String(p.number) }),
  },
  loader: ({ context, params }) =>
    context.queryClient.ensureQueryData(runQuery(params.org, params.project, params.number)),
  component: RunPage,
})

function RunPage() {
  const { org, project, number } = Route.useParams()
  const { job } = useParams({ strict: false })
  const run = useQuery(runQuery(org, project, number))
  // A failed refetch keeps what's shown; only nothing to show is an error.
  if (run.error && !run.data) return <ErrorPanel error={run.error} />
  if (!run.data) return null
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4">
      <RunHeader org={org} run={run.data} />
      <JobsPanel org={org} run={run.data} {...(job ? { selected: job } : {})} />
      <Outlet />
    </div>
  )
}
