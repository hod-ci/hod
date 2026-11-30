import { expect, test } from 'vitest'
import type { Schemas } from '~/api/client'
import { patchHistory, patchJobInPages, patchRunInPages } from './listHints'

const run = (id: string, number: number, version = 1): Schemas['Run'] => ({
  id,
  org: 'acme',
  project: 'app',
  number,
  repo_url: '',
  status: 'running',
  result: null,
  attempt: 1,
  trigger: 'push',
  sha: '',
  ref: 'refs/heads/main',
  created_at: '2026-11-30T10:00:00Z',
  version,
  jobs: [
    {
      id: `${id}-j`,
      name: 'test',
      status: 'running',
      needs: [],
      attempt: 1,
      run_attempt: 1,
      version: 1,
      reason: '',
      allowed: false,
    } as Schemas['Job'],
  ],
})

const data = {
  pages: [
    { runs: [run('b', 2)], next_cursor: 'x' },
    { runs: [run('a', 1)], next_cursor: null },
  ],
  pageParams: ['', 'x'],
}

const hint = (id: string, number: number, version: number): Schemas['RunHint'] => ({
  id,
  project: 'app',
  number,
  version,
  status: 'ended',
  result: 'failure',
  attempt: 1,
})

test('a run hint patches its run on any page, newer versions only', () => {
  const p = patchRunInPages(data, hint('a', 1, 2))
  expect(p.known).toBe(true)
  expect(p.data.pages[1]?.runs[0]?.result).toBe('failure')
  expect(p.data.pages[0]).toBe(data.pages[0])
  const stale = patchRunInPages(p.data, hint('a', 1, 2))
  expect(stale.data).toBe(p.data)
  const unknown = patchRunInPages(data, hint('c', 3, 1))
  expect(unknown).toEqual({ data, known: false })
})

test('a job hint updates the pills', () => {
  const p = patchJobInPages(data, {
    id: 'b-j',
    run: 'b',
    name: 'test',
    version: 2,
    status: 'ended',
    result: 'success',
    attempt: 1,
  })
  expect(p.known).toBe(true)
  expect(p.data.pages[0]?.runs[0]?.jobs?.[0]?.result).toBe('success')
})

test('a run hint updates a project history that holds the run', () => {
  const list: Schemas['ProjectList'] = {
    projects: [
      {
        name: 'app',
        repo_url: '',
        default_branch: 'main',
        public: false,
        history: [{ number: 1, status: 'running', result: null, attempt: 1 }],
      },
    ],
  }
  const p = patchHistory(list, hint('a', 1, 2))
  expect(p.known).toBe(true)
  expect(p.data.projects[0]?.history?.[0]?.result).toBe('failure')
  expect(patchHistory(list, hint('c', 2, 1)).known).toBe(false)
})
