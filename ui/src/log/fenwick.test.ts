import { expect, test } from 'vitest'
import { Fenwick } from './fenwick'

test('sums and finds rows by height', () => {
  const f = new Fenwick(10)
  expect(f.sum(10)).toBe(10)
  f.set(3, 4)
  expect(f.sum(2)).toBe(2)
  expect(f.sum(3)).toBe(6)
  expect(f.find(0)).toBe(1)
  expect(f.find(1.5)).toBe(2)
  expect(f.find(2)).toBe(3)
  expect(f.find(5.9)).toBe(3)
  expect(f.find(6)).toBe(4)
  f.set(4, 0)
  expect(f.find(6)).toBe(5)
  f.grow(12, 2)
  expect(f.sum(12)).toBe(12 + 2 + 2)
  expect(f.get(3)).toBe(4)
})

test('matches a plain array on random heights', () => {
  const n = 1000
  const f = new Fenwick(n)
  const h = new Array(n + 1).fill(1)
  h[0] = 0
  let seed = 7
  const rand = () => {
    seed = (seed * 1103515245 + 12345) % 2 ** 31
    return seed / 2 ** 31
  }
  for (let k = 0; k < 500; k++) {
    const i = 1 + Math.floor(rand() * n)
    const v = Math.floor(rand() * 4)
    f.set(i, v)
    h[i] = v
  }
  let acc = 0
  for (let i = 1; i <= n; i++) {
    acc += h[i]
    expect(f.sum(i)).toBe(acc)
  }
  const y = 731.5
  let s = 0
  let want = 1
  while (want <= n && s + h[want] <= y) s += h[want++]
  expect(f.find(y)).toBe(want)
})
