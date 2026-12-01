// The job graph's shape and layout, Kiln's own (decided 2026-11-30, over
// elkjs, whose EPL-2.0 doesn't mix with the AGPL server): a column per
// dependency depth, as GitHub's and GitLab's graphs have, and rows
// ordered by a few barycenter sweeps so edges cross less. A matrix with
// more than COLLAPSE_AT instances is one node until it's expanded; then
// it's one block holding its instances, so it still moves as one. An
// edge that skips columns gets a thin lane in each column it crosses, as
// in Sugiyama's layout, so it goes around the cards there, not behind.
import type { Schemas } from '~/api/client'

type Job = Schemas['Job']

export const NODE_W = 200
export const NODE_H = 52
export const GAP_X = 72
export const GAP_Y = 12
/** The expanded matrix block's title band. */
export const BLOCK_HEAD = 30
/** A block's padding around its instances. */
export const BLOCK_PAD = 8
export const COLLAPSE_AT = 6
/** The room a long edge takes in each column it crosses. */
export const LANE_H = 12

export type GraphNode =
  | { kind: 'job'; id: string; job: Job }
  | { kind: 'matrix'; id: string; key: string; jobs: Job[] }
  | { kind: 'block'; id: string; key: string; jobs: Job[] }

export interface GraphEdge {
  id: string
  source: string
  target: string
}

/** Which node a job is drawn in: its own, or its matrix's. */
export function shape(jobs: readonly Job[], expanded: ReadonlySet<string>) {
  const byKey = new Map<string, Job[]>()
  for (const j of jobs) {
    if (!j.matrix_of) continue
    const list = byKey.get(j.matrix_of) ?? []
    list.push(j)
    byKey.set(j.matrix_of, list)
  }
  const nodes: GraphNode[] = []
  const nodeOf = new Map<string, string>()
  const seen = new Set<string>()
  for (const j of jobs) {
    const key = j.matrix_of
    const members = key ? byKey.get(key) : undefined
    if (key && members && members.length > COLLAPSE_AT) {
      const id = `matrix:${key}`
      nodeOf.set(j.name, id)
      if (seen.has(id)) continue
      seen.add(id)
      nodes.push(
        expanded.has(key)
          ? { kind: 'block', id, key, jobs: members }
          : { kind: 'matrix', id, key, jobs: members },
      )
    } else {
      nodeOf.set(j.name, j.name)
      nodes.push({ kind: 'job', id: j.name, job: j })
    }
  }
  const edges: GraphEdge[] = []
  const have = new Set<string>()
  for (const j of jobs) {
    const target = nodeOf.get(j.name)
    for (const n of j.needs ?? []) {
      const source = nodeOf.get(n)
      if (!source || !target || source === target) continue
      const id = `${source}->${target}`
      if (have.has(id)) continue
      have.add(id)
      edges.push({ id, source, target })
    }
  }
  return { nodes, edges }
}

/** An expanded matrix's grid: up to four rows, then more columns. */
export function blockGrid(count: number): { cols: number; rows: number } {
  const cols = Math.max(1, Math.ceil(count / 4))
  return { cols, rows: Math.ceil(count / cols) }
}

export function nodeHeight(n: GraphNode): number {
  return n.kind === 'block' ? blockHeight(n.jobs.length) : NODE_H
}

export function nodeWidth(n: GraphNode): number {
  return n.kind === 'block' ? blockWidth(n.jobs.length) : NODE_W
}

export const blockHeight = (count: number) => {
  const { rows } = blockGrid(count)
  return BLOCK_HEAD + rows * NODE_H + (rows - 1) * GAP_Y + BLOCK_PAD
}

export const blockWidth = (count: number) => {
  const { cols } = blockGrid(count)
  return cols * NODE_W + (cols - 1) * GAP_Y + 2 * BLOCK_PAD
}

export interface Placed {
  x: number
  y: number
  column: number
}

export interface Point {
  x: number
  y: number
}

/** Positions for every node, the points each long edge passes through
 * (in at a column's left, out at its right), and the whole graph's size. */
