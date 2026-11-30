import { expect, test } from 'vitest'
import type { Schemas } from '~/api/client'
import { applyJobHint, applyRunHintToRun } from './runHints'

const job = (over: Partial<Schemas['Job']> = {}): Schemas['Job'] =>
  ({
    id: 'j1',
    name: 'build',
    status: 'queued',
    attempt: 0,
    version: 2,
    needs: [],
    ...over,
  }) as Schemas['Job']

const run = (over: Partial<Schemas['Run']> = {}): Schemas['Run'] =>
  ({
    id: 'r1',
    number: 1,
    attempt: 1,
    status: 'running',
    version: 5,
    jobs: [job()],
    ...over,
  }) as Schemas['Run']

const jobHint = (over: Partial<Schemas['JobHint']> = {}): Schemas['JobHint'] => ({
  id: 'j1',
  run: 'r1',
  name: 'build',
  status: 'running',
  attempt: 1,
  version: 3,
  started_at: '2026-11-30T10:00:00Z',
  ...over,
})

test('a newer job hint patches its job; an older one or another run’s changes nothing', () => {
  const r = applyJobHint(run(), jobHint())
  expect(r.kind).toBe('set')
  if (r.kind === 'set') expect(r.run.jobs?.[0]).toMatchObject({ status: 'running', version: 3 })
  expect(applyJobHint(run(), jobHint({ version: 2 })).kind).toBe('same')
  expect(applyJobHint(run(), jobHint({ run: 'r2' })).kind).toBe('same')
  expect(applyJobHint(run(), jobHint({ id: 'new' })).kind).toBe('refetch')
})

test('a run hint patches the run, and a new attempt asks for a refetch', () => {
  const hint = {
    id: 'r1',
    number: 1,
    project: 'app',
    status: 'ended',
    result: 'failure',
    attempt: 1,
    version: 6,
  } as const
  const r = applyRunHintToRun(run(), hint)
  expect(r.kind === 'set' && r.run.result).toBe('failure')
  expect(applyRunHintToRun(run(), { ...hint, version: 5 }).kind).toBe('same')
  expect(applyRunHintToRun(run(), { ...hint, attempt: 2 }).kind).toBe('refetch')
})
