// What the screens read, as TanStack Query options: cached data shows at
// once and refreshes in the background; the event stream keeps it current
// (events/useOrgEvents.ts). Every key starts with ['orgs', org], which a
// reconnect refetches.
import { infiniteQueryOptions, queryOptions } from '@tanstack/react-query'
import { filtersToQuery, type RunFilters } from '~/lib/runFilters'
import { api, call } from './client'

/**
 * Queries whose 401 means "signed out", not "sign in now": they answer
 * pages that work signed out (a public project), so main.tsx doesn't send
 * the browser to /login for them.
 */
export const signedOutOk = { signedOutOk: true } as const

export const serverQuery = queryOptions({
  queryKey: ['server'],
  queryFn: () => call(api.GET('/api/v1/server')),
  staleTime: 5 * 60_000,
  meta: signedOutOk,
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
  meta: signedOutOk,
  retry: false,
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
    // Signed out on a public project, there are no runners to see.
    meta: signedOutOk,
  })

/** The key the forges' queries start with: "Add repository"'s data. */
export const forgesKey = (org: string) => ['orgs', org, 'forges'] as const

/** The forges the server has, and how a repository on each is connected. Owners only. */
export const forgesQuery = (org: string) =>
  queryOptions({
    queryKey: forgesKey(org),
    queryFn: () => call(api.GET('/api/v1/orgs/{org}/forges', { params: { path: { org } } })),
    staleTime: 5 * 60_000,
    retry: false,
  })

/**
 * The repositories the GitHub App can see. The server keeps the list for a
 * minute; `refresh` asks GitHub again, as after coming back from it.
 */
export const githubRepositoriesQuery = (org: string, refresh = false) =>
  queryOptions({
    queryKey: [...forgesKey(org), 'github', 'repositories'] as const,
    queryFn: () => listGitHubRepositories(org, refresh),
    staleTime: 60_000,
    retry: false,
  })

/** One fetch of the GitHub App's repositories; `refresh` asks GitHub again. */
export const listGitHubRepositories = (org: string, refresh: boolean) =>
  call(
    api.GET('/api/v1/orgs/{org}/forges/github/repositories', {
      params: { path: { org }, query: refresh ? { refresh: true } : {} },
    }),
  )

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

/** The org's settings, and the caller's role in it. */
export const orgQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'settings'],
    queryFn: () => call(api.GET('/api/v1/orgs/{org}', { params: { path: { org } } })),
  })

/** The org's members (owners only). */
export const membersQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'members'],
    queryFn: () => call(api.GET('/api/v1/orgs/{org}/members', { params: { path: { org } } })),
  })

/** The org's invite links (owners only). */
export const invitesQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'invites'],
    queryFn: () => call(api.GET('/api/v1/orgs/{org}/invites', { params: { path: { org } } })),
  })

/** Everyone's personal tokens in the org (owners only). */
export const orgTokensQuery = (org: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'tokens'],
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/tokens', { params: { path: { org }, query: { all: true } } }),
      ),
  })

/** A project's own members (manage role). */
export const projectMembersQuery = (org: string, project: string) =>
  queryOptions({
    queryKey: ['orgs', org, 'projects', project, 'members'],
    queryFn: () =>
      call(
        api.GET('/api/v1/orgs/{org}/projects/{project}/members', {
          params: { path: { org, project } },
        }),
      ),
  })

/** Your personal tokens in every org. */
export const myTokensQuery = queryOptions({
  queryKey: ['my-tokens'],
  queryFn: () => call(api.GET('/api/v1/tokens')),
})

/** Every user on the server (server admins only). */
export const usersQuery = queryOptions({
  queryKey: ['users'],
  queryFn: () => call(api.GET('/api/v1/users')),
})
