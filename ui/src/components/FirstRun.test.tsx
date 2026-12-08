// The checklist of a project with no runs (design/connect-repository.md,
// section 8): the runner warning, shown only to people who may list
// runners, and the run list taking its place when the first run comes.
import { QueryClient, QueryClientProvider, queryOptions } from '@tanstack/react-query'
import { act, cleanup, render, screen } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { ApiError, type Schemas } from '~/api/client'
import { FirstRun } from './FirstRun'
import { RunsBrowser } from './RunsBrowser'

// What the server answers, set by each test.
const answers = vi.hoisted(() => ({
  role: 'member' as string | undefined,
  runners: [] as unknown[] | Error,
  runs: [] as unknown[],
  runnersAsked: 0,
}))

vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => () => Promise.resolve(),
  Link: ({ children }: { children: ReactNode }) => <a href="/">{children}</a>,
}))

vi.mock('~/api/queries', async (original) => {
  const real = await original<typeof import('~/api/queries')>()
  const { infiniteQueryOptions } = await import('@tanstack/react-query')
  return {
    ...real,
    currentSessionQuery: queryOptions({
      queryKey: ['session'],
      queryFn: () => ({
        server_admin: false,
        orgs: answers.role ? [{ org: 'acme', role: answers.role }] : [],
      }),
    }),
    projectsQuery: (org: string) =>
      queryOptions({
        queryKey: ['orgs', org, 'projects'],
        queryFn: () => ({ projects: [] }),
      }),
    runnersQuery: (org: string) =>
      queryOptions({
        queryKey: ['orgs', org, 'runners'],
        queryFn: () => {
          answers.runnersAsked++
          if (answers.runners instanceof Error) throw answers.runners
          return { runners: answers.runners }
        },
        retry: false,
      }),
    runListQuery: (org: string, filters: object) =>
      infiniteQueryOptions({
        queryKey: ['orgs', org, 'run-list', filters],
        queryFn: () => ({ runs: answers.runs }),
        initialPageParam: '',
        getNextPageParam: () => undefined,
      }),
  }
})

const runner = (trust: string, status: string) => ({
  id: `${trust}-${status}`,
  name: 'r',
  pool: 'default',
  labels: [],
  capabilities: [],
  slots: 1,
  ephemeral: false,
  created_at: '2026-12-09T10:00:00Z',
  last_seen_at: '2026-12-09T10:00:00Z',
  status,
  trust,
  version: '0.0.0',
})

const warning = 'Pull requests will wait: no online runner takes unprotected jobs.'

let qc: QueryClient
beforeEach(() => {
  qc = new QueryClient()
  answers.role = 'member'
  answers.runners = []
  answers.runs = []
  answers.runnersAsked = 0
})
afterEach(cleanup)

const show = (node: ReactNode) =>
  render(<QueryClientProvider client={qc}>{node}</QueryClientProvider>)
const firstRun = () => show(<FirstRun org="acme" project="website" defaultBranch="main" />)

it('shows the starter, the secret command and the wait for the first run', async () => {
  answers.runners = [runner('unprotected', 'online')]
  firstRun()
  expect(await screen.findByText('Waiting for the first run…')).toBeTruthy()
  expect(screen.getByText(/jobs:\s+check:/)).toBeTruthy()
  expect(screen.getByText('hod secret set DEPLOY_TOKEN --project website')).toBeTruthy()
  await vi.waitFor(() => expect(answers.runnersAsked).toBe(1))
  expect(screen.queryByText(warning)).toBeNull()
})

it('warns when no online runner takes unprotected jobs', async () => {
  answers.runners = [runner('protected', 'online'), runner('unprotected', 'offline')]
  firstRun()
  expect(await screen.findByText(warning)).toBeTruthy()
})

it("says nothing about runners to someone who can't list them", async () => {
  answers.runners = new ApiError(403, { title: 'Forbidden', status: 403 } as Schemas['Problem'])
  firstRun()
  await vi.waitFor(() => expect(answers.runnersAsked).toBe(1))
  await act(() => Promise.resolve())
  expect(screen.queryByText(warning)).toBeNull()
  expect(screen.queryByRole('alert')).toBeNull()
  expect(screen.getByText('Waiting for the first run…')).toBeTruthy()

  // Without a role in the org, they aren't asked for at all.
  cleanup()
  qc = new QueryClient()
  answers.role = undefined
  answers.runnersAsked = 0
  firstRun()
  await screen.findByText('Waiting for the first run…')
  await act(() => Promise.resolve())
  expect(answers.runnersAsked).toBe(0)
  expect(screen.queryByText(warning)).toBeNull()
})

it('turns into the run list when the first run comes', async () => {
  show(
    <RunsBrowser
      org="acme"
      project="website"
      filters={{}}
      onFilters={() => {}}
      empty={<FirstRun org="acme" project="website" defaultBranch="main" />}
    />,
  )
  expect(await screen.findByText('Waiting for the first run…')).toBeTruthy()

  // The org's event stream refetches the list when the run starts.
  answers.runs = [
    {
      id: 'r1',
      org: 'acme',
      project: 'website',
      number: 1,
      repo_url: 'https://github.com/acme/website',
      sha: '3f9c2a1b',
      ref: 'refs/heads/main',
      trigger: 'push',
      created_at: '2026-12-09T10:00:00Z',
      status: 'queued',
      attempt: 1,
      version: 1,
    },
  ]
  await act(() => qc.invalidateQueries({ queryKey: ['orgs', 'acme', 'run-list'] }))
  await vi.waitFor(() => expect(screen.queryByText('Waiting for the first run…')).toBeNull())
  expect(screen.getByText('#1')).toBeTruthy()
})
