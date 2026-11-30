// What the log body shows, in order: a header line for the setup and each
// step, the rows that aren't folded away, and the live area at the end.
// A folded step shows only its header; a folded `::group::` only its
// first row, which names it (docs/design/logs.md, section 4). Built as
// segments, so a million rows in a few groups are a few entries.
import type { Schemas } from '~/api/client'
import type { Fenwick } from './fenwick'

export type Group = Schemas['LogGroup']

export type Seg =
  | { kind: 'head'; group: Group }
  | { kind: 'rows'; from: number; to: number }
  | { kind: 'live'; count: number }

/** A group's last row, or the log's while it's open. */
export const lastOf = (g: Group, total: number) => g.last ?? total

const isTop = (g: Group) => g.kind !== 'group'

export function segments(
  groups: readonly Group[],
  folded: ReadonlySet<number>,
  total: number,
  live: number,
): Seg[] {
  const heads = groups
    .filter(isTop)
    .slice()
    .sort((a, b) => a.first - b.first || a.id - b.id)
  // Hidden row ranges, merged.
  const hidden: [number, number][] = []
  for (const g of groups) {
    if (!folded.has(g.id)) continue
    const from = isTop(g) ? g.first : g.first + 1
    const to = lastOf(g, total)
    if (to >= from) hidden.push([from, to])
  }
  hidden.sort((a, b) => a[0] - b[0])
  const merged: [number, number][] = []
  for (const h of hidden) {
    const last = merged.at(-1)
    if (last && h[0] <= last[1] + 1) last[1] = Math.max(last[1], h[1])
    else merged.push([h[0], h[1]])
  }

  const out: Seg[] = []
  let n = 1
  let hi = 0
  let hd = 0
  const pushRows = (from: number, to: number) => {
    // Hidden ranges inside [from, to] cut it.
    let a = from
    while (a <= to) {
      while (hi < merged.length && (merged[hi] as [number, number])[1] < a) hi++
      const h = merged[hi]
      if (h && h[0] <= a) {
        a = h[1] + 1
        continue
      }
      const b = h ? Math.min(to, h[0] - 1) : to
      const prev = out.at(-1)
      if (prev?.kind === 'rows' && prev.to === a - 1) prev.to = b
      else out.push({ kind: 'rows', from: a, to: b })
      a = b + 1
    }
  }
  while (hd < heads.length) {
    const g = heads[hd] as Group
    if (g.first > n) pushRows(n, Math.min(total, g.first - 1))
    n = Math.max(n, g.first)
    out.push({ kind: 'head', group: g })
    hd++
  }
  if (n <= total) pushRows(n, total)
  if (live > 0) out.push({ kind: 'live', count: live })
  return out
}

export type Entry =
  | { kind: 'head'; group: Group; seg: number; top: number; h: number }
  | { kind: 'row'; n: number; seg: number; top: number; h: number }
  | { kind: 'live'; i: number; seg: number; top: number; h: number }

/** Segments with their heights: from a scroll position to an entry, and back. */
export class Display {
  readonly segs: Seg[]
  private rows: Fenwick
  private live: readonly number[]
  private tops: Float64Array
  readonly height: number

  constructor(segs: Seg[], rows: Fenwick, live: readonly number[]) {
    this.segs = segs
    this.rows = rows
    this.live = live
    this.tops = new Float64Array(segs.length + 1)
    let y = 0
    segs.forEach((s, i) => {
      this.tops[i] = y
      y += this.segHeight(s)
    })
    this.tops[segs.length] = y
    this.height = y
  }

  private segHeight(s: Seg): number {
    if (s.kind === 'head') return 1
    if (s.kind === 'live') return this.live.reduce((a, b) => a + b, 0)
    return this.rows.sum(s.to) - this.rows.sum(s.from - 1)
  }

  private entry(seg: number, at: number, top: number): Entry | undefined {
    const s = this.segs[seg]
    if (!s) return undefined
    if (s.kind === 'head') return { kind: 'head', group: s.group, seg, top, h: 1 }
    if (s.kind === 'live') return { kind: 'live', i: at, seg, top, h: this.live[at] ?? 1 }
    return { kind: 'row', n: at, seg, top, h: this.rows.get(at) }
  }

  /** The entry at line `y`, or the last one past the end. */
  at(y: number): Entry | undefined {
    if (this.segs.length === 0) return undefined
    const yy = Math.max(0, Math.min(y, this.height - 1e-9))
    let lo = 0
    let hi = this.segs.length - 1
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1
      if ((this.tops[mid] as number) <= yy) lo = mid
      else hi = mid - 1
    }
    // Zero-height segments (rows all folded to 0) are skipped forward.
    while (lo < this.segs.length - 1 && (this.tops[lo + 1] as number) <= yy) lo++
    const s = this.segs[lo] as Seg
    const top = this.tops[lo] as number
    if (s.kind === 'head') return this.entry(lo, 0, top)
    if (s.kind === 'live') {
      let t = top
      for (let i = 0; i < this.live.length; i++) {
        const h = this.live[i] ?? 1
        if (t + h > yy) return this.entry(lo, i, t)
        t += h
      }
      return this.entry(lo, Math.max(0, this.live.length - 1), t)
    }
    const before = this.rows.sum(s.from - 1)
    const n = Math.min(s.to, this.rows.find(before + (yy - top)))
    return this.entry(lo, n, top + this.rows.sum(n - 1) - before)
  }

  /** The entry after `e`. */
  next(e: Entry): Entry | undefined {
    const s = this.segs[e.seg]
    const top = e.top + e.h
    if (s?.kind === 'rows' && e.kind === 'row' && e.n < s.to) return this.entry(e.seg, e.n + 1, top)
    if (s?.kind === 'live' && e.kind === 'live' && e.i < s.count - 1)
      return this.entry(e.seg, e.i + 1, top)
    const ns = this.segs[e.seg + 1]
    if (!ns) return undefined
    return this.entry(e.seg + 1, ns.kind === 'rows' ? ns.from : 0, top)
  }

  /** Where row `n` starts, in lines; `null` when it's folded away. */
  topOf(n: number): number | null {
    for (let i = 0; i < this.segs.length; i++) {
      const s = this.segs[i] as Seg
      if (s.kind === 'rows' && s.from <= n && n <= s.to) {
        return (this.tops[i] as number) + this.rows.sum(n - 1) - this.rows.sum(s.from - 1)
      }
    }
    return null
  }

  /** Where group `id`'s header line is (a step's), in lines. */
  topOfHead(id: number): number | null {
    for (let i = 0; i < this.segs.length; i++) {
      const s = this.segs[i] as Seg
      if (s.kind === 'head' && s.group.id === id) return this.tops[i] as number
    }
    return null
  }
}

/** The groups row `n` is in, innermost last. */
export function groupsOf(groups: readonly Group[], n: number, total: number): Group[] {
  return groups
    .filter((g) => g.first <= n && n <= lastOf(g, total))
    .sort((a, b) => a.first - b.first || a.id - b.id)
}
