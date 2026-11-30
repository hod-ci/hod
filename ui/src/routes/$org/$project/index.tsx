// A project's page: for now its latest runs from the org's list. Its own
// run list, with filters, comes with UI phase 5; the run page with 4.
import { useQuery } from '@tanstack/react-query'
import { createFileRoute } from '@tanstack/react-router'
import { recentRunsQuery } from '~/api/queries'
import { EmptyState, ErrorPanel } from '~/components/Panels'
import { RunList } from '~/components/RunList'

export const Route = createFileRoute('/$org/$project/')({
  loader: ({ context, params }) => context.queryClient.ensureQueryData(recentRunsQuery(params.org)),
  component: Project,
})

function Project() {
  const { org, project } = Route.useParams()
  const runs = useQuery(recentRunsQuery(org))
  if (runs.error) return <ErrorPanel error={runs.error} />
  const mine = (runs.data?.runs ?? []).filter((r) => r.project === project)
  return (
    <section aria-labelledby="runs">
      <h1 id="runs" className="mb-3 font-semibold text-[15px]">
        {project}
      </h1>
      {mine.length === 0 ? (
        <EmptyState title="No recent runs" />
      ) : (
        <RunList org={org} runs={mine} />
      )}
    </section>
  )
}
