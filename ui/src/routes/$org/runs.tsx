// The org's runs across its projects, with the same filters as a
// project's and a project chip (design/ui.md, section 5).
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { projectsQuery, runListQuery } from '~/api/queries'
import { RunsBrowser } from '~/components/RunsBrowser'
import { clean, parseFilters, type RunFilters } from '~/lib/runFilters'

export const Route = createFileRoute('/$org/runs')({
  validateSearch: (s: Record<string, unknown>): RunFilters => parseFilters(s),
  loaderDeps: ({ search }) => search,
  loader: ({ context, params, deps }) =>
    context.queryClient.prefetchInfiniteQuery(runListQuery(params.org, deps)),
  component: OrgRuns,
})

function OrgRuns() {
  const { org } = Route.useParams()
  const filters = Route.useSearch()
  const navigate = useNavigate({ from: Route.fullPath })
  const projects = useQuery(projectsQuery(org))
  return (
    <div className="space-y-5">
      <h1 className="font-semibold text-[22px] tracking-tight">Runs</h1>
      <RunsBrowser
        org={org}
        filters={filters}
        onFilters={(f) => void navigate({ search: clean(f), replace: true })}
        projects={projects.data?.projects.map((p) => p.name) ?? []}
      />
    </div>
  )
}
