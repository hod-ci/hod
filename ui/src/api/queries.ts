// What the screens read, as TanStack Query options: cached data shows at
// once and refreshes in the background; the event stream keeps it current
// (events/useOrgEvents.ts). Every key starts with ['orgs', org], which a
// reconnect refetches.
import { queryOptions } from '@tanstack/react-query'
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
