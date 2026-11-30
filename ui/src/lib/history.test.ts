import { expect, test } from 'vitest'
import { type HistoryRun, historyStats, projectState } from './history'

const run = (
  number: number,
  status: HistoryRun['status'],
  result: HistoryRun['result'] = null,
  minutes = 1,
): HistoryRun => ({
  number,
  status,
  result,
  attempt: 1,
  started_at: '2026-11-30T10:00:00Z',
  finished_at:
    status === 'ended'
      ? new Date(Date.parse('2026-11-30T10:00:00Z') + minutes * 60_000).toISOString()
      : null,
})

test('stats skip cancelled and unfinished runs', () => {
  const runs = [
    run(6, 'running'),
    run(5, 'ended', 'failure', 4),
    run(4, 'ended', 'cancelled'),
    run(3, 'ended', 'failure', 2),
    run(2, 'ended', 'success', 3),
    run(1, 'ended', 'success', 5),
  ]
  expect(historyStats(runs)).toEqual({ passing: 50, failingFor: 2, median: 3.5 * 60_000 })
  expect(historyStats([])).toEqual({ passing: null, failingFor: 0, median: null })
})

test('a project is failing until a run passes again', () => {
  expect(projectState([])).toBe('none')
  expect(projectState([run(2, 'queued'), run(1, 'ended', 'failure')])).toBe('waiting')
  expect(projectState([run(2, 'running'), run(1, 'ended', 'failure')])).toBe('running')
  expect(projectState([run(2, 'ended', 'cancelled'), run(1, 'ended', 'failure')])).toBe('failing')
  expect(projectState([run(2, 'ended', 'success'), run(1, 'ended', 'failure')])).toBe('passing')
  expect(projectState([run(1, 'ended', 'cancelled')])).toBe('cancelled')
})
