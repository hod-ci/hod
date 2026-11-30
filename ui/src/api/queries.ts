// What the screens read, as TanStack Query options: cached data shows at
// once and refreshes in the background; the event stream keeps it current
// (events/useOrgEvents.ts). Every key starts with ['orgs', org], which a
// reconnect refetches.
import { infiniteQueryOptions, queryOptions } from '@tanstack/react-query'
import { filtersToQuery, type RunFilters } from '~/lib/runFilters'
import { api, call } from './client'

export const serverQuery = queryOptions({
  queryKey: ['server'],
  queryFn: () => call(api.GET('/api/v1/server')),
  staleTime: 5 * 60_000,
})

/** The providers people sign in with. Needs no session. */
export const providersQuery = queryOptions({
  queryKey: ['sign-in-providers'],
  queryFn: () => call(api.GET('/api/v1/sessions/providers')),
  staleTime: 5 * 60_000,
})

/** Who is signed in, and their orgs. */
export const currentSessionQuery = queryOptions({
  queryKey: ['session'],
  queryFn: () => call(api.GET('/api/v1/sessions/current')),
})

/** How many runs of a default branch the history bars show. */
export const HISTORY = 24

/** The org's projects, each with its default branch's last runs. */
export const projectsQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'projects'],
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/projects', {
          params: { path: { org }, query: { history: HISTORY } },
        }),
      ),
  })

/** The org's runners, for org members; others get none. */
export const runnersQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'runners'],
    queryFn: () => call(api.GET('/api/v1/orgs/{org}/runners', { params: { path: { org } } })),
    retry: false,
  })

/** The key every filtered run list starts with, for live updates. */
export const runListKey = (org: string) => ['orgs', org, 'run-list'] as const

/** Runs that match `filters`, newest first, a page at a time. */
export const runListQuery = (org: string, filters: RunFilters) =>
  infiniteQueryOptions({
    queryKey: [...runListKey(org), filters] as const,
    queryFn: ({ pageParam }) =>
      call(
        api.GET('/api/v1/orgs/{org}/runs', {
          params: {
            path: { org },
            query: {
              ...filtersToQuery(filters),
              limit: 50,
              ...(pageParam ? { cursor: pageParam } : {}),
            },
          },
        }),
      ),
    initialPageParam: '',
    getNextPageParam: (last) => last.next_cursor ?? undefined,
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

/** The key every query about one run starts with. */
export const runKey = (org: string, project: string, number: number) =>
  ['orgs', org, 'projects', project, 'runs', number] as const

/** A run with its jobs. */
export const runQuery = (org: string, project: string, number: number) =>
  queryOptions({
    queryKey: [...runKey(org, project, number), 'run'] as const,
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/projects/{project}/runs/{number}', {
          params: { path: { org, project, number } },
        }),
      ),
  })

/** A job of a run, with its attempts, steps and services. */
export const jobQuery = (org: string, project: string, number: number, job: string) =>
  queryOptions({
    queryKey: [...runKey(org, project, number), 'jobs', job] as const,
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/projects/{project}/runs/{number}/jobs/{job}', {
          params: { path: { org, project, number, job } },
        }),
      ),
  })
