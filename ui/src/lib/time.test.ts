import { expect, it } from 'vitest'
import { ago, safeNext } from './time'

it('says how long ago', () => {
  const now = Date.parse('2026-11-29T12:00:00Z')
  expect(ago('2026-11-29T11:59:50Z', now)).toBe('10s ago')
  expect(ago('2026-11-29T11:00:00Z', now)).toBe('1h ago')
  expect(ago('2026-11-01T00:00:00Z', now)).toBe('2026-11-01')
  expect(ago(null, now)).toBe('')
})

it('only goes on to paths inside the UI after signing in', () => {
  expect(safeNext('/acme/app')).toBe('/acme/app')
  expect(safeNext('//evil.example')).toBe('/')
  expect(safeNext('/\\evil.example')).toBe('/')
  expect(safeNext('https://evil.example')).toBe('/')
  expect(safeNext(undefined)).toBe('/')
})
