import { expect, test } from 'vitest'
import type { Schemas } from '~/api/client'
import { queuedSince } from './RunList'

type Job = Schemas['Job']
const run = (jobs: Partial<Job>[]) =>
  ({ created_at: '2026-12-01T10:00:00Z', jobs }) as unknown as Schemas['Run']

test('a rerun counts its queue time from when its jobs were re-queued', () => {
  expect(
    queuedSince(
      run([
        { status: 'ended', queued_at: '2026-12-01T10:00:00Z' },
        { status: 'queued', queued_at: '2026-12-01T10:02:00.5Z' },
        { status: 'waiting', queued_at: null },
      ]),
    ),
  ).toBe('2026-12-01T10:02:00.5Z')
})

test('a new run counts from when it was created', () => {
  expect(queuedSince(run([{ status: 'queued', queued_at: '2026-12-01T10:00:00Z' }]))).toBe(
    '2026-12-01T10:00:00Z',
  )
  expect(queuedSince(run([]))).toBe('2026-12-01T10:00:00Z')
})
