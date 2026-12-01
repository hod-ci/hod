import { expect, test } from 'vitest'
import type { Schemas } from '~/api/client'
import {
  blockGrid,
  blockHeight,
  blockWidth,
  COLLAPSE_AT,
  GAP_Y,
  LANE_H,
  layout,
  NODE_H,
  NODE_W,
  shape,
} from './layout'

const job = (name: string, needs: string[] = [], matrix_of?: string) =>
  ({
    name,
    needs,
    ...(matrix_of ? { matrix_of } : {}),
    status: 'queued',
  }) as unknown as Schemas['Job']

const shards = (n: number, needs: string[] = ['build']) =>
  Array.from({ length: n }, (_, i) => job(`test (${i + 1})`, needs, 'test'))

test('columns follow the longest path, and shorter columns are centred', () => {
  const jobs = [job('build'), job('lint'), job('it', ['build']), job('publish', ['it'])]
  const { nodes, edges } = shape(jobs, new Set())
  const { placed, height } = layout(nodes, edges)
  expect(placed.get('build')?.column).toBe(0)
  expect(placed.get('lint')?.column).toBe(0)
  expect(placed.get('it')?.column).toBe(1)
  expect(placed.get('publish')?.column).toBe(2)
  expect(height).toBe(2 * NODE_H + 12)
  expect(placed.get('it')?.y).toBe((height - NODE_H) / 2)
})

test('an edge that skips a column goes around the cards in it, not behind', () => {
  // The demo pipeline: lint → package passes the test column.
  const jobs = [job('build'), job('lint'), job('test', ['build']), job('package', ['test', 'lint'])]
  const { nodes, edges } = shape(jobs, new Set())
  const { placed, routes, height } = layout(nodes, edges)
  const test = placed.get('test')
  const route = routes.get('lint->package')
  expect(test && route).toBeTruthy()
  if (!test || !route) return
  // In at the column's left, out at its right, at one height.
  expect(route).toHaveLength(2)
  expect(route[0]?.x).toBe(test.x)
  expect(route[1]?.x).toBe(test.x + NODE_W)
  const y = route[0]?.y ?? 0
  expect(route[1]?.y).toBe(y)
  expect(y < test.y || y > test.y + NODE_H).toBe(true)
  expect(y >= 0 && y <= height).toBe(true)
  // The lane counts in its column's height, which is still centred.
  const column = NODE_H + GAP_Y + LANE_H
  expect(Math.min(test.y, y - LANE_H / 2)).toBe((height - column) / 2)
  // Edges between neighbouring columns need no route.
  expect(routes.has('test->package')).toBe(false)
  expect(routes.has('build->test')).toBe(false)
})

test('rows follow what they need, so edges cross less', () => {
  // a→x and b→y, listed crossed: y needs a, x needs b.
  const jobs = [job('a'), job('b'), job('x', ['b']), job('y', ['a'])]
  const { nodes, edges } = shape(jobs, new Set())
  const { placed } = layout(nodes, edges)
  expect((placed.get('y')?.y ?? 0) < (placed.get('x')?.y ?? 0)).toBe(true)
})

test(`a matrix of more than ${COLLAPSE_AT} is one node, and its edges are its`, () => {
  const jobs = [
    job('build'),
    ...shards(8),
    job(
      'publish',
      shards(8).map((j) => j.name),
    ),
  ]
  const { nodes, edges } = shape(jobs, new Set())
  expect(nodes.map((n) => n.id)).toEqual(['build', 'matrix:test', 'publish'])
  expect(edges.map((e) => e.id)).toEqual(['build->matrix:test', 'matrix:test->publish'])
  const small = shape([job('build'), ...shards(COLLAPSE_AT)], new Set())
  expect(small.nodes).toHaveLength(COLLAPSE_AT + 1)
})

test('an expanded matrix is a block holding its instances in a grid', () => {
  expect(blockGrid(8)).toEqual({ cols: 2, rows: 4 })
  expect(blockGrid(20)).toEqual({ cols: 5, rows: 4 })
  const { nodes, edges } = shape(
    [job('build'), ...shards(8), job('after', ['test (1)'])],
    new Set(['test']),
  )
  expect(nodes[1]?.kind).toBe('block')
  const { height, placed } = layout(nodes, edges)
  expect(height).toBe(blockHeight(8))
  // The next column starts after the block's whole width.
  expect(placed.get('after')?.x).toBe((placed.get('matrix:test')?.x ?? 0) + blockWidth(8) + 72)
})

test('a cycle doesn’t hang the layout', () => {
  const { nodes, edges } = shape([job('a', ['b']), job('b', ['a'])], new Set())
  expect(layout(nodes, edges).placed.size).toBe(2)
})
