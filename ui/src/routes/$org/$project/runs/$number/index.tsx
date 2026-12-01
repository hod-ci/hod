// A run's URL without a job: open the job worth looking at (run/pick.ts),
// following the run while it's live (design/ui.md, section 3).
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, redirect } from '@tanstack/react-router'
import { runQuery } from '~/api/queries'
import { EmptyState } from '~/components/Panels'
import { pickJob } from '~/run/pick'

export const Route = createFileRoute('/$org/$project/runs/$number/')({
  loader: async ({ context, params }) => {
    const run = await context.queryClient.ensureQueryData(
      runQuery(params.org, params.project, params.number),
    )
    const job = pickJob(run.jobs ?? [])
    if (job) {
      throw redirect({
        to: '/$org/$project/runs/$number/jobs/$job',
        params: { ...params, job: job.name },
        search: run.status === 'ended' ? {} : { follow: true },
        hash: (h) => h ?? '',
        replace: true,
      })
    }
  },
  component: NoJobs,
})

function NoJobs() {
  const { org, project, number } = Route.useParams()
  const run = useQuery(runQuery(org, project, number))
  return (
    <EmptyState title="This run has no jobs">
      {run.data?.reason || 'Nothing in its pipeline ran for this event.'}
    </EmptyState>
  )
}
