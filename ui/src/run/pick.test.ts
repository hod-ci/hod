import { expect, test } from 'vitest'
import type { Schemas } from '~/api/client'
import { followJob, pickJob } from './pick'

const j = (name: string, status: string, result?: string, allowed = false) =>
  ({ name, status, result: result ?? null, allowed }) as unknown as Schemas['Job']

test('a run opens on its first failure, else a running job, else the first', () => {
  const pass = j('a', 'ended', 'success')
  const allowed = j('b', 'ended', 'failure', true)
  const run = j('c', 'running')
  const fail = j('d', 'ended', 'timed_out')
  expect(pickJob([pass, allowed, run, fail])?.name).toBe('d')
  expect(pickJob([pass, allowed, run])?.name).toBe('c')
  expect(pickJob([pass, allowed])?.name).toBe('a')
  expect(pickJob([])).toBeUndefined()
})

test('follow mode moves to a failure, else a running job, else nowhere', () => {
  const queued = j('a', 'queued')
  const pass = j('b', 'ended', 'success')
  const run = j('c', 'assigned')
  const fail = j('d', 'ended', 'error')
  expect(followJob([queued, pass, run, fail])?.name).toBe('d')
  expect(followJob([queued, pass, run])?.name).toBe('c')
  expect(followJob([queued, pass])).toBeUndefined()
})
