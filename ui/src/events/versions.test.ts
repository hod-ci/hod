import { expect, it } from 'vitest'
import { Versions } from './versions'

it('drops hints older than or equal to the version held', () => {
  const v = new Versions()
  expect(v.accept('a', 3)).toBe(true)
  expect(v.accept('a', 3)).toBe(false)
  expect(v.accept('a', 2)).toBe(false)
  expect(v.accept('a', 4)).toBe(true)
  v.hold('b', 9)
  expect(v.accept('b', 8)).toBe(false)
  expect(v.accept('b', 10)).toBe(true)
  v.hold('b', 1)
  expect(v.accept('b', 10)).toBe(false)
})
