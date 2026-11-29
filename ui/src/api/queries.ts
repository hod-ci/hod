// What the screens read, as TanStack Query options: cached data shows at
// once and refreshes in the background; the event stream keeps it current
// (events/useOrgEvents.ts).
import { queryOptions } from '@tanstack/react-query'
import { api, call } from './client'

export const serverQuery = queryOptions({
  queryKey: ['server'],
  queryFn: () => call(api.GET('/api/v1/server')),
  staleTime: 5 * 60_000,
})

export const projectsQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'projects'],
    queryFn: () => call(api.GET('/api/v1/orgs/{org}/projects', { params: { path: { org } } })),
  })

/** The org's latest runs, newest first. */
export const recentRunsQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'runs'],
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/runs', { params: { path: { org }, query: { limit: 100 } } }),
      ),
  })
