// One log's rows in the browser: fetched in blocks around what's on
// screen, kept up to a cap, with every row's height in lines for exact
// scrolling (docs/design/logs.md, section 8). Rows of the live area are
// numbered 0 and replaced whole.
import { ApiError, type Schemas } from '~/api/client'
import { Fenwick } from './fenwick'

/** A row, with the fields the API leaves out when empty filled in. */
export type Row = Schemas['LogRow'] & { cols: number; plain: string }
type ApiRow = Schemas['LogRow']

const norm = (r: ApiRow): Row => ({ ...r, cols: r.cols ?? 0, plain: r.plain ?? '' })
export type Style = Schemas['LogStyle']
export type Group = Schemas['LogGroup']
type Rows = Schemas['LogRows']

export const BLOCK = 500
/** Blocks kept: 200,000 rows. */
const MAX_BLOCKS = 400

/** A log: the job's own (`/jobs/{job}`) or a service's (`…/services/{s}`). */
export interface LogSource {
  /** The API path up to and including the job or service. */
  base: string
  attempt?: number | undefined
}

export async function get<T>(
  src: LogSource,
  path: string,
  query: Record<string, string | number> = {},
): Promise<T> {
  const q = new URLSearchParams()
  for (const [k, v] of Object.entries(query)) q.set(k, String(v))
  if (src.attempt) q.set('attempt', String(src.attempt))
  const qs = q.toString()
  const r = await fetch(`${src.base}${path}${qs ? `?${qs}` : ''}`, {
    credentials: 'same-origin',
    headers: { accept: 'application/json' },
  })
  if (!r.ok) {
    let problem: Schemas['Problem'] | undefined
    try {
      problem = (await r.json()) as Schemas['Problem']
    } catch {}
    throw new ApiError(r.status, problem)
  }
  return (await r.json()) as T
}

/** A row's height in lines when `cols` columns fit; 1 without wrapping. */
export const rowLines = (cols: number, fit: number, wrap: boolean) =>
  wrap && fit > 0 ? Math.max(1, Math.ceil(cols / fit)) : 1

export class LogStore {
  readonly src: LogSource
  total = 0
  complete = false
  live: Row[] = []
  groups: Group[] = []
  readonly styles = new Map<number, Style>()
  readonly heights = new Fenwick(0)
  /** The widest row loaded, in columns, for the width without wrapping. */
  widest = 0
  private blocks = new Map<number, Row[]>()
  private loading = new Set<number>()
  private fit = 0
  private wrap = true
  private changed: () => void
  error: unknown = null

  constructor(src: LogSource, changed: () => void) {
    this.src = src
    this.changed = changed
  }

  /** The last rows, the live area and the groups: enough to open at the end. */
  async open(tail: number) {
    const [rows, groups] = await Promise.all([
      get<Rows>(this.src, '/rows', { tail }),
      get<Schemas['LogGroups']>(this.src, '/groups'),
    ])
    this.groups = groups.groups
    this.take(rows)
  }

  /** Applies a response of rows: its styles, rows, total and live area. */
  take(r: Rows) {
    this.addStyles(r.styles)
    this.grow(r.total)
    this.complete = r.complete
    this.put(r.rows)
    this.setLive(r.live ?? [])
  }

  addStyles(styles: Record<string, Style> | undefined) {
    for (const [k, s] of Object.entries(styles ?? {})) this.styles.set(Number(k), s)
  }

  grow(total: number) {
    if (total <= this.total) return
    this.total = total
    this.heights.grow(total, 1)
  }

  setLive(live: readonly ApiRow[]) {
    this.live = live.map(norm)
    for (const r of this.live) this.widest = Math.max(this.widest, r.cols)
  }

  /** Stores final rows, which may span blocks. */
  put(rows: readonly ApiRow[]) {
    for (const api of rows) {
      const r = norm(api)
      if (r.n < 1) continue
      const b = Math.floor((r.n - 1) / BLOCK)
      let block = this.blocks.get(b)
      if (!block) {
        block = []
        this.blocks.set(b, block)
      }
      block[(r.n - 1) % BLOCK] = r
      this.widest = Math.max(this.widest, r.cols)
      this.heights.set(r.n, rowLines(r.cols, this.fit, this.wrap))
    }
    this.trim()
  }

  row(n: number): Row | undefined {
    return this.blocks.get(Math.floor((n - 1) / BLOCK))?.[(n - 1) % BLOCK]
  }

  /** The block holding row `n`. */
  static blockOf(n: number): number {
    return Math.floor((n - 1) / BLOCK)
  }

  /** Fetches the blocks holding rows `from`..`to` that aren't here yet. */
  ensure(from: number, to: number) {
    const a = Math.max(0, LogStore.blockOf(Math.max(1, from)))
    const b = LogStore.blockOf(Math.min(this.total, to))
    const blocks: number[] = []
    for (let i = a; i <= b; i++) blocks.push(i)
    this.ensureBlocks(blocks)
  }

  /** Fetches these blocks, unless they're here or on their way. */
  ensureBlocks(blocks: Iterable<number>) {
    for (const i of blocks) {
      if (i < 0 || i * BLOCK >= this.total) continue
      const block = this.blocks.get(i)
      const full = Math.min(BLOCK, this.total - i * BLOCK)
      if (block && block.filter(Boolean).length >= full) {
        // Recently used: to the end of the LRU order.
        this.blocks.delete(i)
        this.blocks.set(i, block)
        continue
      }
      if (this.loading.has(i)) continue
      this.loading.add(i)
      get<Rows>(this.src, '/rows', { from: i * BLOCK + 1, to: (i + 1) * BLOCK })
        .then((r) => {
          this.addStyles(r.styles)
          this.grow(r.total)
          this.put(r.rows)
          // A block read again after a failure: the log reads again.
          this.error = null
          this.changed()
        })
        .catch((e: unknown) => {
          this.error = e
          this.changed()
        })
        .finally(() => this.loading.delete(i))
    }
  }

  /** How many columns fit and whether rows wrap: every loaded row's height again. */
  setFit(fit: number, wrap: boolean): boolean {
    if (fit === this.fit && wrap === this.wrap) return false
    this.fit = fit
    this.wrap = wrap
    for (const block of this.blocks.values()) {
      for (const r of block) if (r) this.heights.set(r.n, rowLines(r.cols, fit, wrap))
    }
    return true
  }

  liveLines(): number[] {
    return this.live.map((r) => rowLines(r.cols, this.fit, this.wrap))
  }

  private trim() {
    while (this.blocks.size > MAX_BLOCKS) {
      const oldest = this.blocks.keys().next().value as number
      const block = this.blocks.get(oldest) ?? []
      this.blocks.delete(oldest)
      // Unknown rows count as one line until they're back.
      for (const r of block) if (r) this.heights.set(r.n, 1)
    }
  }
}