export function layout(nodes: readonly GraphNode[], edges: readonly GraphEdge[]) {
  const ids = nodes.map((n) => n.id)
  const preds = new Map<string, string[]>(ids.map((id) => [id, []]))
  for (const e of edges) {
    if (!preds.has(e.target) || !preds.has(e.source)) continue
    preds.get(e.target)?.push(e.source)
  }

  // Columns: the longest path from a job that needs nothing. A cycle
  // (which the compiler refuses anyway) can't loop: depth is capped.
  const column = new Map<string, number>()
  const depth = (id: string, guard: number): number => {
    const known = column.get(id)
    if (known !== undefined) return known
    if (guard > ids.length) return 0
    const p = preds.get(id) ?? []
    const d = p.length === 0 ? 0 : 1 + Math.max(...p.map((x) => depth(x, guard + 1)))
    column.set(id, d)
    return d
  }
  for (const id of ids) depth(id, 0)

  const columns: string[][] = []
  for (const id of ids) {
    const c = column.get(id) ?? 0
    if (!columns[c]) columns[c] = []
    columns[c].push(id)
  }
  for (let c = 0; c < columns.length; c++) columns[c] ??= []

  // Lanes: a chain of stand-ins for each edge that skips columns, ordered
  // and stacked like nodes. The sweeps see the chain instead of the edge.
  const lanes = new Map<string, string[]>()
  const up = new Map<string, string[]>()
  const down = new Map<string, string[]>()
  const link = (a: string, b: string) => {
    down.set(a, [...(down.get(a) ?? []), b])
    up.set(b, [...(up.get(b) ?? []), a])
  }
  for (const e of edges) {
    const from = column.get(e.source)
    const to = column.get(e.target)
    if (from === undefined || to === undefined) continue
    const chain: string[] = []
    for (let c = from + 1; c < to; c++) {
      const id = `lane:${e.id}:${c}`
      chain.push(id)
      columns[c]?.push(id)
    }
    if (chain.length) lanes.set(e.id, chain)
    const path = [e.source, ...chain, e.target]
    for (let k = 1; k < path.length; k++) link(path[k - 1] as string, path[k] as string)
  }

  // Rows: sweep right using predecessors' rows, then left using
  // successors', a few times; ties keep the previous order.
  const row = new Map<string, number>()
  const number = () => {
    for (const col of columns) for (const [i, id] of col.entries()) row.set(id, i)
  }
  number()
  const sortBy = (col: string[], near: Map<string, string[]>) => {
    const key = new Map<string, number>()
    for (const id of col) {
      const n = (near.get(id) ?? []).map((x) => row.get(x) ?? 0)
      key.set(id, n.length ? n.reduce((a, b) => a + b, 0) / n.length : (row.get(id) ?? 0))
    }
    col.sort(
      (a, b) => (key.get(a) ?? 0) - (key.get(b) ?? 0) || (row.get(a) ?? 0) - (row.get(b) ?? 0),
    )
    for (const [i, id] of col.entries()) row.set(id, i)
  }
  for (let pass = 0; pass < 4; pass++) {
    for (let c = 1; c < columns.length; c++) sortBy(columns[c] as string[], up)
    for (let c = columns.length - 2; c >= 0; c--) sortBy(columns[c] as string[], down)
  }

  const byId = new Map(nodes.map((n) => [n.id, n]))
  const tall = (id: string) => {
    const n = byId.get(id)
    return n ? nodeHeight(n) : LANE_H
  }
  const heightOf = (col: string[]) => col.reduce((h, id, i) => h + tall(id) + (i ? GAP_Y : 0), 0)
  const tallest = Math.max(0, ...columns.map(heightOf))
  const placed = new Map<string, Placed>()
  const at = new Map<string, Point & { wide: number }>()
  let x = 0
  columns.forEach((col, c) => {
    const wide = Math.max(
      NODE_W,
      ...col.flatMap((id) => {
        const n = byId.get(id)
        return n ? [nodeWidth(n)] : []
      }),
    )
    // Shorter columns sit in the middle, as in the mockups.
    let y = (tallest - heightOf(col)) / 2
    for (const id of col) {
      if (byId.has(id)) placed.set(id, { x, y, column: c })
      else at.set(id, { x, y: y + LANE_H / 2, wide })
      y += tall(id) + GAP_Y
    }
    x += wide + GAP_X
  })
  const routes = new Map<string, Point[]>()
  for (const [edge, chain] of lanes) {
    routes.set(
      edge,
      chain.flatMap((id) => {
        const p = at.get(id)
        return p
          ? [
              { x: p.x, y: p.y },
              { x: p.x + p.wide, y: p.y },
            ]
          : []
      }),
    )
  }
  return { placed, routes, width: Math.max(0, x - GAP_X), height: tallest }
}
