import { expect, it } from 'vitest'
import type { Schemas } from '~/api/client'
import { applyRunHint } from './useOrgEvents'

const run = (id: string, created: string, version: number): Schemas['Run'] => ({
  id,
  org: 'acme',
  project: 'app',
  number: 1,
  repo_url: 'https://example.com/app',
  sha: 'abc',
  ref: 'refs/heads/main',
  trigger: 'push',
  created_at: created,
  status: 'queued',
  attempt: 1,
  version,
})

const hint = (id: string, version: number, status: Schemas['RunStatus']): Schemas['RunHint'] => ({
  id,
  project: 'app',
  number: 2,
  version,
  status,
  attempt: 1,
  started_at: '2026-11-29T10:00:00Z',
})

it('updates a run in place, and only forward', () => {
  const page = { runs: [run('a', '2026-11-29T09:00:00Z', 3)] }
  const next = applyRunHint(page, hint('a', 4, 'running'), 'acme')
  expect(next.runs[0]?.status).toBe('running')
  expect(next.runs[0]?.sha).toBe('abc')
  expect(applyRunHint(next, hint('a', 4, 'ended'), 'acme')).toBe(next)
})

it('adds a run it has not seen, newest first', () => {
  const page = { runs: [run('a', '2026-11-29T09:00:00Z', 3)] }
  const next = applyRunHint(page, hint('b', 1, 'queued'), 'acme')
  expect(next.runs.map((r) => r.id)).toEqual(['b', 'a'])
})
