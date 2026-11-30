import { expect, test } from 'vitest'
import { Display, type Group, groupsOf, segments } from './display'
import { Fenwick } from './fenwick'

const g = (
  id: number,
  kind: Group['kind'],
  first: number,
  last: number | null,
  parent?: number,
): Group =>
  ({
    id,
    kind,
    first,
    last,
    title: `g${id}`,
    collapsed: false,
    ...(parent ? { parent } : {}),
  }) as Group

// setup 1-3, step 4-20 with a ::group:: 6-15, an empty step, step 21-30.
const groups = [
  g(1, 'setup', 1, 3),
  g(2, 'step', 4, 20),
  g(3, 'group', 6, 15, 2),
  g(4, 'step', 21, 20),
  g(5, 'step', 21, null),
]

test('steps get a header; folded steps and groups hide their rows', () => {
  expect(segments(groups, new Set(), 30, 0)).toEqual([
    { kind: 'head', group: groups[0] },
    { kind: 'rows', from: 1, to: 3 },
    { kind: 'head', group: groups[1] },
    { kind: 'rows', from: 4, to: 20 },
    { kind: 'head', group: groups[3] },
    { kind: 'head', group: groups[4] },
    { kind: 'rows', from: 21, to: 30 },
  ])
  const folded = segments(groups, new Set([1, 3]), 30, 2)
  expect(folded).toEqual([
    { kind: 'head', group: groups[0] },
    { kind: 'head', group: groups[1] },
    { kind: 'rows', from: 4, to: 6 },
    { kind: 'rows', from: 16, to: 20 },
    { kind: 'head', group: groups[3] },
    { kind: 'head', group: groups[4] },
    { kind: 'rows', from: 21, to: 30 },
    { kind: 'live', count: 2 },
  ])
})

test('a log with no groups is one run of rows', () => {
  expect(segments([], new Set(), 5, 0)).toEqual([{ kind: 'rows', from: 1, to: 5 }])
  expect(segments([], new Set(), 0, 0)).toEqual([])
})

test('from lines to entries and back, with wrapped rows', () => {
  const f = new Fenwick(30)
  f.set(5, 3) // wraps onto 3 lines
  const d = new Display(segments(groups, new Set([3]), 30, 1), f, [2])
  // head, 1-3, head, 4-6 (6 is the group's header), 16-20, head, head, 21-30, live
  expect(d.height).toBe(1 + 3 + 1 + (1 + 3 + 1) + 5 + 1 + 1 + 10 + 2)
  expect(d.at(0)).toMatchObject({ kind: 'head' })
  expect(d.at(1)).toMatchObject({ kind: 'row', n: 1, top: 1 })
  expect(d.at(7)).toMatchObject({ kind: 'row', n: 5, top: 6, h: 3 })
  expect(d.at(9)).toMatchObject({ kind: 'row', n: 6, top: 9 })
  expect(d.at(10)).toMatchObject({ kind: 'row', n: 16 })
  expect(d.topOf(16)).toBe(10)
  expect(d.topOf(7)).toBeNull()
  expect(d.at(d.height - 1)).toMatchObject({ kind: 'live', i: 0 })
  const e = d.at(8.5)
  expect(e && d.next(e)).toMatchObject({ kind: 'row', n: 6 })
  expect(groupsOf(groups, 7, 30).map((x) => x.id)).toEqual([2, 3])
})
