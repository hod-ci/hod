import { expect, test } from 'vitest'
import { LogStore, rowLines } from './store'

const row = (n: number, cols: number) => ({ n, ts: 0, cols, plain: 'x'.repeat(cols) }) as never

test('row heights come from columns, exact once the row is here', () => {
  expect(rowLines(0, 80, true)).toBe(1)
  expect(rowLines(80, 80, true)).toBe(1)
  expect(rowLines(81, 80, true)).toBe(2)
  expect(rowLines(500, 80, false)).toBe(1)
  const s = new LogStore({ base: '/x' }, () => {})
  s.setFit(10, true)
  s.grow(3)
  s.put([row(1, 5), row(2, 25)])
  expect(s.heights.sum(3)).toBe(1 + 3 + 1)
  expect(s.row(2)?.cols).toBe(25)
  expect(s.widest).toBe(25)
  s.setFit(10, false)
  expect(s.heights.sum(3)).toBe(3)
})
