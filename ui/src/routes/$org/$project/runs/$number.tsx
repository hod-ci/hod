// A run's page: its header and actions, its jobs, and below them the job
// the URL names (jobs/$job). Kept live by the org's event stream. With
// `?follow`, the job shown moves to the one worth looking at as the run
// goes on (run/pick.ts); opening a job by hand drops it.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, Outlet, useNavigate, useParams } from '@tanstack/react-router'
import { useEffect } from 'react'
import { runQuery } from '~/api/queries'
import { ErrorPanel } from '~/components/Panels'
import { JobsPanel } from '~/run/JobsPanel'
import { followJob } from '~/run/pick'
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
  validateSearch: (s: Record<string, unknown>): { follow?: true } =>
    s.follow === true || s.follow === 'true' ? { follow: true } : {},
  loader: ({ context, params }) =>
    context.queryClient.ensureQueryData(runQuery(params.org, params.project, params.number)),
  component: RunPage,
})

function RunPage() {
  const { org, project, number } = Route.useParams()
  const { job } = useParams({ strict: false })
  const run = useQuery(runQuery(org, project, number))
  const { follow } = Route.useSearch()
  const navigate = useNavigate()
  const data = run.data
  useEffect(() => {
    if (!follow || !data) return
    const ended = data.status === 'ended'
    const next = followJob(data.jobs ?? [])
    if (next && next.name !== job) {
      // Its last move ends following: an ended run has nothing to follow.
      void navigate({
        to: '/$org/$project/runs/$number/jobs/$job',
        params: { org, project, number, job: next.name },
        search: ended ? {} : { follow: true },
        replace: true,
      })
    } else if (ended && job) {
      void navigate({
        to: '/$org/$project/runs/$number/jobs/$job',
        params: { org, project, number, job },
        search: {},
        hash: (h) => h ?? '',
        replace: true,
      })
    }
  }, [follow, data, job, org, project, number, navigate])
  // A failed refetch keeps what's shown; only nothing to show is an error.
  if (run.error && !run.data) return <ErrorPanel error={run.error} />
  if (!run.data) return null
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4">
      <RunHeader org={org} run={run.data} />
      <JobsPanel
        org={org}
        run={run.data}
        follow={follow === true}
        {...(job ? { selected: job } : {})}
      />
      <Outlet />
    </div>
  )
}
