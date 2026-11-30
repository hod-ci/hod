import { expect, test } from 'vitest'
import { between, duration } from './duration'

test('durations show two units at most', () => {
  expect(duration(0)).toBe('0s')
  expect(duration(41_900)).toBe('41s')
  expect(duration(94_000)).toBe('1m 34s')
  expect(duration(7_500_000)).toBe('2h 05m')
  expect(duration(null)).toBe('')
})

test('a running span counts to now', () => {
  const start = '2026-11-30T10:00:00Z'
  expect(between(start, '2026-11-30T10:00:05Z', 0)).toBe(5000)
  expect(between(start, null, Date.parse('2026-11-30T10:01:00Z'))).toBe(60_000)
  expect(between(null, null, 0)).toBeNull()
})
