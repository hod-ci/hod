import { expect, test } from 'vitest'
import type { Schemas } from '~/api/client'
import { pickJob } from './pick'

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
