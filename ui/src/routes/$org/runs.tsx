// The org's Runs tab: its runs across its projects, with the same filters
// as a project's and a project chip (design/ui.md, section 5).
import { useQuery } from '@tanstack/react-query'
import { createFileRoute, useNavigate } from '@tanstack/react-router'
import {
  currentSessionQuery,
  projectsQuery,
  recentRunsQuery,
  runListQuery,
  runnersQuery,
} from '~/api/queries'
import { OrgHeader } from '~/components/OrgHeader'
import { RunsBrowser } from '~/components/RunsBrowser'
import { hasOrgRole, sessionOrgRole } from '~/lib/access'
import { clean, parseFilters, type RunFilters } from '~/lib/runFilters'

export const Route = createFileRoute('/$org/runs')({
  validateSearch: (s: Record<string, unknown>): RunFilters => parseFilters(s),
  loaderDeps: ({ search }) => search,
  // The org header's data too, so it arrives with the list, not after it.
  // Only when it isn't cached: the loader reruns on every filter change,
  // and the header stays live by itself. Its errors show in the header's
  // own queries (runners answer 403 to non-members).
  loader: ({ context: { queryClient: qc }, params: { org }, deps }) =>
    Promise.all([
      qc.prefetchInfiniteQuery(runListQuery(org, deps)),
      qc.ensureQueryData(projectsQuery(org)).catch(() => undefined),
      qc.ensureQueryData(recentRunsQuery(org)).catch(() => undefined),
      // Members only: others would get a 403 at every filter change.
      hasOrgRole(sessionOrgRole(qc.getQueryData(currentSessionQuery.queryKey), org), 'viewer')
        ? qc.ensureQueryData(runnersQuery(org)).catch(() => undefined)
        : undefined,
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
