// The org's Runs tab: its runs across its projects, with the same filters
// as a project's and a project chip (design/ui.md, section 5).
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { projectsQuery, recentRunsQuery, runListQuery, runnersQuery } from '~/api/queries'
import { OrgHeader } from '~/components/OrgHeader'
import { RunsBrowser } from '~/components/RunsBrowser'
import { clean, parseFilters, type RunFilters } from '~/lib/runFilters'

export const Route = createFileRoute('/$org/runs')({
  validateSearch: (s: Record<string, unknown>): RunFilters => parseFilters(s),
  loaderDeps: ({ search }) => search,
  // The org header's data too, so it arrives with the list, not after it.
  loader: ({ context, params, deps }) =>
    Promise.all([
      context.queryClient.prefetchInfiniteQuery(runListQuery(params.org, deps)),
      context.queryClient.prefetchQuery(projectsQuery(params.org)),
      context.queryClient.prefetchQuery(recentRunsQuery(params.org)),
      context.queryClient.prefetchQuery(runnersQuery(params.org)),
    ]),
  component: OrgRuns,
})

function OrgRuns() {
  const { org } = Route.useParams()
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: Route.fullPath })
  const projects = useQuery(projectsQuery(org))
  return (
    <div className="space-y-5">
      <OrgHeader org={org} />
      <RunsBrowser
        org={org}
        filters={filters}
        onFilters={(f) => void navigate({ search: clean(f), replace: true })}
        projects={projects.data?.projects.map((p) => p.name) ?? []}
      />
    </div>
  )
}
